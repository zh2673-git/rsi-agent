//! 上下文压缩（R12 拆分自 lib.rs）。
//!
//! 职责：`maybe_compact`（压缩双闸：条数 or 估算 token → LLM 摘要 → memory `summarize`
//! 持久化 → 就地替换本轮工作集；摘要失败降级为确定性裁剪）与 `compaction_marker`
//! （压缩标记消息，与 memory 插件 summarize 的合成消息保持同构）。
//!
//! P0 加固（2026-12-20）：
//! 1. 孤儿 tool 修复：保留窗口切点对齐完整 assistant/tool 组，kept 前缘绝不留孤儿 tool
//!    （provider 拒收孤儿回喂）；
//! 2. keep 语义：至少覆盖最近完整工具组，且不超过工作集预算的 25%（按 token 封顶）；
//! 3. 摘要失败兜底：LLM 失败/空摘要/memory 拒绝 → 确定性裁剪（不返回全量历史，避免下一轮爆窗）；
//! 4. 摘要 prompt 结构化：PENDING / 已验证事实 / 文件与行号 / 已改文件 / 命令与结果 / 已否决路径，
//!    要求标识符逐字保留、旧摘要中的 PENDING 原样带入；
//! 5. 压缩埋点：trace `compaction` 事件补 gate / tokens_before / tokens_after / duration_ms / keep。

use super::config::AgentLoopConfig;
use super::*;
use std::time::Instant;

/// 保留窗口占工作集预算的份额（百分比，P0-2）：尾部保留最多 25% 预算，
/// 防止「保留条数」本身把工作集撑爆（旧实现保留 30 条 ≈ 120K tokens）。
const KEEP_BUDGET_PCT: usize = 25;

/// 摘要 system prompt（P0-4 结构化模板）。
/// 与旧版的区别：给出固定小节标题，逐项要求「路径/行号/字段名/数字/错误码逐字保留」，
/// 并明确「旧摘要（[Context compaction] 标记）中的 PENDING 与事实原样带入」，
/// 目标长度 1500-2500 tokens（历史短时按需缩短）。
const SUMMARY_PROMPT: &str = "Summarize the conversation history for an AI agent. \
Use EXACTLY these section headings, in this order:\n\
## PENDING (must do next)\n\
- unfinished work; options already rejected (and why); the single next action\n\
## VERIFIED FACTS\n\
- each verified fact with its exact evidence (file path + line number, field name, number, error code)\n\
## FILES & LOCATIONS\n\
- path:line for every file read or edited, and what is there\n\
## CHANGES MADE\n\
- files edited/written and what changed\n\
## COMMANDS & RESULTS\n\
- command run and its concrete result (exit code, counts, pass/fail)\n\
## REJECTED PATHS\n\
- approaches abandoned and the exact reason\n\
Rules:\n\
- Preserve identifiers VERBATIM: file paths, line numbers, field names, numbers, error codes, \
function names, command lines. Never paraphrase, round, or omit them.\n\
- If the history starts with a previous '[Context compaction]' summary, carry its PENDING items and \
verified facts forward verbatim into the new summary - do not re-derive or drop them.\n\
- Never drop a pending item even if it appeared early in the history, and never drop the reason a \
path was abandoned (a re-derived wrong turn is worse than a longer summary).\n\
- Omit pleasantries and restatement. Target 1500-2500 tokens; if the history is short, length \
follows necessity.\n\
- Output only the summary.";

/// 双闸命中名（P0-5 埋点口径）：count / token / both / None。
pub(super) fn gate_name(count_gate: bool, token_gate: bool) -> Option<&'static str> {
    match (count_gate, token_gate) {
        (true, true) => Some("both"),
        (true, false) => Some("count"),
        (false, true) => Some("token"),
        (false, false) => None,
    }
}

/// 是否是「带工具调用的 assistant」——tool 消息的宿主。
fn is_tool_owner(m: &MemoryMsg) -> bool {
    m.role == "assistant" && m.tool_calls.as_ref().map(|v| !v.is_empty()).unwrap_or(false)
}

