//! 上下文压缩（R12 拆分自 lib.rs）。
//!
//! 职责：`maybe_compact`（压缩双闸：条数 or 估算 token → LLM 摘要 → memory `summarize`
//! 持久化 → 就地替换本轮工作集；摘要失败降级为确定性裁剪）与 `compaction_marker`
//! （压缩标记消息，与 memory 插件 summarize 的合成消息保持同构）。
//!
//! P0 加固（2026-12-20）：
//! 1. 孤儿 tool 修复：保留窗口切点对齐完整 assistant/tool 组，kept 前缘绝不留孤儿 tool
//!    （provider 拒收孤儿回喂）；
//! 2. keep 语义：至少覆盖最近完整工具组，且不超过工作集预算的 15%（按 token 封顶）；
//! 3. 摘要失败兜底：LLM 失败/空摘要/memory 拒绝 → 确定性裁剪（不返回全量历史，避免下一轮爆窗）；
//! 4. 摘要 prompt 结构化：PENDING / 已验证事实 / 文件与行号 / 已改文件 / 命令与结果 / 已否决路径，
//!    要求标识符逐字保留；
//! 5. 压缩埋点：trace `compaction` 事件补 gate / tokens_before / tokens_after / duration_ms / keep。
//!
//! P1 加固（2026-12-21，实测 b8/b9：37 次压缩占 31% 墙钟、摘要均值 6,966 tokens 且逐次雪球）：
//! 6. 摘要硬上限：`cap_summary` 按小节权重截断（PENDING 40% 优先），代码保证 ≤ COMPACT_SUMMARY_TOKENS；
//! 7. 反雪球 prompt：旧摘要只是素材，禁止逐字抄；每小节限定条数；目标 ≤1500 tokens；
//! 8. 摘要有效性闸：空/含替换字符 U+FFFD → 走确定性裁剪；
//! 9. 埋点补 summary_tokens / summary_raw_tokens（观察截断效果）。

use super::config::AgentLoopConfig;
use super::*;
use std::time::Instant;

/// 保留窗口占工作集预算的份额（百分比，P0-2/P1）：尾部保留最多 15% 预算，
/// 防止「保留条数」本身把工作集撑爆（旧实现保留 30 条 ≈ 120K tokens）。
/// P1 实测：25% 时压缩后仍剩 25K tokens（尾巴 16.4K + 摘要 7K + system 2K），
/// 每 ~25 次工具调用就再次触发压缩；降到 15% 把余量留给下一轮工作。
const KEEP_BUDGET_PCT: usize = 15;

/// 摘要调用给「思考 tokens」预留的余量（0.3.8）。
///
/// 思考模型把 reasoning 也计入 API 的 max_tokens：实测 reasoning 会吃掉 1,399~1,501
/// tokens，若只传 `compact_summary_tokens=1500`，会出现两种退化：
/// ① reasoning 耗尽上限 → 无正文 → invalid summary → 走确定性兜底；
/// ② 正文只剩约 125 tokens，摘要几乎失去作用。
/// API 侧传「正文上限 + 2500」留足思考空间；正文仍由 `cap_summary` 截到 1500。
const COMPACT_REASONING_HEADROOM_TOKENS: usize = 2500;

/// 摘要调用的 API `max_tokens`（0=不限制 → None）。
pub(super) fn summary_call_max_tokens(summary_cap: usize) -> Option<usize> {
    if summary_cap == 0 {
        None
    } else {
        Some(summary_cap.saturating_add(COMPACT_REASONING_HEADROOM_TOKENS))
    }
}