/// 最少必须保留的尾部消息数：最近一条消息本身；若尾是 tool 结果链，则连其
/// 宿主 assistant(tool_calls) 一起保留（完整回合，不产生孤儿 tool）。
pub(super) fn min_keep_messages(history: &[MemoryMsg]) -> usize {
    let len = history.len();
    if len == 0 {
        return 0;
    }
    if history[len - 1].role != "tool" {
        return 1;
    }
    let mut first_tool = len - 1;
    while first_tool > 0 && history[first_tool - 1].role == "tool" {
        first_tool -= 1;
    }
    if first_tool > 0 && is_tool_owner(&history[first_tool - 1]) {
        len - (first_tool - 1)
    } else {
        0 // 病态：尾部 tool 链无宿主 → 不可保留（由 align_split_to_group 全部裁掉）
    }
}

/// 保留窗口条数（P0-2）：
/// - 目标 = `COMPACT_KEEP`（至少覆盖最近完整工具组）；
/// - 预算封顶 = 工作集预算的 25%（按尾部累计 token 估算），但不少于最小完整组；
/// - budget=0（未启用工作集预算）时只按条数。
pub(super) fn choose_keep(history: &[MemoryMsg], keep_cfg: usize, budget: usize) -> usize {
    let len = history.len();
    if len == 0 {
        return 0;
    }
    let min_keep = min_keep_messages(history);
    let target = keep_cfg.max(min_keep).min(len);
    if budget == 0 {
        return target;
    }
    let cap_tokens = (budget * KEEP_BUDGET_PCT / 100).max(1);
    let mut used = 0usize;
    let mut fit = 0usize;
    for m in history.iter().rev() {
        let est = context::estimate_msg(m);
        if fit >= min_keep && used + est > cap_tokens {
            break;
        }
        used += est;
        fit += 1;
        if fit >= len {
            break;
        }
    }
    target.min(fit.max(min_keep))
}

/// 切点对齐（P0-1）：`split` 是「摘要旧史 / 保留尾部」的分界下标。
/// 若 `history[split]` 是 tool 消息，说明切进了 assistant/tool 组内部：
/// - 向后推进到第一条非 tool（丢弃前缘孤儿 tool）；
/// - 若后面全是 tool（推进到末尾），退一步把宿主 assistant(tool_calls) 一并保留；
/// - 找不到宿主 → 返回 len（孤儿 tool 全部丢弃，只留标记）。
pub(super) fn align_split_to_group(history: &[MemoryMsg], split: usize) -> usize {
    let len = history.len();
    let raw = split.min(len);
    if raw >= len || history[raw].role != "tool" {
        return raw;
    }
    let mut s = raw;
    while s < len && history[s].role == "tool" {
        s += 1;
    }
    if s < len {
        return s;
    }
    if raw > 0 && is_tool_owner(&history[raw - 1]) {
        return raw - 1;
    }
    len
}

/// 摘要失败兜底标记（P0-3）：与 `compaction_marker` 同前缀（`[Context compaction]`），
/// memory 侧回滚按该前缀识别合成 user 消息。
fn fallback_marker(reason: &str) -> MemoryMsg {
    let brief = crate::tools_exec::truncate_chars(reason, 160);
    MemoryMsg {
        role: "user".into(),
        content: Some(format!(
            "[Context compaction] 旧史摘要生成失败（{brief}），已按确定性裁剪只保留最近消息；\
未摘要的旧史仍完整保存在 memory 持久层。请基于保留的最近消息与后续消息继续任务，\
必要时用工具重新读取关键文件，不要凭记忆断言被裁剪的内容。"
        )),
        tool_calls: None,
        tool_call_id: None,
        attachments: None,
    }
}

/// 摘要失败时的确定性裁剪（P0-3）：不返回全量历史（否则下一轮必爆窗），
/// 而是 [唯一 system] + 失败标记 + 对齐后的尾部；budget>0 时再按 token 预算收紧。
fn fallback_trim(history: Vec<MemoryMsg>, split: usize, budget: usize, reason: &str) -> Vec<MemoryMsg> {
    let sys_pos = history.iter().rposition(|m| {
        m.role == "system" && m.content.as_deref().map(|c| !c.trim().is_empty()).unwrap_or(false)
    });
    let mut out: Vec<MemoryMsg> = Vec::with_capacity(history.len() - split.min(history.len()) + 2);
    if let Some(i) = sys_pos {
        out.push(history[i].clone());
    }
    out.push(fallback_marker(reason));
    out.extend(
        history
            .into_iter()
            .enumerate()
            .filter(|(i, m)| *i >= split && m.role != "system")
            .map(|(_, m)| m),
    );
    if budget > 0 && context::estimate_messages(&out) > budget {
        out = crate::chat::trim_workset_by_tokens(out, budget);
    }
    out
}

impl AgentLoopPlugin {
    /// 压缩标记消息（与 memory 插件 summarize 的合成消息保持同构）。
    pub(super) fn compaction_marker(summary: &str) -> MemoryMsg {
        MemoryMsg {
            role: "user".into(),
            content: Some(format!(
                "[Context compaction] 之前的会话历史已压缩为以下摘要：\n{summary}\n请基于该摘要与后续消息继续任务，不要声称记得被压缩的原文。旧史原文仍保存在 memory 持久层，若需细节请用工具重新读取相关文件。"
            )),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }
    }