/// 摘要 system prompt（P1 反雪球版）。
///
/// 为什么改：P0 版写了「carry forward verbatim / never drop」，模型据此把旧摘要
/// 逐字抄进新摘要——实测 b8 摘要从 15K 字符涨到 36K 字符、相邻摘要逐行重复率最高 81%、
/// 单次压缩从 13.8s 涨到 69.2s。新版明确：旧摘要只是素材、重写精简简报、每节限条数、
/// 目标 ≤1500 tokens；并让「读/定方案」类步骤改写成具体的写/改动作（破解只读循环）。
const SUMMARY_PROMPT: &str = "Summarize the conversation history for an AI agent. \
Rewrite a COMPACT working brief from scratch. The previous '[Context compaction]' summary in the \
history is RAW MATERIAL ONLY: compress it, never copy it verbatim, and drop anything no longer needed. \
Output MUST stay under 1500 tokens total.\n\
Use EXACTLY these section headings, in this order, with at most the stated bullets:\n\
## PENDING (must do next)\n\
- (<= 12 bullets, one line each) unfinished work, rejected options with the exact reason, and the single next action. \
If a task step says 'read/plan', restate it as the concrete write/edit action that comes next.\n\
## VERIFIED FACTS\n\
- (<= 15 bullets) only facts needed to act: file path:line, field names, numbers, error codes - keep identifiers VERBATIM.\n\
## FILES & LOCATIONS\n\
- (<= 10 bullets) path:line for files that matter now.\n\
## CHANGES MADE\n\
- (<= 8 bullets) files edited/written and what changed (or 'none yet').\n\
## COMMANDS & RESULTS\n\
- (<= 6 bullets) commands run with exit code / pass-fail counts.\n\
## REJECTED PATHS\n\
- (<= 6 bullets) abandoned approaches and the exact reason.\n\
Rules:\n\
- Preserve identifiers VERBATIM: file paths, line numbers, field names, numbers, error codes, \
function names, command lines. Never paraphrase, round, or omit them.\n\
- Prefer recent decisions and the current step over old exploration; do not re-list facts already \
visible in the retained recent messages.\n\
- If the history starts with a previous '[Context compaction]' summary, keep only its still-unfinished \
PENDING items (compressed, not copied) and drop resolved ones; never drop the reason a path was abandoned.\n\
- Omit pleasantries and restatement. Hard cap 1500 tokens. Output only the summary.";

/// 摘要各小节的 token 预算权重（百分比，P1 硬上限用）：PENDING 优先，其余按比例。
const SUMMARY_SECTION_WEIGHTS: &[(&str, usize)] = &[
    ("PENDING", 40),
    ("VERIFIED FACTS", 25),
    ("FILES & LOCATIONS", 12),
    ("CHANGES MADE", 8),
    ("COMMANDS & RESULTS", 8),
    ("REJECTED PATHS", 7),
];

/// 双闸命中名（P0-5 埋点口径）：count / token / both / None。
pub(super) fn gate_name(count_gate: bool, token_gate: bool) -> Option<&'static str> {
    match (count_gate, token_gate) {
        (true, true) => Some("both"),
        (true, false) => Some("count"),
        (false, true) => Some("token"),
        (false, false) => None,
    }
}

/// A5 四闸命中名：在 count/token 之外加轮次闸（rounds）与时间闸（secs）。
/// 仅 rounds/secs 命中时返回 "rounds" / "secs" / "rounds+secs"；
/// count/token 与 rounds/secs 同时命中时返回 "mixed"（trace 仍记原四布尔）。
pub(super) fn gate_name_ext(
    count_gate: bool,
    token_gate: bool,
    rounds_gate: bool,
    secs_gate: bool,
) -> Option<&'static str> {
    let base = gate_name(count_gate, token_gate);
    let wave = match (rounds_gate, secs_gate) {
        (false, false) => None,
        (true, false) => Some("rounds"),
        (false, true) => Some("secs"),
        (true, true) => Some("rounds+secs"),
    };
    match (base, wave) {
        (None, None) => None,
        (None, Some(w)) => Some(w),
        (Some(b), None) => Some(b),
        (Some(_), Some(_)) => Some("mixed"),
    }
}