    /// 上下文压缩（Phase 2-2，dsh：压缩是独立可选能力，不焊进 Loop 状态机）：
    /// 历史超过 COMPACT_TRIGGER（默认 40；0=禁用）**或**估算 token 超工作集预算
    /// （workset_budget）时，把保留窗口之外的旧史交 LLM 摘要，经 memory `summarize`
    /// 持久化，并就地替换本轮工作集。保留窗口按「至少一个完整工具组 + 最多占预算 25%」
    /// 选择（P0-2）。摘要失败（llm 失败/空摘要/memory 拒绝）→ 降级确定性裁剪（P0-3），
    /// 主流程不受影响。trace 记录 gate / tokens / duration（P0-5）。
    pub(super) async fn maybe_compact(
        &self,
        src: &Envelope,
        session_id: &str,
        history: Vec<MemoryMsg>,
        cfg: &AgentLoopConfig,
    ) -> Vec<MemoryMsg> {
        let trigger = cfg.compact_trigger;
        // 双闸（PLAN P7/R6）：条数闸 **或** token 闸任一命中即压缩——
        // 单条大结果在条数闸（40 条）之前就能撑爆 LLM 窗口。
        let count_gate = trigger > 0 && history.len() > trigger;
        // token 闸用**工作集预算**（workset_budget）：云端 provider 的 token 闸此前
        // 完全禁用（ctx_budget 只对本地窗口型 provider 生效），于是长会话里历史
        // 每轮全量重发、成本 O(N²) 涨（实测单会话 371 轮累计 cache_read 47.3M，
        // 而当日 77.1% 的 credits 来自 cache_read）。
        // 压缩是**软动作**（摘要旧史，不中止），故用独立预算而非 ctx_budget——
        // 后者驱动 tighten_for_context 的硬收紧（超了会减半窗口甚至报错中止）。
        let budget = cfg.workset_budget();
        let tokens_before = context::estimate_messages(&history);
        let token_gate = budget > 0 && tokens_before > budget;
        let Some(gate) = gate_name(count_gate, token_gate) else {
            return history;
        };
        let started = Instant::now();
        let len = history.len();
        // P0-2：保留条数按配置与预算份额共同决定；P0-1：切点对齐完整 assistant/tool 组。
        let keep_want = choose_keep(&history, cfg.compact_keep, budget);
        let split = align_split_to_group(&history, len.saturating_sub(keep_want));
        // 注：split==0（保留窗口已覆盖全部历史）时仍走摘要流程——旧行为如此，
        // 既有回归用例 context_overflow_fails_before_request 依赖「token 闸触发摘要调用」；
        // 此时 summarized=0，memory.summarize 的 keep_last 等于全部非 system 条数。
        // 保留尾部的非 system 条数（传给 memory.summarize 的 keep_last，与其 pool 口径一致）。
        let kept_non_sys = history[split..].iter().filter(|m| m.role != "system").count();

        // LLM 摘要旧史（不带工具）。R3：摘要输入剥离附件（图片 b64 对文本摘要模型
        // 无意义且易撑爆压缩调用；文件要点已可从 content 内嵌文本获得）。
        let mut sum_msgs: Vec<MemoryMsg> = vec![MemoryMsg {
            role: "system".into(),
            content: Some(SUMMARY_PROMPT.into()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }];
        sum_msgs.extend(history[..split].iter().map(|m| MemoryMsg {
            role: m.role.clone(),
            content: m.content.clone(),
            tool_calls: m.tool_calls.clone(),
            tool_call_id: m.tool_call_id.clone(),
            // R3：摘要输入剥离附件。
            // P3 降开销：此逐条 owned 克隆是「摘要输入需要独立于 history 的 owned 消息」的
            // 必要一份——上一处 `older.to_vec()` 的整段克隆已删，故总克隆量减半。
            attachments: None,
        }));
        sum_msgs.push(MemoryMsg {
            role: "user".into(),
            content: Some("Summarize the above history now.".into()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        });
        // 压缩摘要不是用户可见输出 → 不走流式旁路；瞬态失败同样重试（T3）
        // （压缩的重试不进主链 metrics——口径为用户可见回合的 LLM 调用）
        let mut compaction_retries = 0u32;
        let summary = match self
            .plan_with_retry(src, session_id, &mut sum_msgs, None, None, cfg, &mut compaction_retries)
            .await
        {
            Ok(r) if r.ok => r.content.unwrap_or_default(),
            Ok(r) => {
                tracing::warn!(target: ID, "compaction llm failed, falling back to deterministic trim: {:?}", r.error);
                return self
                    .compaction_fallback(
                        src, session_id, history, split, budget, gate, tokens_before, started,
                        &format!("llm: {:?}", r.error),
                    )
                    .await;
            }
            Err(e) => {
                tracing::warn!(target: ID, "compaction llm failed, falling back to deterministic trim: {e}");
                return self
                    .compaction_fallback(
                        src, session_id, history, split, budget, gate, tokens_before, started,
                        &format!("llm: {e}"),
                    )
                    .await;
            }
        };
        if summary.trim().is_empty() {
            tracing::warn!(target: ID, "compaction produced empty summary, falling back to deterministic trim");
            return self
                .compaction_fallback(src, session_id, history, split, budget, gate, tokens_before, started, "empty summary")
                .await;
        }

        // 持久化压缩（memory 侧同构：标记消息 + 最近 keep 条）
        match self
            .call(
                src,
                CAP_MEMORY,
                json!({
                    "op": "summarize",
                    "session_id": session_id,
                    "summary": summary,
                    "keep_last": kept_non_sys,
                    "gate": gate,
                }),
                MEM_DEADLINE,
            )
            .await
        {
            Ok(v) if v.get("ok") == Some(&json!(true)) => {
                tracing::info!(target: ID, "context compacted (gate={gate}): {split} older messages summarized, kept {kept_non_sys}");
                // P2：规范化 system（不假定在首位、只留一个、取最后一条非空）后置于压缩标记之前。
                // 与 memory 插件 summarize 的合成消息同构（sys 前置 + 标记 + recent）；recent 里的
                // 任何 system 一律剔除（只保留选定的唯一 sys）。空内容 system 视为无 system。
                let sys_pos = history.iter().rposition(|m| {
                    m.role == "system"
                        && m.content.as_deref().map(|c| !c.trim().is_empty()).unwrap_or(false)
                });
                let mut compacted: Vec<MemoryMsg> = Vec::with_capacity(kept_non_sys + 2);
                if let Some(i) = sys_pos {
                    compacted.push(history[i].clone());
                }
                compacted.push(Self::compaction_marker(&summary));
                // P3 降开销：按值消费 recent 段（into_iter），省掉逐条 clone。
                compacted.extend(
                    history
                        .into_iter()
                        .enumerate()
                        .filter(|(i, m)| *i >= split && m.role != "system")
                        .map(|(_, m)| m),
                );
                let tokens_after = context::estimate_messages(&compacted);
                self.trace(
                    src,
                    session_id,
                    json!({
                        "type": "compaction",
                        "gate": gate,
                        "summarized": split,
                        "kept": kept_non_sys,
                        "keep_target": keep_want,
                        "tokens_before": tokens_before,
                        "tokens_after": tokens_after,
                        "duration_ms": started.elapsed().as_millis() as u64,
                        "summary": summary,
                    }),
                )
                .await;
                compacted
            }
            Ok(v) => {
                tracing::warn!(target: ID, "memory.summarize rejected, falling back to deterministic trim: {v}");
                self.compaction_fallback(
                    src, session_id, history, split, budget, gate, tokens_before, started,
                    &format!("memory rejected: {v}"),
                )
                .await
            }
            Err(e) => {
                tracing::warn!(target: ID, "memory.summarize failed, falling back to deterministic trim: {e}");
                self.compaction_fallback(
                    src, session_id, history, split, budget, gate, tokens_before, started,
                    &format!("memory: {e}"),
                )
                .await
            }
        }
    }

    /// P0-3 兜底：摘要任一环节失败 → 确定性裁剪工作集并记录 trace（fallback=true），
    /// 不返回全量历史（否则下一轮请求必然爆窗）。
    #[allow(clippy::too_many_arguments)]
    async fn compaction_fallback(
        &self,
        src: &Envelope,
        session_id: &str,
        history: Vec<MemoryMsg>,
        split: usize,
        budget: usize,
        gate: &str,
        tokens_before: usize,
        started: Instant,
        reason: &str,
    ) -> Vec<MemoryMsg> {
        let out = fallback_trim(history, split, budget, reason);
        let tokens_after = context::estimate_messages(&out);
        let kept = out.iter().filter(|m| m.role != "system").count();
        tracing::info!(target: ID, "compaction fallback (gate={gate}): kept {kept} messages, {tokens_before} -> {tokens_after} tokens");
        self.trace(
            src,
            session_id,
            json!({
                "type": "compaction",
                "gate": gate,
                "fallback": true,
                "reason": crate::tools_exec::truncate_chars(reason, 160),
                "summarized": split,
                "kept": kept,
                "tokens_before": tokens_before,
                "tokens_after": tokens_after,
                "duration_ms": started.elapsed().as_millis() as u64,
            }),
        )
        .await;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    fn m(role: &str, body: impl AsRef<str>) -> MemoryMsg {
        MemoryMsg {
            role: role.into(),
            content: Some(body.as_ref().to_string()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }
    }

    fn assistant_with_tool(id: &str) -> MemoryMsg {
        MemoryMsg {
            role: "assistant".into(),
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: id.into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "a.rs"}),
            }]),
            tool_call_id: None,
            attachments: None,
        }
    }

    #[test]
    fn gate_name_covers_three_states() {
        assert_eq!(gate_name(false, false), None);
        assert_eq!(gate_name(true, false), Some("count"));
        assert_eq!(gate_name(false, true), Some("token"));
        assert_eq!(gate_name(true, true), Some("both"));
    }

    /// P0-1：切点落在 tool 上时必须向后推进到非 tool，kept 前缘不留孤儿 tool。
    #[test]
    fn align_split_moves_past_leading_orphan_tools() {
        let h = vec![
            m("system", "SYS"),
            m("user", "u1"),
            assistant_with_tool("c1"),
            m("tool", "t1"),
            m("tool", "t2"),
            m("user", "u2"),
            m("assistant", "a2"),
        ];
        assert_eq!(align_split_to_group(&h, 3), 5, "切在 tool 上 → 推进到 u2");
        assert_eq!(align_split_to_group(&h, 4), 5, "切在第二条 tool 上 → 推进到 u2");
        assert_eq!(align_split_to_group(&h, 2), 2, "切在 assistant 组边界 → 不动");
        assert_eq!(align_split_to_group(&h, 5), 5, "切在 user 上 → 不动");
    }

    /// P0-1：切点后全是 tool 时退一步把宿主 assistant 一并保留（而不是清空尾部）。
    #[test]
    fn align_split_keeps_tool_owner_when_tail_all_tools() {
        let h = vec![m("user", "u1"), assistant_with_tool("c1"), m("tool", "t1"), m("tool", "t2")];
        assert_eq!(align_split_to_group(&h, 2), 1, "尾部全是 tool → 连同宿主 assistant 保留");
        // 孤儿尾链（前面没有宿主 assistant）→ 全部裁掉
        let h2 = vec![m("user", "u1"), m("tool", "t1"), m("tool", "t2")];
        assert_eq!(align_split_to_group(&h2, 1), 3, "无宿主孤儿链 → 裁光");
    }

    /// P0-2：保留窗口至少覆盖最近完整工具组，且受预算 25% 封顶。
    #[test]
    fn choose_keep_covers_last_tool_group_and_caps_by_budget() {
        // 尾部是 assistant + 2 tool：keep_cfg=1 也要保留整组（3 条）
        let h = vec![m("user", "u1"), assistant_with_tool("c1"), m("tool", "t1"), m("tool", "t2")];
        assert_eq!(min_keep_messages(&h), 3);
        assert_eq!(choose_keep(&h, 1, 0), 3, "keep_cfg 小于完整组 → 扩到完整组");
        assert_eq!(choose_keep(&h, 10, 0), 4, "无预算上限时按 keep_cfg（封顶到 len）");

        // 预算封顶：每条 400 ASCII ≈ 104 tokens；budget=400 → 25% = 100 tokens → 只放得下最后 1 条
        let big = "x".repeat(400);
        let h2 = vec![m("user", &big), m("assistant", &big), m("user", &big), m("assistant", &big)];
        let k = choose_keep(&h2, 10, 400);
        assert_eq!(k, 1, "预算份额 25% 封顶到 1 条: {k}");

        // 最小完整组优先于预算封顶：尾是 tool 链时即便超份额也至少保留宿主 + tool
        let h3 = vec![
            m("user", &big),
            assistant_with_tool("c1"),
            m("tool", &big),
            m("tool", &big),
        ];
        let k3 = choose_keep(&h3, 10, 400);
        assert_eq!(k3, 3, "不得拆散完整工具组: {k3}");
    }

    /// P0-3：摘要失败兜底必须产出有界工作集（含唯一 system + 失败标记 + 尾部），
    /// 而不是原样返回全量历史。
    #[test]
    fn fallback_trim_is_bounded_and_has_marker() {
        let big = "z".repeat(400);
        let h = vec![
            m("system", "SYS"),
            m("user", &big),
            assistant_with_tool("c1"),
            m("tool", &big),
            m("tool", &big),
            m("user", "now"),
        ];
        let split = align_split_to_group(&h, 3);
        let out = fallback_trim(h, split, 120, "llm timeout");
        assert_eq!(out[0].role, "system", "唯一 system 置首");
        assert_eq!(out[1].role, "user");
        assert!(out[1].content.as_deref().unwrap_or("").starts_with("[Context compaction]"), "失败标记同前缀");
        assert!(out[1].content.as_deref().unwrap_or("").contains("llm timeout"));
        assert_ne!(out[1].role, "tool");
        assert!(
            context::estimate_messages(&out) <= 120 + 300,
            "兜底后应回到预算附近: {}",
            context::estimate_messages(&out)
        );
        assert!(out.len() < 6, "旧史必须被裁掉: {}", out.len());
    }

    /// P0-4：摘要 prompt 必须包含结构化小节与「逐字保留 / 旧摘要带入」纪律。
    #[test]
    fn summary_prompt_is_structured() {
        for key in [
            "## PENDING",
            "## VERIFIED FACTS",
            "## FILES & LOCATIONS",
            "## CHANGES MADE",
            "## COMMANDS & RESULTS",
            "## REJECTED PATHS",
            "VERBATIM",
            "[Context compaction]",
            "1500-2500 tokens",
        ] {
            assert!(SUMMARY_PROMPT.contains(key), "摘要 prompt 缺少 {key}");
        }
        assert!(SUMMARY_PROMPT.starts_with("Summarize the conversation history"), "保持既有前缀（既有用例断言）");
    }
}