/// A5：摘要输入剥离思考链——`<think>…</think>` / `<thinking>…</thinking>` 整段删，
/// 未闭合的尾段一并删。思考文本对「旧史摘要」没有信息量，却能把摘要输入撑大数倍
/// （实测单轮 reasoning 可达 28K 字符），且会诱导摘要模型复述推理过程而不是结论。
pub(super) fn strip_reasoning_for_summary(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower = rest.to_ascii_lowercase();
        let open = match (
            lower.find("<think>"),
            lower.find("<thinking>"),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(open) = open else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let lower_after = after.to_ascii_lowercase();
        // 取两种闭合标签里**最靠前**的那个（不能先找 </think> 再 or_else：
        // 那样会跨过后文的 </thinking> 直接匹配到更远的 </think>，把中间的正文一起吃掉）。
        let close = match (
            lower_after.find("</think>").map(|i| (i, "</think>".len())),
            lower_after.find("</thinking>").map(|i| (i, "</thinking>".len())),
        ) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        match close {
            Some((i, len)) => rest = &after[i + len..],
            None => break, // 未闭合：后面全是思考，直接丢
        }
    }
    out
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

/// 保留窗口条数（P0-2/P1）：
/// - 目标 = `COMPACT_KEEP`（至少覆盖最近完整工具组）；
/// - 预算封顶 = 工作集预算的 15%（按尾部累计 token 估算），但不少于最小完整组；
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

/// 按 token 估算截断字符串（P1）：保留前缀直到估算将超 max_tokens，尾部加 `…`。
/// 预留 2 token 给省略号，保证返回值估算 ≤ max_tokens（max_tokens 极小时只返回 `…`）。
pub(super) fn truncate_to_tokens(s: &str, max_tokens: usize) -> String {
    if max_tokens == 0 {
        return String::new();
    }
    if context::estimate_tokens(s) <= max_tokens {
        return s.to_string();
    }
    if max_tokens <= 4 {
        return "…".to_string();
    }
    let budget = max_tokens - 2;
    let (mut wide, mut narrow) = (0usize, 0usize);
    let mut cut = s.len();
    for (idx, ch) in s.char_indices() {
        if context::is_wide(ch) {
            wide += 1;
        } else {
            narrow += 1;
        }
        if wide + (narrow + 2) / 3 > budget {
            cut = idx;
            break;
        }
    }
    let mut out: String = s[..cut].trim_end().to_string();
    out.push('…');
    out
}

fn section_weight(head: &str) -> usize {
    let up = head.to_ascii_uppercase();
    for (name, w) in SUMMARY_SECTION_WEIGHTS {
        if up.contains(name) {
            return *w;
        }
    }
    5
}

/// 摘要硬上限（P1）：按小节权重截断，保证总估算 ≤ max_tokens（0=不截断）。
///
/// 为什么不能只靠 prompt：实测 P0 版 prompt 写了「Target 1500-2500 tokens」，
/// 模型仍产出均值 6,966 / 最长 10,550 tokens——必须在代码里兜底。
/// 权重让 PENDING（下一步动作）拿 40%，即使截断也不会先丢它。
pub(super) fn cap_summary(summary: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || context::estimate_tokens(summary) <= max_tokens {
        return summary.to_string();
    }
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut cur_head: Option<String> = None;
    let mut cur_body = String::new();
    let mut preamble = String::new();
    for line in summary.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            if let Some(head) = cur_head.take() {
                sections.push((head, std::mem::take(&mut cur_body)));
            }
            cur_head = Some(format!("## {}", h.trim()));
        } else if cur_head.is_some() {
            cur_body.push_str(line);
            cur_body.push('\n');
        } else {
            preamble.push_str(line);
            preamble.push('\n');
        }
    }
    if let Some(head) = cur_head.take() {
        sections.push((head, cur_body));
    }
    if sections.is_empty() {
        return truncate_to_tokens(summary, max_tokens);
    }
    let mut out = String::new();
    if !preamble.trim().is_empty() {
        let pre_budget = (max_tokens * 5 / 100).max(16);
        out.push_str(&truncate_to_tokens(preamble.trim(), pre_budget));
        out.push('\n');
    }
    let used_pre = if out.is_empty() { 0 } else { context::estimate_tokens(&out) };
    let remaining = max_tokens.saturating_sub(used_pre);
    let total_weight: usize = sections.iter().map(|(h, _)| section_weight(h)).sum::<usize>().max(1);
    for (head, body) in &sections {
        let w = section_weight(head);
        let budget = (remaining * w / total_weight).max(16);
        let head_tokens = context::estimate_tokens(head) + 1;
        let body_budget = budget.saturating_sub(head_tokens).max(6);
        let trimmed = truncate_to_tokens(body.trim(), body_budget);
        out.push_str(head);
        out.push('\n');
        out.push_str(&trimmed);
        out.push('\n');
    }
    // 权重取整/多小节可能略微超限 → 再按总上限头截断（PENDING 在最前，优先保留）。
    if context::estimate_tokens(&out) > max_tokens {
        return truncate_to_tokens(&out, max_tokens);
    }
    out.trim_end().to_string()
}

/// 摘要有效性闸（P1）：空串或含替换字符 U+FFFD（模型退化乱码）→ 不可信，
/// 宁可走确定性裁剪，不把坏摘要注入后续上下文。
pub(super) fn valid_summary(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains('\u{FFFD}')
}

/// 摘要失败兜底标记（P0-3）：与 `compaction_marker` 同前缀（`[Context compaction]`），
/// memory 侧回滚按该前缀识别合成 user 消息。
fn fallback_marker(reason: &str) -> MemoryMsg {
    let brief = crate::tools_exec::truncate_chars(reason, 160);
    MemoryMsg {
        role: "user".into(),
        content: Some(format!(
            "[Context compaction] 旧史摘要生成失败（{brief}），已按确定性裁剪只保留最近消息；\
旧史原文仍归档在 memory 会话事件流。请基于保留的最近消息与后续消息继续任务，\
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
    /// 历史超过 COMPACT_TRIGGER（默认 0=禁用）**或**估算 token 超工作集预算
    /// （workset_budget）时，把保留窗口之外的旧史交 LLM 摘要，经 memory `summarize`
    /// 持久化，并就地替换本轮工作集。保留窗口按「至少一个完整工具组 + 最多占预算 15%」
    /// 选择（P0-2/P1）。摘要输出经 `cap_summary` 硬截断（P1），失败（llm 失败/空摘要/
    /// 无效摘要/memory 拒绝）→ 降级确定性裁剪（P0-3），主流程不受影响。
    /// trace 记录 gate / tokens / duration / summary_tokens（P0-5/P1）。
    ///
    /// P0 prompt caching（0.3.6）：默认关闭条数闸（只按 token 预算触发）——条数闸不看
    /// 实际 token，长会话里常在远低于预算时触发摘要，无谓重写历史前缀、打断缓存命中。
    /// 未触发压缩时原样返回历史，不做任何就地改写。
    pub(super) async fn maybe_compact(
        &self,
        src: &Envelope,
        session_id: &str,
        mut history: Vec<MemoryMsg>,
        cfg: &AgentLoopConfig,
        rounds: u32,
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
        // A5 轮次闸：同回合已跑轮数达阈值 → 允许压缩一次（0=禁用，缺省关闭）。
        let rounds_gate = cfg.compact_trigger_rounds > 0
            && rounds as usize >= cfg.compact_trigger_rounds;
        // A5 时间闸：距上次压缩已过 N 秒（无记录 = 本轮尚未压过 → 不命中）。
        let secs_gate = cfg.compact_trigger_secs > 0
            && self
                .last_compact
                .lock()
                .unwrap()
                .get(session_id)
                .map(|t| t.elapsed().as_secs() >= cfg.compact_trigger_secs)
                .unwrap_or(false);
        let Some(gate) = gate_name_ext(count_gate, token_gate, rounds_gate, secs_gate) else {
            return history;
        };
        // 记下本次压缩时刻：下一次时间闸以此为基准。
        self.last_compact
            .lock()
            .unwrap()
            .insert(session_id.to_string(), Instant::now());
        // P0 prompt caching：只在**真正要压缩**时才折叠旧工具结果（纯本地、不调 LLM）——
        // 压缩本就会重写旧史，折叠只是让摘要输入更小；若在未触发压缩时也折叠，会让
        // 每次 chat 开局都改写历史前缀，上游缓存整段失效。
        context::fold_old_tool_results(&mut history);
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
            // A5：摘要输入剥离思考链（<think>…</think>）。思考文本对摘要无信息量，
            // 却能把摘要输入撑大数倍、并诱导摘要模型复述推理。无 <think> 标记时原样返回。
            content: m.content.as_deref().map(strip_reasoning_for_summary),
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
            .plan_with_retry(
                src, session_id, &mut sum_msgs, None, None, cfg, &mut compaction_retries,
                // P1/0.3.8：正文上限 + 思考余量（只传正文上限会被 reasoning 吃光，
                // 实测导致 invalid summary 或只剩 125 tokens 摘要）。
                summary_call_max_tokens(cfg.compact_summary_tokens), None,
            )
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
        // P1 有效性闸：空/乱码摘要不可信 → 确定性裁剪（不把坏摘要写进上下文）。
        if !valid_summary(&summary) {
            tracing::warn!(target: ID, "compaction produced empty/invalid summary, falling back to deterministic trim");
            return self
                .compaction_fallback(src, session_id, history, split, budget, gate, tokens_before, started, "invalid summary")
                .await;
        }
        // P1 硬上限：模型常无视 prompt 的 token 目标（实测均值 6,966 tokens）→ 代码截断。
        let raw_summary_tokens = context::estimate_tokens(&summary);
        let summary = cap_summary(&summary, cfg.compact_summary_tokens);
        let summary_tokens = context::estimate_tokens(&summary);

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
                tracing::info!(target: ID, "context compacted (gate={gate}): {split} older messages summarized, kept {kept_non_sys}, summary_tokens {raw_summary_tokens}->{summary_tokens}");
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
                        "summary_tokens": summary_tokens,
                        "summary_raw_tokens": raw_summary_tokens,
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
        // 0.3.8：兜底也必须同步 memory 持久层。旧实现只在本地裁剪，持久层仍是全量旧史，
        // 下一轮 get 回来又超预算 → 每轮开头重复压缩 + 重建前缀（实测连续两轮首请求 0% 命中）。
        // keep_last 减 1 是去掉兜底刚插入的合成标记；真实保留消息数与 out 尾部一致。
        let kept_for_persist = kept.saturating_sub(1);
        let brief = crate::tools_exec::truncate_chars(reason, 160);
        let fb_summary = format!(
            "旧史摘要生成失败（{brief}），已按确定性裁剪只保留最近消息；\
旧史原文仍归档在 memory 会话事件流，必要时用工具重新读取关键文件，不要凭记忆断言被裁剪的内容。"
        );
        let persisted = match self
            .call(
                src,
                CAP_MEMORY,
                json!({
                    "op": "summarize",
                    "session_id": session_id,
                    "summary": fb_summary,
                    "keep_last": kept_for_persist,
                    "gate": gate,
                }),
                MEM_DEADLINE,
            )
            .await
        {
            Ok(v) if v.get("ok") == Some(&json!(true)) => true,
            Ok(v) => {
                tracing::warn!(target: ID, "compaction fallback memory.summarize rejected: {v}");
                false
            }
            Err(e) => {
                tracing::warn!(target: ID, "compaction fallback memory.summarize failed: {e}");
                false
            }
        };
        tracing::info!(target: ID, "compaction fallback (gate={gate}): kept {kept} messages, persisted={persisted}, {tokens_before} -> {tokens_after} tokens");
        self.trace(
            src,
            session_id,
            json!({
                "type": "compaction",
                "gate": gate,
                "fallback": true,
                "persisted": persisted,
                "reason": brief,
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

    /// A5：四闸命中名——轮次/时间闸单独命中，与旧双闸同时命中记 mixed。
    #[test]
    fn gate_name_ext_covers_rounds_and_secs() {
        assert_eq!(gate_name_ext(false, false, false, false), None);
        assert_eq!(gate_name_ext(false, false, true, false), Some("rounds"));
        assert_eq!(gate_name_ext(false, false, false, true), Some("secs"));
        assert_eq!(gate_name_ext(false, false, true, true), Some("rounds+secs"));
        assert_eq!(gate_name_ext(false, true, true, false), Some("mixed"));
        assert_eq!(gate_name_ext(true, false, false, true), Some("mixed"));
        assert_eq!(gate_name_ext(true, true, false, false), Some("both"));
    }

    /// A5：摘要输入剥离 <think> 段；无标记原样、未闭合尾段全丢。
    #[test]
    fn strip_reasoning_removes_think_blocks() {
        assert_eq!(strip_reasoning_for_summary("plain text"), "plain text");
        assert_eq!(
            strip_reasoning_for_summary("<think>secret 推理</think>结论"),
            "结论"
        );
        assert_eq!(
            strip_reasoning_for_summary("A<thinking>x</thinking>B<think>y</think>C"),
            "ABC"
        );
        assert_eq!(strip_reasoning_for_summary("A<THINK>x</THINK>B"), "AB");
        assert_eq!(
            strip_reasoning_for_summary("A<think>没闭合的思考"),
            "A",
            "未闭合尾段全部丢弃"
        );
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

    /// P0-2/P1：保留窗口至少覆盖最近完整工具组，且受预算 15% 封顶。
    #[test]
    fn choose_keep_covers_last_tool_group_and_caps_by_budget() {
        // 尾部是 assistant + 2 tool：keep_cfg=1 也要保留整组（3 条）
        let h = vec![m("user", "u1"), assistant_with_tool("c1"), m("tool", "t1"), m("tool", "t2")];
        assert_eq!(min_keep_messages(&h), 3);
        assert_eq!(choose_keep(&h, 1, 0), 3, "keep_cfg 小于完整组 → 扩到完整组");
        assert_eq!(choose_keep(&h, 10, 0), 4, "无预算上限时按 keep_cfg（封顶到 len）");

        // 预算封顶：每条 400 ASCII ≈ 104 tokens；budget=400 → 15% = 60 tokens → 只放得下最后 1 条
        let big = "x".repeat(400);
        let h2 = vec![m("user", &big), m("assistant", &big), m("user", &big), m("assistant", &big)];
        let k = choose_keep(&h2, 10, 400);
        assert_eq!(k, 1, "预算份额 15% 封顶到 1 条: {k}");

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

    /// 0.3.8：摘要调用必须给思考模型留 reasoning 余量（否则 1500 被思考吃光）。
    #[test]
    fn summary_call_max_tokens_reserves_reasoning_headroom() {
        assert_eq!(summary_call_max_tokens(1500), Some(4000), "正文 1500 + 思考余量 2500");
        assert_eq!(summary_call_max_tokens(0), None, "0=不限制");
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

    /// P1：摘要 prompt 必须包含结构化小节、反雪球纪律与长度目标。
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
            "RAW MATERIAL ONLY",
            "never copy it verbatim",
            "[Context compaction]",
            "1500 tokens",
            "concrete write/edit action",
        ] {
            assert!(SUMMARY_PROMPT.contains(key), "摘要 prompt 缺少 {key}");
        }
        assert!(SUMMARY_PROMPT.starts_with("Summarize the conversation history"), "保持既有前缀（既有用例断言）");
    }

    /// P1：摘要硬上限——超限时按小节截断，总估算 ≤ max_tokens，PENDING 优先保留。
    #[test]
    fn cap_summary_truncates_to_budget_and_keeps_pending() {
        let mut s = String::from("## PENDING (must do next)\n");
        for i in 0..80 {
            s.push_str(&format!("- pending item {i}: edit src/foo.rs line {i} to add sentences\n"));
        }
        s.push_str("## VERIFIED FACTS\n");
        for i in 0..200 {
            s.push_str(&format!("- fact {i}: src/bar.rs:{i} field Foo = {i}, error code K500\n"));
        }
        s.push_str("## REJECTED PATHS\n- do not pop stash (handoff red line)\n");
        let before = context::estimate_tokens(&s);
        assert!(before > 800, "样本应远超上限: {before}");
        let out = cap_summary(&s, 400);
        let after = context::estimate_tokens(&out);
        assert!(after <= 400, "截断后必须 ≤ 400 tokens，实际 {after}");
        assert!(out.starts_with("## PENDING"), "PENDING 必须排在最前: {}", &out[..out.len().min(40)]);
        assert!(out.contains("pending item 0"), "PENDING 开头内容保留");
        assert!(out.contains("## VERIFIED FACTS"), "后续小节标题保留");
        assert!(out.contains('…'), "截断处应有省略号");
        // 未超限时原样返回
        assert_eq!(cap_summary("## PENDING\n- short", 400), "## PENDING\n- short");
        // 0 = 不截断
        assert_eq!(cap_summary(&s, 0), s);
        // 无小节标题 → 头截断
        let plain = "x".repeat(4000);
        assert!(context::estimate_tokens(&cap_summary(&plain, 200)) <= 200);
    }

    /// P1：有效性闸——空串/乱码（U+FFFD）判无效。
    #[test]
    fn valid_summary_rejects_empty_and_garbled() {
        assert!(valid_summary("## PENDING\n- do X"));
        assert!(!valid_summary(""));
        assert!(!valid_summary("   \n "));
        assert!(!valid_summary("## PENDING\n- 乱码\u{FFFD}here"));
    }
}
