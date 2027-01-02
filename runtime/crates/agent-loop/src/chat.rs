//! ReAct 主循环与 LLM 规划（R12 拆分自 lib.rs）。
//!
//! 职责：`chat_body` / `chat_run`（主状态机循环）、`finish`（收敛）、`perceive` /
//! `observe`（记忆读写）、`plan` / `plan_with_retry`（LLM 调用 + T3 瞬态重试 +
//! P8 超限降级）、`max_rounds`（生效轮次上限）、用户消息装配（`build_user_msg` /
//! `text_attach_limit` / `base64_decode_utf8`）与历史窗口（`apply_history_limit`）。

use super::budget::{is_transient_kernel_err, is_transient_llm_error, ChatBudget, StopReason, UsageAcc, WRAP_UP_DEADLINE, WRAP_UP_READ_ONLY, WRAP_UP_ROUND_LIMIT};
use super::call_agent::call_agent_spec;
use super::config::AgentLoopConfig;
use super::dispatch_agent::dispatch_agent_spec;
use super::subagent::{handoff_section, task_spec, BudgetSnap};
use super::tools_exec::truncate_chars;
use super::trace::stream_file_for;
use super::*;
use std::time::Instant;

/// R3：把用户附件装配进 user 消息。
///
/// - 图片（mime 以 image/ 开头）→ 结构化 `attachments` 字段，由 llm-adapter 按
///   provider 协议映射（OpenAI 兼容 image_url data URI / ollama native images 数组）；
/// - 文本文件 → 直接拼入 content（一次内嵌，超限截断并标注）——provider 无需感知；
/// - 其他二进制类型 → 不内嵌内容，content 中注明名称与类型（不静默丢弃）。
pub(super) fn build_user_msg(
    user_text: &str,
    attachments: Option<&[Attachment]>,
    text_attach_limit: usize,
) -> MemoryMsg {
    let Some(list) = attachments else {
        return MemoryMsg {
            role: "user".into(),
            content: Some(user_text.to_string()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        };
    };
    let limit = text_attach_limit;
    let mut content = String::from(user_text);
    let mut images: Vec<Attachment> = Vec::new();
    for a in list {
        if a.mime.starts_with("image/") {
            images.push(a.clone());
            continue;
        }
        if a.mime.starts_with("text/") || a.mime == "application/json" {
            let decoded = base64_decode_utf8(&a.data_b64);
            let body = truncate_chars(&decoded, limit);
            content.push_str(&format!("\n\n[附件: {}]\n```\n{}\n```", a.name, body));
            continue;
        }
        content.push_str(&format!("\n\n[附件: {}]（类型 {}，内容未内嵌）", a.name, a.mime));
    }
    MemoryMsg {
        role: "user".into(),
        content: Some(content),
        tool_calls: None,
        tool_call_id: None,
        attachments: if images.is_empty() { None } else { Some(images) },
    }
}

/// 裸 base64 → UTF-8 字符串（尽力而为：解码失败按原样透传，由模型侧感知）。
pub(super) fn base64_decode_utf8(b64: &str) -> String {
    use base64::Engine as _;
    let cleaned: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    match base64::engine::general_purpose::STANDARD.decode(cleaned.as_bytes()) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => b64.to_string(),
    }
}

/// 感知窗口（PLAN R3）：HISTORY_LIMIT 只裁剪**发给 LLM 的工作集**，且必须发生在
/// 压缩判断之后——修复前截断在前，LIMIT < TRIGGER 时压缩永不触发（memory 无限增长
/// 且旧史被静默丢弃）。
pub(super) fn apply_history_limit(history_limit: usize, mut msgs: Vec<MemoryMsg>) -> Vec<MemoryMsg> {
    if history_limit > 0 && msgs.len() > history_limit {
        msgs = msgs.split_off(msgs.len() - history_limit);
    }
    msgs
}


/// P1 行为护栏：识别「只宣布接下来要做什么、却没有调用任何工具」的收尾。
/// 实测 lane-5010-0：66 轮 / 90 次工具调用 / 17 分钟后，最后一条正文只有
/// 「现在开始撰写方案稿。」（reasoning 28K 字符里已把六节方案想完），回合结束、文件没落盘。
/// 命中则注入一次提醒续跑，而不是把它当最终答复收尾。
/// P2 同回合去重：只对确定性只读工具生效——同一回合内相同参数重复调用时复用首次结果，
/// 不重复执行子进程/文件读取。写类工具绝不缓存（重复写可能就是模型有意的修改）。
fn is_turn_dedupable_tool(name: &str) -> bool {
    matches!(name, "read_file" | "list_dir" | "grep" | "symbols_search" | "web_read")
}

/// A3：只读工具——互不共享写状态，可在同一波次内并发执行。
/// 写类工具（write_file / edit_file / bash / 技能工具…）一律串行：它们可能改同一文件，
/// 并发会互相覆盖（旧实现整波 join_all 并发，写工具也在其中）。
fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "list_dir" | "grep" | "symbols_search" | "web_read" | "web_search"
    )
}

/// A3 轮次计时：把一次 chat 回合的墙钟拆成三段，用于回答「时间花在哪」——
/// `llm_ms` = LLM 调用累计（provider 上报 elapsed_ms 之和）；`tool_ms` = 工具波次累计
/// （波次墙钟，含并发等待）；`idle_gap_ms` = 其余（编排、压缩、落盘、observe 等）。
/// 三者恒满足 llm_ms + tool_ms + idle_gap_ms == wall_ms()（idle 取差值得来）。
#[derive(Clone, Copy)]
pub(crate) struct Timings {
    started: Instant,
    pub(crate) llm_ms: u64,
    pub(crate) tool_ms: u64,
}

impl Default for Timings {
    fn default() -> Self {
        Self { started: Instant::now(), llm_ms: 0, tool_ms: 0 }
    }
}

impl Timings {
    fn wall_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    fn idle_gap_ms(&self) -> u64 {
        self.wall_ms().saturating_sub(self.llm_ms + self.tool_ms)
    }
}

pub(super) fn looks_like_action_announcement(answer: &str) -> bool {
    let t = answer.trim();
    if t.is_empty() || t.chars().count() > 200 {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "现在开始",
        "开始撰写",
        "开始编写",
        "开始修改",
        "开始实现",
        "接下来我",
        "接下来将",
        "我将开始",
        "我将撰写",
        "我来撰写",
        "我来写",
        "我来改",
        "马上开始",
        "即将开始",
        "准备开始",
        "i will now",
        "now i'll",
        "now i will",
        "let me start",
        "let me write",
        "let me now",
        "i'll now",
        "i'm going to",
        "i am going to",
    ];
    PATTERNS.iter().any(|p| t.contains(p) || lower.contains(p))
}

/// 把工作集里的 system 统一规范化（P2）：**只保留一个**、取最后一条、空内容视为无，
/// 且置顶。返回规范的 system（`None` = 无 system）与非 system 的消息（保持相对顺序）。
///
/// 为什么不假定 `msgs[0]` 是 system：持久化历史里的 system 可能位于任意位置（见
/// `chat.rs` 里历史被直接追加在动态 system 之后），任何「只裁首条之外」或「固定保留
/// `msgs[0]`」的假设都会把非 system 的头当 system 留下、把真正的 system 漏掉。
/// 为什么只留一个：多个 system 会与动态 system 冲突、污染上下文（Memory 侧
/// `summarize` 亦同此规则，见 memory_plugin.ts 的 M3 注释）。
pub(super) fn split_system(msgs: Vec<MemoryMsg>) -> (Option<MemoryMsg>, Vec<MemoryMsg>) {
    let mut sys: Option<MemoryMsg> = None;
    let mut rest: Vec<MemoryMsg> = Vec::with_capacity(msgs.len());
    for m in msgs {
        if m.role == "system" {
            // 只采信**非空**的 system；空内容 system 等同无 system。
            if m.content.as_deref().map(|c| !c.trim().is_empty()).unwrap_or(false) {
                sys = Some(m); // 后出现的覆盖先出现的 = 取最后一条
            }
        } else {
            rest.push(m);
        }
    }
    (sys, rest)
}

/// 就地给 system 追加文本（deferred 工具摘要、同波次批处理纪律等）。P2：不假定
/// `messages[0]` 是 system——取规范化后的唯一 system；无 system（病态）则不改。
/// 0.3.2：请求是否要求「仅本轮」（不带会话历史）。
/// 认 none / off / 本轮 / only 几种写法，其余（含 None / "full"）一律按完整上下文。
pub(super) fn context_mode_is_off(mode: Option<&str>) -> bool {
    matches!(
        mode.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("none") | Some("off") | Some("本轮") | Some("only") | Some("local")
    )
}

/// 派来的活（`ChatReq.from_dispatch`）追加到 system 尾部的那句：与摘掉 `dispatch_agent`
/// 配套——模型看不见工具但仍可能按旧习惯尝试/解释，写明原因才不会去兜圈子找别的 agent。
pub(super) const FROM_DISPATCH_SYSTEM_NOTE: &str =
    "\n\n这是派给你的活，自己做完，不要再派（本轮已禁用 dispatch_agent）。";

/// 派来的活：从**下发清单**里摘掉 `dispatch_agent`（`tools` 与 `visible` 同口径）。
/// 执行闸在 `tools_exec.rs`（`preset_rt.from_dispatch`）——只摘清单等于白名单是装饰。
pub(super) fn strip_dispatch_agent_tool(tools: &mut Vec<ToolSpec>, visible: &mut Vec<ToolSpec>) {
    tools.retain(|t| t.name != RESERVED_DISPATCH_AGENT);
    visible.retain(|t| t.name != RESERVED_DISPATCH_AGENT);
}

pub(super) fn append_to_system(messages: &mut [MemoryMsg], extra: &str) {
    if let Some(sys) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == "system" && m.content.as_deref().map(|c| !c.trim().is_empty()).unwrap_or(false))
    {
        if let Some(c) = sys.content.as_mut() {
            c.push_str(extra);
        }
    }
}

/// 工作集尾部裁剪（P0-C）：按 **token 预算**保留最近若干条消息，裁掉更早的。
///
/// 为什么需要（实测依据）：旧实现压缩后持久层留 30 条（现 `COMPACT_KEEP` 缺省 10，
/// 且压缩侧按工作集预算 25% 封顶，见 compaction.rs::choose_keep），每条工具结果可达
/// 8K 字符——30 条合计约 120K tokens。于是每个请求的 cache_read 平台值高达 170–200K，而当日
/// **77.1%** 的 credits 来自 cache_read（单价是 input 的 32%）。
///
/// 与 `apply_history_limit`（按条数）的区别：条数与 token 量不同步——一条
/// 8K 字符的工具结果顶得上一百条短消息，故这里按 token 裁。
///
/// 纪律（与既有裁剪一致）：
/// - 只裁**发给 LLM 的工作集**，不动持久层（memory 仍留全量，可回看/回滚）；
/// - system 统一规范化（P2）：**只保留一个**、取最后一条非空、不假定在首位；
///   其余多 system 一律剔除（动态 system 由调用方另置）；
/// - 裁剪后前缘的**孤儿 tool 消息**必须丢弃（其配对的 assistant.tool_calls
///   已被裁掉，孤儿回喂会被 provider 拒收）——同 `halve_window` 的处置。
pub(super) fn trim_workset_by_tokens(msgs: Vec<MemoryMsg>, budget: usize) -> Vec<MemoryMsg> {
    if budget == 0 || msgs.len() <= 1 {
        return msgs;
    }
    if super::context::estimate_messages(&msgs) <= budget {
        return msgs;
    }
    // system 统一规范化后再按 token 裁：不假定首条是 system、只留一个（取最后一条非空）。
    let (sys, rest) = split_system(msgs);
    // 从尾部往前留，累计到预算为止；system 的 token 先预扣。
    // 单条超预算时**跳过**它继续看更小的（不 break）——否则一条巨型工具结果
    // 会把后面所有小消息一起挤掉（实测每条工具结果可达 8K 字符，而 user 消息
    // 只有几十字符；break 会让模型连「用户在问什么」都看不到）。
    let mut kept: Vec<MemoryMsg> = Vec::new();
    let mut used = sys
        .as_ref()
        .map(|m| super::context::estimate_tokens(m.content.as_deref().unwrap_or("")) + 4)
        .unwrap_or(0);
    for m in rest.iter().rev() {
        let est = super::context::estimate_tokens(m.content.as_deref().unwrap_or("")) + 4;
        if used + est > budget {
            continue;
        }
        used += est;
        kept.push(m.clone());
    }
    kept.reverse();
    let mut out: Vec<MemoryMsg> = Vec::with_capacity(kept.len() + 1);
    if let Some(s) = sys {
        out.push(s);
    }
    out.extend(kept);
    // 前缘孤儿 tool 消息：其 assistant(tool_calls) 载体已被裁掉 → 丢弃。
    // 头可能是 system（占 1 条）也可能无 system（占 0 条），故从前缀长度起扫。
    let head = if out.first().map(|m| m.role == "system").unwrap_or(false) { 1 } else { 0 };
    if let Some(first_real) = out.iter().enumerate().skip(head).find(|(_, m)| m.role != "tool").map(|(i, _)| i) {
        if first_real > head {
            out.drain(head..first_real);
        }
    } else if out.len() > head {
        out.truncate(head); // 病态：全剩 tool 消息 → 只留 system 头（或无 system 则清空）
    }
    out
}

/// 截断（length）续写指令：显式关掉「再想一想」，要求直接产出正文。
///
/// 为什么不能只是「重发一次同样的请求」：旧代码的注释判断「重试同输入大概率复现」
/// ——那个判断是对的。推理模型（DeepSeek-R1 族等）先写 reasoning 再写正文，两者
/// **共用同一个输出上限**；上限被思考吃光时，同输入同上限必然再吃光一次。能救回来
/// 的唯一前提是同时改变两件事：① 腾出输出余量（缩短 prompt）；② 明令禁止继续思考。
/// 二者缺一，续写就只是多烧一次钱。
const LENGTH_RESUME_NUDGE: &str = "[系统] 上一轮输出预算在思考阶段就耗尽了（finish_reason=length），没有留下任何正文。\
这通常意味着上下文太长、留给回答的余量太小。请**跳过所有思考**，直接行动：\
任务还没完成就立刻调用工具继续（例如 write_file 落盘、edit_file 修改、bash 执行），不要先写计划或宣布将要做什么；\
如果确实已经完成，就直接给出最终结论。不要重复已做过的只读勘察。";

/// 续写后仍截断：此时才真的收敛，并把可行动的旋钮一并告诉用户。
///
/// 旧文案断言「被 max_tokens 截断」，但本模块与 openai_compat provider 都
/// **从不设置 max_tokens**——指着一个不存在的字段让人去查，是误导性诊断。
const LENGTH_EXHAUSTED_MSG: &str = "输出预算耗尽且无正文（finish_reason=length）：模型把整个输出上限花在了推理 token 上，没有留下正文。\
已自动腾出窗口并请求直接作答一次，仍然耗尽。可行动项：\
① 缩小本轮任务；② 清空会话历史重开；③ 设环境变量 LLM_MAX_TOKENS（如 8192）给输出一个明确上限，\
未设时输出上限由网关按「窗口 − prompt」自定；④ 设 LLM_CONTEXT_TOKENS 让本地在发送前就收紧上下文。";

/// 上下文交接（handoff）：把「还在干什么」压成一条可执行摘要，然后清空工作集。
///
/// 为什么不让模型自己写摘要：写摘要本身要消耗输出预算，而触发交接的正是
/// **输出预算已经没了**（finish_reason=length，推理 token 吃光上限）。所以交接内容
/// 必须是**确定性拼装**——原始请求、已调用的工具序列、上一轮正文尾部，三者都在
/// 宿主手里，不依赖模型配合。这也是「换上下文」与「开新会话」的区别：
/// 用户不用重新说一遍，工作也不会重做。
fn build_handoff_text(
    user_text: &str,
    steps: &[StepRecord],
    last_answer: &str,
    cause: &str,
    n: usize,
) -> String {
    // 截断是硬要求：摘要本身也会占用新上下文的预算，超过约 2K 字符就失去意义。
    let head = crate::tools_exec::truncate_chars(user_text, 1200);
    let tail = crate::tools_exec::truncate_chars(last_answer, 600);
    let recent: Vec<String> = steps
        .iter()
        .rev()
        .take(10)
        .rev()
        .map(|s| format!("r{} {}", s.round, s.tool))
        .collect();
    let mut out = String::new();
    out.push_str(&format!(
        "[系统] 上下文已满（{cause}），已自动切换到全新上下文继续同一个任务（第 {n} 次交接）。\n\
         纪律：**不要重来、不要向用户提问、不要复述已完成的事**，直接接着做没做完的部分；\n\
         需要细节就用工具重新读取，不要凭记忆断言。\n\n"
    ));
    out.push_str(&format!("【原始请求】\n{head}\n\n"));
    if !recent.is_empty() {
        out.push_str(&format!("【已执行动作（最近）】{}\n\n", recent.join(" → ")));
    }
    if !tail.trim().is_empty() {
        out.push_str(&format!("【上一轮正文尾部】\n{tail}\n\n"));
    }
    out.push_str("【下一步】继续未完成的工作；已完成的部分不要重做。");
    out
}

/// 清空工作集但保留唯一 system（动态 system 权威，历史 system 一律丢弃），
/// 再把交接摘要作为唯一的 user 消息放进新上下文。
fn reset_context_for_handoff(messages: &mut Vec<MemoryMsg>, handoff: String) {
    let sys = messages.iter().rev().find(|m| m.role == "system").cloned();
    let mut out: Vec<MemoryMsg> = Vec::with_capacity(2);
    if let Some(s) = sys {
        out.push(s);
    }
    out.push(MemoryMsg {
        role: "user".into(),
        content: Some(handoff),
        tool_calls: None,
        tool_call_id: None,
        attachments: None,
    });
    *messages = out;
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    fn step(round: u32, tool: &str) -> StepRecord {
        StepRecord { round, tool: tool.into(), ms: 1 }
    }

    /// 交接摘要必须带三样东西：原始请求、已执行动作、下一步指令——
    /// 少任何一样，新上下文都会「不知道在干什么」而重做或反问。
    #[test]
    fn handoff_text_carries_request_steps_and_next_step() {
        let t = build_handoff_text(
            "把六项 UI 改完并发版",
            &[step(1, "read_file"), step(2, "edit_file")],
            "已改完 3 项",
            "输出预算耗尽",
            1,
        );
        assert!(t.contains("把六项 UI 改完并发版"));
        assert!(t.contains("r1 read_file"));
        assert!(t.contains("r2 edit_file"));
        assert!(t.contains("已改完 3 项"));
        assert!(t.contains("【下一步】"));
        assert!(t.contains("第 1 次交接"));
    }

    /// 摘要不能把新上下文再撑爆：原文 10K 字符进来，出去必须远小于它。
    #[test]
    fn handoff_text_is_bounded() {
        let huge = "x".repeat(10_000);
        let t = build_handoff_text(&huge, &[], &huge, "工作集超预算", 2);
        assert!(t.chars().count() < 3_000, "handoff text too big: {}", t.chars().count());
    }

    /// 交接后工作集必须是「1 条 system + 1 条 user」，历史一律丢弃——
    /// 否则换上下文等于没换（旧的巨型工具结果还在里面）。
    #[test]
    fn reset_keeps_single_system_and_drops_history() {
        let mut msgs = vec![
            MemoryMsg { role: "system".into(), content: Some("SYS".into()), tool_calls: None, tool_call_id: None, attachments: None },
            MemoryMsg { role: "user".into(), content: Some("旧问题".into()), tool_calls: None, tool_call_id: None, attachments: None },
            MemoryMsg { role: "tool".into(), content: Some("y".repeat(50_000)), tool_calls: None, tool_call_id: None, attachments: None },
        ];
        reset_context_for_handoff(&mut msgs, "HANDOFF".into());
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[0].content.as_deref(), Some("SYS"));
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[1].content.as_deref(), Some("HANDOFF"));
    }
}

/// 为续写腾出输出余量：把工作集压到 `budget` 以内，返回实际让出的 token 估算。
///
/// 语义纪律（与 `trim_workset_by_tokens` 一致）：只动**本轮发给模型的工作集**，
/// 不碰持久层；system 保留唯一一条；裁掉前缘孤儿 tool 消息。
/// 返回 0 表示没腾出东西（工作集本就很短）——此时续写仍值得一试：关掉思考本身
/// 就能把预算还给正文，这正是续写指令存在的意义。
fn make_room_for_resume(messages: &mut Vec<MemoryMsg>, cfg: &AgentLoopConfig, budget: usize) -> usize {
    let before = super::context::estimate_messages(messages);
    if before <= budget || budget == 0 {
        return 0;
    }
    // 工具结果先减半再裁条数：工具结果通常是工作集里最肥的一块，而「用户在问什么」
    // 往往在很靠前的 user 消息里，按条数硬砍会先把它砍掉。
    if cfg.tool_result_limit > 0 {
        let half = (cfg.tool_result_limit / 2).max(256);
        for m in messages.iter_mut() {
            if m.role == "tool" {
                if let Some(c) = m.content.as_deref() {
                    if c.chars().count() > half {
                        m.content = Some(crate::tools_exec::truncate_chars(c, half));
                    }
                }
            }
        }
    }
    let tail = std::mem::take(messages);
    *messages = trim_workset_by_tokens(tail, budget);
    before.saturating_sub(super::context::estimate_messages(messages))
}

impl AgentLoopPlugin {
    /// 感知：拉取会话**全量**历史（不做窗口裁剪）。
    /// 窗口与压缩的顺序见 `apply_history_limit`（PLAN R3：先压缩判断，后窗口裁剪）。
    pub(super) async fn perceive(&self, src: &Envelope, session_id: &str) -> Result<Vec<MemoryMsg>, KernelError> {
        let v = self
            .call(src, CAP_MEMORY, json!({"op": "get", "session_id": session_id}), MEM_DEADLINE)
            .await?;
        let msgs: Vec<MemoryMsg> =
            serde_json::from_value(v.get("messages").cloned().unwrap_or(Value::Null)).unwrap_or_default();
        Ok(msgs)
    }

    /// 规划：调用 LLM（含/不含工具）。
    ///
    /// `stream` = Some((旁路文件绝对路径, 本轮 sid))：llm-adapter 据此在生成过程中把
    /// 增量写往该文件，宿主 tail 后经 SSE 推前端（guest 协议为 unary，插件无反向通道）。
    /// None 时行为与流式改造前完全一致。
    pub(super) async fn plan(
        &self,
        src: &Envelope,
        messages: &[MemoryMsg],
        tools: Option<&[ToolSpec]>,
        stream: Option<(&str, &str)>,
        cfg: &AgentLoopConfig,
        max_tokens: Option<usize>,
    ) -> Result<LlmChatResp, KernelError> {
        let mut payload = json!({"op": "chat", "messages": messages});
        // P1 压缩摘要限流：只对摘要调用设置输出上限，避免摘要把思考/正文写成上万 token
        // （实测单次摘要均值 6.9K tokens，是长会话的重要开销）。普通对话不设，仍由网关自定。
        if let Some(m) = max_tokens {
            if m > 0 {
                payload["max_tokens"] = json!(m);
            }
        }
        // L2+L3：`LLM_CONTEXT_TOKENS` 语义为「上下文窗口」——随 payload 透传 num_ctx，
        // ollama native 映射 options.num_ctx（本地估算闸与服务端窗口对齐，一处配置两侧生效）。
        // L7：仅本地窗口型 provider 生效（config::from_env 内部判定 LLM_PROVIDER，
        // 云端 API / 非名单 provider 返回 0 = 不下发且 token 闸禁用——避免为本地调小的窗口
        // 误压云端历史）。注意 provider 取自 host 启动时 env：Web 热切换 provider 后本判定
        // 滞后，重启校正（provider 切换低频，可接受）。
        let window = cfg.context_window;
        if window > 0 {
            payload["num_ctx"] = json!(window);
        }
        if let Some(t) = tools {
            if !t.is_empty() {
                payload["tools"] = json!(t);
            }
        }
        if let Some((path, sid)) = stream {
            payload["stream_path"] = json!(path);
            payload["sid"] = json!(sid);
        }
        let v = self.call(src, CAP_LLM, payload, llm_step_deadline()).await?;
        Ok(serde_json::from_value(v).unwrap_or(LlmChatResp {
            ok: false,
            content: None,
            tool_calls: vec![],
            model: String::new(),
            finish_reason: String::new(),
            error: Some(json!({"code": "LLM_BAD_SHAPE", "message": "llm-adapter 返回了无法解析的响应"})),
            reasoning: None,
            usage: None,
            elapsed_ms: None,
            http_attempts: None,
        }))
    }

    /// 规划 + 重试（T3 + P8）。消息按 `&mut Vec` 传入：P8 降级时在原缓冲上收缩窗口，
    /// 调用方（chat_run）随即可见，不引入每轮克隆。
    ///
    /// - T3 瞬态重试：限流/超时/网关类失败按指数退避重试（base×2^n，单次封顶 8s），
    ///   成功或确定性失败立即返回；重试经 trace 落审计日志（type=retry）。
    /// - P8 超限降级（R7/R8）：provider 侧 `CONTEXT_OVERFLOW`（确定性但可行动，估算闸漏网
    ///   时的 provider 终审）→ 未降级过则窗口/额度减半（`context::degrade`）重试一次；
    ///   再超 → 原错误收敛，不进入重试风暴。与 T3 正交：一个接瞬态退避，一个接超限降级。
    pub(super) async fn plan_with_retry(
        &self,
        src: &Envelope,
        session_id: &str,
        messages: &mut Vec<MemoryMsg>,
        tools: Option<&[ToolSpec]>,
        stream: Option<(&str, &str)>,
        cfg: &AgentLoopConfig,
        retries: &mut u32,
        max_tokens: Option<usize>,
        env_tail: Option<&MemoryMsg>,
    ) -> Result<LlmChatResp, KernelError> {
        let attempts = cfg.retry_attempts;
        let base = cfg.retry_base_ms;
        let mut attempt: u32 = 0;
        let mut degraded = false; // P8：本轮 chat 是否已做过超限降级（只做一次）
        loop {
            let t0 = Instant::now();
            // P0 prompt caching（0.3.6）：动态环境上下文只在**本次请求**的尾部追加，
            // 不写回 messages / memory。旧实现把它推进工作集并随轮次留在历史中间，
            // 下一轮它从中间消失 → 前缀从该位置起逐字节失配，缓存整段失效。
            let composed: Option<Vec<MemoryMsg>> = env_tail.map(|tail| {
                let mut v = messages.clone();
                v.push(tail.clone());
                v
            });
            let request: &[MemoryMsg] = composed.as_deref().unwrap_or(messages.as_slice());
            let res = self.plan(src, request, tools, stream, cfg, max_tokens).await;
            // 请求快照（P2）：每次 LLM 调用追加一行摘要（system/消息/工具 hash + 结果 + 耗时），
            // 用于事后核对「模型当时到底收到了什么」；失败 attempt 同样留痕。
            {
                let (outcome, code) = match &res {
                    Err(e) => ("error", Some(e.code().to_string())),
                    Ok(r) if !r.ok => (
                        "error",
                        r.error
                            .as_ref()
                            .and_then(|e| e.get("code"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    ),
                    Ok(_) => ("ok", None),
                };
                super::request_log::record(
                    session_id,
                    attempt,
                    request,
                    tools,
                    outcome,
                    code.as_deref(),
                    t0.elapsed().as_millis() as u64,
                    degraded,
                );
            }
            if !degraded {
                let overflow = matches!(&res, Ok(r) if
                    r.error.as_ref().and_then(|e| e.get("code")).and_then(Value::as_str) == Some("CONTEXT_OVERFLOW"));
                if overflow {
                    degraded = true;
                    let taken = std::mem::take(messages);
                    *messages = context::degrade(taken, cfg);
                    tracing::warn!(target: ID, session = %session_id, "llm context overflow, halving window/limits and retrying once");
                    self.trace(
                        src,
                        session_id,
                        json!({"type": "retry", "where": "llm.chat", "reason": "CONTEXT_OVERFLOW", "degraded": true}),
                    )
                    .await;
                    continue;
                }
            }
            let transient = match &res {
                Err(e) => is_transient_kernel_err(e),
                Ok(r) => !r.ok && r.error.as_ref().map(is_transient_llm_error).unwrap_or(false),
            };
            if !transient || attempt >= attempts {
                return res;
            }
            let delay = base.saturating_mul(1u64 << attempt.min(4)).min(8000);
            let reason = match &res {
                Err(e) => e.to_string(),
                Ok(r) => r.error.as_ref().map(|e| e.to_string()).unwrap_or_default(),
            };
            tracing::warn!(target: ID, session = %session_id, attempt, delay, "llm transient failure, retrying: {reason}");
            *retries += 1;
            self.trace(
                src,
                session_id,
                json!({"type": "retry", "where": "llm.chat", "attempt": attempt + 1, "delay_ms": delay, "reason": reason}),
            )
            .await;
            tokio::time::sleep(Duration::from_millis(delay)).await;
            attempt += 1;
        }
    }

    /// 观察：写入记忆。返回是否成功——LOOP-P2/A2：append 失败意味着持久层与内存工作集
    /// 开始分叉（下一轮 perceive 拉到的历史缺这段），继续跑只会放大错位。由调用方在
    /// 关键写入点（开局用户消息 / 每轮工具结果）按连续失败计数熔断；提醒与最终答案
    /// 仍尽力而为（失败只告警——在最终答案上熔断会把已生成的答案整个丢掉，更糟）。
    pub(super) async fn observe(&self, src: &Envelope, session_id: &str, msgs: &[MemoryMsg]) -> bool {
        match self
            .call(src, CAP_MEMORY, json!({"op": "append", "session_id": session_id, "messages": msgs}), MEM_DEADLINE)
            .await
        {
            Ok(_) => {
                self.append_fails.store(0, Ordering::SeqCst);
                true
            }
            Err(e) => {
                let n = self.append_fails.fetch_add(1, Ordering::SeqCst) + 1;
                tracing::warn!(target: ID, "memory append failed（连续 {n} 次）: {e}");
                false
            }
        }
    }

    /// ReAct 主循环。委派深度由 `ChatReq.depth` 随链携带（0=顶层），
    /// 不使用插件级共享计数——并发下各链深度互不挤占。
    pub(super) async fn chat_body(&self, env: &Envelope) -> Value {
        let Ok(req) = serde_json::from_value::<ChatReq>(env.payload.clone()) else {
            return json!({"ok": false, "error": {"code": "K400", "message": "chat 请求需 {session_id, user_text}"}});
        };
        // 开局清残留取消标志（chat 结束时也会清理——双保险，防误杀同 session 下轮对话）
        self.cancels.lock().unwrap().remove(&req.session_id);
        // 同会话并发闸（LOOP-P2/A1）：拿不到闸 = 该 session 已有进行中的 chat。直接 409
        // 而非排队——排队会把两次对话串成隐式顺序，用户在另一窗口看到的还是错乱。
        let gate = {
            let mut m = self.session_chats.lock().unwrap();
            m.entry(req.session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _permit = match gate.try_lock() {
            Ok(p) => p,
            Err(_) => {
                return json!({"ok": false, "error": {"code": "K409", "message": "该会话已有进行中的对话，拒绝并发 chat（会互踩取消/流式/回滚定位）；请等待完成或先停止当前回合"}});
            }
        };
        // Q 轮：标记在途 chat（显式队列据此决定 steer 注入 / pump 延迟启动）。
        queue::mark_active(&req.session_id, true);
        let out = self.chat_run(env, &req).await;
        // G 轮：回合交接（回填 + 终结）。
        //
        // 为什么放在包装层而不是 chat_run 内部：`chat_run` 有 20 个 return 出口
        // （取消 / 预算硬停 / context 溢出 / LLM 失败 / 空答案 / 轮次耗尽…），
        // 逐口补终结既容易漏，也会让每个出口都变长。这里只有一个出入口，
        // 且 `chat_run` 已经把暂停写进了 turn 文件——包装层**读文件**即得真相，
        // 不必让两个函数共享可变状态。
        let mut out = out;
        // 本轮事件已由 chat_run 全部写完，现在取到的 `end_cursor` 就是本轮终点。
        //
        // 为什么是 `trace.meta` 而不是 `trace.read(after=0).next`（P1 修复，改前必读）：
        // `trace.read` 是**分页**接口（单页 ≤800 条 / 约 1MB 双预算），它的 `next` 是
        // 「本页已消费到第几条」，不是「trace 一共有多少条」。旧实现把首页 `next` 当
        // 回合终点，于是长 trace（>800 事件）的 `end_cursor` 被永久钉在首页边界上：
        // 补播区间变短、`turn/replay` 少给后半程事件——静默丢内容，且只在长会话里出现。
        // 真实末尾只能由 Memory 侧的 `trace.meta.end_cursor`（= traceOffsets().length）
        // 提供，见 memory_plugin.ts 的 trace.meta 注释。
        //
        // 失败（内核超时/能力缺失）→ None，由下方 `unwrap_or_else` 退化为 turn 里已记录的
        // `end_cursor`：补播会少给，但不会给错。
        let trace_next = self
            .call(env, CAP_MEMORY, json!({"op": "trace.meta", "session_id": req.session_id}), MEM_DEADLINE)
            .await
            .ok()
            .and_then(|v| v.get("end_cursor").and_then(Value::as_u64));
        let turn_meta = (|| {
            let store = turn::TurnStore::open()?;
            // chat_run 里建的 turn 是**最新一条非终结态**；按 started_at 倒序取第一条即可
            // （同一会话有并发闸，不会有第二条 running）。
            let turn_id = out
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    store
                        .list_session(&req.session_id)
                        .into_iter()
                        .find(|t| !turn::is_terminal(t.get("status").and_then(Value::as_str).unwrap_or("")))
                        .and_then(|t| t.get("turn_id").and_then(Value::as_str).map(str::to_string))
                })?;
            let mut turn = store.load(&turn_id)?;
            let paused = out.get("paused").and_then(Value::as_bool) == Some(true)
                || turn.get("status").and_then(Value::as_str) == Some("paused");
            if !paused {
                let ok = out.get("ok").and_then(Value::as_bool) == Some(true);
                let end_cursor = trace_next
                    .unwrap_or_else(|| turn.get("end_cursor").and_then(Value::as_u64).unwrap_or(0));
                turn::mark_terminal(&mut turn, if ok { "done" } else { "failed" }, end_cursor);
                store.save(&turn);
            }
            Some(turn)
        })();
        if out.is_object() {
            match turn_meta {
                Some(t) => {
                    out["turn_id"] = t.get("turn_id").cloned().unwrap_or(Value::Null);
                    out["turn_status"] = t.get("status").cloned().unwrap_or(Value::Null);
                    out["start_cursor"] = t.get("start_cursor").cloned().unwrap_or(Value::Null);
                    out["end_cursor"] = t.get("end_cursor").cloned().unwrap_or(Value::Null);
                    if let Some(p) = t.get("pending").cloned().filter(|p| !p.is_null()) {
                        out["pending"] = p;
                    }
                }
                // 回合持久化不可用（无写权限/无目录）：**不加字段**。加 null 会让前端
                // 以为「这轮没有 id」，而真相是「这套部署不支持补播」——两者处置不同。
                None => {}
            }
        }
        self.cancels.lock().unwrap().remove(&req.session_id);
        // 空间卫生（A4）：会话级瞬态表逐出，防长驻进程无界增长。
        // turn_starts：fresh_artifact 仅回合内消费，chat 结束即失效可清；
        // sid_seq：逐出后 next_sid 以全局 sid_floor 下限重新播种（严格大于历史已发值），
        // 跨回合 sid 不碰撞语义不变。
        self.turn_starts.lock().unwrap().remove(&req.session_id);
        self.sid_seq.lock().unwrap().remove(&req.session_id);
        // P4b 任务账清理：只有**根调用**（depth==0 且未随链携带 budget_root）收尾时才清
        // 整本任务账——此刻其下所有子代理都已完成并把用量写进账本，清账不丢数据。
        // 子代理绝不能清：父链后续派发的兄弟子代理仍需读同一本账。
        if req.depth == 0 && req.budget_root.is_none() {
            self.spent.lock().unwrap().remove(&req.session_id);
        }
        // 会话闸卫生（LOOP-P2/A1）：strong_count==2（表 + 本链 Arc）= 没有并发等待者，
        // 安全逐出；有等待者时留着，由最后一链的出口清理（等待中的请求自带 Arc 克隆）。
        if Arc::strong_count(&gate) == 2 {
            self.session_chats.lock().unwrap().remove(&req.session_id);
        }
        drop(_permit);
        // Q 轮：闸释放之后再 spawn 队列消费者——pump 的第一条 chat 才不会撞 K409。
        queue::mark_active(&req.session_id, false);
        queue::leftover_steers_to_followup(&req.session_id); // 未赶上的 steer 不丢
        if let Some(host) = self.host.get() {
            queue::try_spawn(host, &req.session_id);
        }
        out
    }

    pub(super) async fn chat_run(&self, env: &Envelope, req: &ChatReq) -> Value {
        // E3：运行参数快照（每次 chat 解析一次；Web 热通道语义不变——改 env 下轮生效）。
        let mut cfg = AgentLoopConfig::from_env(self.max_rounds);
        if let Some(allow) = &req.tools_allow {
            cfg.tools_allow = Some(allow.clone());
        }
        // 派来的活：本轮禁用 dispatch_agent（清单与执行闸同口径，见下方 preset_rt.from_dispatch）。
        // 不靠对面 config 自证——老配置没写 mode 时会被推断成 dispatch 收窄白名单。
        let from_dispatch = req.from_dispatch;
        // 子代理（depth>0）未显式指定预设时固定 standard：避免主会话选了 chat（无工具）/minimal 经
        // 全局 AGENT_PRESET 传染给 task 派出的工作子代理导致无法读写代码。
        let preset_plan = if req.depth > 0 && req.agent_preset.is_none() && req.tool_presentation.is_none() {
            super::presets::PresetPlan::resolve(Some("standard"), Some("native"))
        } else {
            super::presets::PresetPlan::resolve(req.agent_preset.as_deref(), req.tool_presentation.as_deref())
        };
        // 回合开始时间：兜底产物扫描的新鲜度基准（见 turn_starts 字段注释）
        self.turn_starts
            .lock()
            .unwrap()
            .insert(req.session_id.clone(), std::time::SystemTime::now());
        // G 轮：回合对象。一次 chat 不再只是「一次阻塞调用」——它有一条可寻址的记录
        // （`.rsi/turns/<turn_id>.json`），带 trace 游标区间。补播只读这一轮，
        // 暂停则由本记录承接用户回答（三条边界见 turn.rs 模块注释）。
        //
        // `start_cursor` 取 `trace.meta` 的 `end_cursor`（= trace 里**完整**有效事件数）。
        //
        // 为什么不能用 `trace.read(after=0).next`（P1 修复，改前必读）：那是**分页**
        // 接口的「本页消费位置」，单页 ≤800 条 / 约 1MB。长会话首页就停在第 800 条，
        // 于是 `start_cursor` 恒等于 800 左右的常数——新建回合的起点被钉死在 trace
        // 前段，补播会把这之后的所有历史事件重新算进本轮（区间错位），越长的会话越错。
        // 真实末尾只能由 Memory 侧的 `trace.meta.end_cursor` 提供（traceOffsets().length）。
        //
        // 拿不到就按 0：补播会多给一些旧事件但不会漏——错在多给一侧用户能自己扫过去，
        // 错在少给一侧就是静默丢内容。
        let turn_store = turn::TurnStore::open();
        let start_cursor = match self
            .call(env, CAP_MEMORY, json!({"op": "trace.meta", "session_id": req.session_id}), MEM_DEADLINE)
            .await
        {
            Ok(v) => v.get("end_cursor").and_then(Value::as_u64).unwrap_or(0),
            Err(_) => 0,
        };
        // 复用还是新建：给了 turn_id 且归属同会话才复用（防跨会话串回合）；
        // 否则新建。归属校验不是洁癖——turn_id 来自前端，不校验就能读到别人的回合。
        let mut turn = match req
            .turn_id
            .as_deref()
            .filter(|id| turn::valid_turn_id(id))
            .and_then(|id| turn_store.as_ref()?.load(id))
        {
            Some(t) if t.get("session_id").and_then(Value::as_str) == Some(req.session_id.as_str()) => t,
            _ => turn::new_turn(&turn::new_turn_id(&req.session_id), &req.session_id, start_cursor),
        };
        // 暂停中的回答：先把 turn 从 paused 接回 running（拿到 tool_call_id），再跑。
        // 接不回（状态不是 paused）= 确定性 K409——静默放行会让「回复了却没接上」
        // 表现为「模型又开始重新规划」，那种最难查。
        if let Some(rep) = req.tool_reply.as_ref() {
            if turn::apply_reply(&mut turn, &rep.answer).is_none() {
                return json!({"ok": false, "error": {"code": "K409",
                    "message": format!("该回合当前状态为 '{}'，不接受回复（只有 paused 可接）",
                        turn.get("status").and_then(Value::as_str).unwrap_or("?"))}});
            }
        }
        if let Some(s) = turn_store.as_ref() {
            s.save(&turn);
        }
        // ③ 回合级心跳：活动回合期间周期写 `.rsi/heartbeat/<session>.json`。
        // RAII：任何出口（收敛/暂停/取消/报错）都会 drop 并删文件，读侧据此判「不在跑」。
        let hb = heartbeat::Heartbeat::start(
            &req.session_id,
            turn.get("turn_id").and_then(Value::as_str).unwrap_or(""),
        );
        // 用户消息先入记忆（持久化），随后拉取全量历史。
        // R3：文本附件拼入 content，图片附件走结构化字段（llm-adapter 按 provider 映射）。
        if !req.resume {
            let user_msg = build_user_msg(&req.user_text, req.attachments.as_deref(), cfg.text_attach_limit);
            // LOOP-P2/A2：开局用户消息都落不了盘 = 会话记录已断档，本轮跑完下一轮也接不回
            // ——立即熔断（K503），不烧 LLM token。
            if !self.observe(env, &req.session_id, &[user_msg.clone()]).await {
                return json!({"ok": false, "error": {"code": "K503", "message": "memory.append 失败，已熔断本轮（持久层与工作集会静默分叉）；请检查 memory 插件后重试"}});
            }
            // trace 带全量原始附件（含文本 b64）：UI 重放展示缩略图/文件条，重新生成需原始 data_b64 重发
            let mut user_event = json!({"type": "user", "text": req.user_text});
            if let Some(att) = req.attachments.as_deref() {
                user_event["attachments"] = json!(att);
            }
            // D 轮：把本轮的 @引用 落成 user 事件的**字段**（不是新事件类型）。
            // 为什么：任务详情要能回答「这件事是在哪几轮对话里谈的」，「这一轮谈了什么任务」
            // 就是那条 user 事件。而 @引用已经由用户明文写出，是天然的关联键——不需要
            // 让模型再显式登记一次（它忘了就会断链）。空引用不写字段，保持旧 trace 形状。
            // 与 Q 轮 cursor 同一先例：加字段不改 FROZEN_EVENT_TYPES，前端 render() 无需改。
            let refs = super::board_ctx::extract_refs(&req.user_text);
            if !refs.is_empty() {
                user_event["refs"] = json!(refs);
            }
            self.trace(env, &req.session_id, user_event).await;
        }

        // 系统提示词 = 组装链（07 §2.1）+ 技能附录（软）
        // B2：技能自扩展长教程按需注入——仅当本轮用户文本明确要求造技能/打包工具。
        let want_skill_build = Self::user_wants_skill_build(&req.user_text);
        let want_task_plan = Self::user_wants_task_plan(&req.user_text);
        // C 轮：看板上下文装载。@T-/@I- 引用是**输入的一部分**（先解析再回答，不让模型
        // 花一次工具往返去 show 自己刚引用的条目）；无引用但本轮像「交代一件成规模的事」时，
        // 退化为在办任务摘要（跨任务归纳的最小落点：先知道自己手上有哪些活）。
        // 失败静默（文件缺失/坏 JSON → 空串），绝不让看板坏掉拖垮 chat。
        let board_ctx = super::board_ctx::refs_context(&req.user_text, want_task_plan);
        // D 轮：习惯画像。与看板引用同一取舍——画像属于**输入**，不该让模型每轮
        // 花一次工具往返去 `profile.py brief` 取自己的长期记忆；读一份本机 JSON 是纯 I/O。
        // 失败静默（无文件/坏 JSON/空画像 → 空串），画像坏了不能拖垮 chat。
        let profile_ctx = super::profile_ctx::profile_context();
        // `AGENT_SYSTEM_PROMPT`（`system_prompt_override`）文档承诺「整体覆盖」，但下面这条
        // format! 会把三样东西**并列拼进去**：看板引用上下文、习惯画像、记忆时间轴。于是
        // 「覆盖」并没有真正覆盖——运维钉死提示词后，仍会被追加「你以为的 + 你没要的」。
        //
        // 这不只是语义不符，还有个更硬的问题：这三段的内容取决于**本机状态**
        // （`.rsi/profile.json` 里有多少条观察、手上在办几个任务），而按预算精确断言的
        // 用例（token 闸那一组，预算 301）必须可预期。实测过：画像里多一条观察，
        // 系统提示词就多一百多 token，把压缩后的工作集顶过预算 → 又触发收紧 → 窗口减半
        // → 压缩标记被裁掉，用例报「压缩标记没进上下文」，而红的原因和画像毫无可见关联。
        // 覆盖态下只留 override 本身，既兑现文档，也让钉死提示词的用例真正确定。
        //
        // 技能附录**不在**这里的清空名单内：它有自己的开关 `AGENT_SKILLS_APPENDIX=off`。
        // 多专业 agent 的常态是「role 定人格（走 override）+ skills_allow 收窄技能（走附录）」
        // ——若把附录继续挂在 override 上，钉人格就等于把技能列表一起丢掉。
        // G 轮：记忆 L2 时间轴。「上周那件事我们怎么定的」原本只有两个坏答案——读 trace
        // 原文（单会话实测 17.6 MB / 29507 条事件，塞不进上下文）或读画像（只有结论，
        // 记不住经过）。这里注入的是**最薄的一层**：最近哪几天有活、各多大；要细节让
        // 模型按天精确打开 `.rsi/memory/L2/<YYYYMMDD>.md`。只读 index.json 一个文件。
        // 与画像同一纪律：属于**输入**，不该让模型每轮花一次工具往返去取；
        // override 态下同样清空（钉死提示词时不该被追加「本机状态」）。
        // 判定口径：`persona_pinned()`（override / 人格文件 / role 任一）。三者都在回答
        // 「这个 agent 是谁」，都不该被追加本机状态；旧的 `system_prompt_override.is_some()`
        // 只覆盖了其中一种，于是配了 role 的多专业 agent 会被追加看板/画像——正是这套
        // 机制要解决的问题（同一 role 在不同机器上表现不同）。
        let override_on = cfg.persona_pinned();
        let (skills_apx, board_ctx, profile_ctx, memory_ctx) = if override_on {
            (
                if cfg.skills_appendix_off {
                    String::new()
                } else {
                    self.skills_appendix(env, &cfg, want_skill_build, want_task_plan).await
                },
                String::new(),
                String::new(),
                String::new(),
            )
        } else {
            (
                self.skills_appendix(env, &cfg, want_skill_build, want_task_plan).await,
                board_ctx,
                profile_ctx,
                super::memory_ctx::memory_context(),
            )
        };
        // P0 prompt caching：system 只留**稳定前缀**（基础提示词 + 技能附录），本机动态
        // 状态（看板/画像/记忆时间轴）移到消息尾部单独注入（见下方 env_ctx）。
        // 旧实现把它们拼进 system：画像多一条观察、看板多一件任务，system 前缀就变了，
        // 上游前缀缓存整段失效——长会话里每一轮都按全价重算。
        let system = format!("{}{}", self.resolve_system_prompt(env, &cfg).await, skills_apx);
        // 动态环境上下文（非用户发言）：只在每次 LLM 请求尾部临时追加（env_tail），
        // 不写进 messages / memory——保证下一轮前缀从 system 起字节连续。
        let mut env_ctx = format!("{}{}{}", board_ctx, profile_ctx, memory_ctx);
        // 0.3.2：宿主注入的极简调度状态（在办任务 + 最近回执）。它本轮可能变化，
        // 故同样放尾部临时消息，不放 system（否则 system 前缀随每轮调度状态漂移）。
        if let Some(note) = req.context_note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            env_ctx.push_str(&format!("\n### 调度状态（宿主注入，仅本轮）\n{note}\n"));
        }
        let env_tail: Option<MemoryMsg> = if env_ctx.trim().is_empty() {
            None
        } else {
            Some(MemoryMsg {
                role: "user".into(),
                content: Some(format!("[环境上下文（自动注入，非用户发言）]\n{env_ctx}")),
                tool_calls: None,
                tool_call_id: None,
                attachments: None,
            })
        };
        let mut messages: Vec<MemoryMsg> = vec![MemoryMsg {
            role: "system".into(),
            content: Some(system),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }];
        // P4：交接单段**追加在末尾**（recency），且**不在** `persona_pinned()` 的清空名单内。
        //
        // 为什么不清空：board/profile/memory 是**本机状态**（这台机器上有什么活、记了什么），
        // 钉死人格时不该被追加；`handoff` 是**任务上下文**（这次派活父代理交代了什么），
        // 与人格无关——多专业 agent 恰恰是「role 定人格 + 父代理给交接单」的组合，
        // 把它一起清掉等于让最需要交接单的那类 agent 收不到交接单。
        //
        // 为什么在 `format!` 之后单独追加而不是塞进 format 的第六个 `{}`：
        // 与下面 `append_to_system`（deferred 摘要 / 批处理纪律）同一处置——追加而不重排
        // 构造顺序，改动面最小；且它是本段最后写进 system 的内容，位置最靠近对话。
        if let Some(sec) = req.handoff.as_deref().and_then(handoff_section) {
            append_to_system(&mut messages, &sec);
        }
        // 会话级人格/背景注入（Bot SOUL.md/MEMORY.md、旁路子话题背景）：同样放 system 尾部，
        // 不写 user 历史；内容为空时跳过，缺省行为与既有调用方逐字节一致。
        if let Some(extra) = req.system_extra.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            append_to_system(&mut messages, &format!("\n\n{extra}"));
        }
        // 派来的活：明说「自己做完、不要再派」，与上面摘掉 dispatch_agent 配套——
        // 模型看不见工具但仍可能按旧习惯尝试/解释，写明原因才不会去兜圈子找别的 agent。
        if from_dispatch {
            append_to_system(&mut messages, FROM_DISPATCH_SYSTEM_NOTE);
        }
        if let Some(psec) = preset_plan.prompt_section() {
            append_to_system(&mut messages, &psec);
        }
        // project-dev 内置化：常驻「项目开发口径」——与上面 `prompt_section()` 分开是刻意的
        // （standard+native 的 `prompt_section()` 必须为 None，那条是默认提示词逐字节不变的
        // 契约，见 presets.rs `default_standard_is_unchanged`）。覆盖 standard / ptc / both /
        // minimal；chat 与 plan 不注（chat 无工具、plan 的 PLAN_PROMPT 已内置同一口径）。
        if let Some(dev) = preset_plan.project_dev_hint() {
            append_to_system(&mut messages, &format!("\n\n{dev}"));
        }
        // 同波次多工具调用纪律（P1-D/P2）：实测 3518 次工具调用 / 2397 轮 = **1.47 调用/轮**，
        // 而内核波次并发上限为 8（chat.rs 的 wave，`join_all` 真并发）——**内核不缺能力，
        // 缺的是提示**：此前整条提示词从未告诉模型「一次回复可以发多个 tool_call」，
        // 模型于是习惯性一次只发一个，每轮多烧一次 LLM 请求（每请求固定成本
        // ≈ 170K tokens 的 cache_read，占当日 credits 的 77.1%）。
        //
        // 为什么放在系统提示词**末尾**：recency 位置注意力更近（同 deferred 工具摘要
        // 的处置——追加而不重排构造顺序）。
        //
        // 两条纪律缺一不可：
        // ① 「独立的调用合并进同一波次」——给模型可执行的判据；
        // ② 「同波次结果按提交顺序回喂」——消解「并行会乱序」的误判（pi 的做法：
        //    并行执行 + 按源顺序持久化；本仓库已有 tool_call_id 对齐，机制齐备）。
        // P2：system 统一规范化后追加（不假定 messages[0] 是 system；取唯一 system）。
        append_to_system(
            &mut messages,
            "\n### Tool-call batching (this is how you stay cheap)\n\
Your next reply may contain **multiple tool calls at once** — they run concurrently in one wave.\n\
Merge independent calls into one reply: different files, different directories, different reads that\n\
do not depend on each other, different searches. Only serialize when one call's result is another\n\
call's input (same file written twice, a path discovered by a previous call).\n\
Results of one wave come back **in the order you submitted them**, so parallel calls never garble\n\
each other — there is no reason to send one call per reply.\n\
Sending one call per reply costs one extra model request every time (each request re-sends the\n\
whole context), so a batch of 4 independent calls is ~4x cheaper than 4 sequential replies.\n\
Do NOT repeat an identical tool call you already made in this turn: if a call failed, change its\n\
arguments or state the blocker; if you already have enough evidence, stop exploring and answer.\n\
Before you finish, verify with at most one quick call (read back the edited file / run the focused\n\
test), then give the final answer — do not re-read everything you already read.\n",
        );
        // 0.3.2：宿主注入的极简调度状态已并入上方 env_tail（仅本轮、不落库、不进 trace）。
        // 0.3.2 上下文控制：仅本轮 = 不读会话历史、不压缩、不裁剪，工作集只有 system +
        // 当前用户消息（已在上方 observe 落库；本轮只是不把它读回来）。持久层的全量历史
        // 不受影响，下一轮切回完整上下文照常可用。
        //
        // resume / tool_reply 例外：它们都是「接着被打断/暂停的同一回合继续跑」，必须带上
        // 原回合的工作集（工具调用、已做进度），否则续跑会失忆重来——此时忽略仅本轮。
        let context_off = context_mode_is_off(req.context_mode.as_deref())
            && !req.resume
            && req.tool_reply.is_none();
        if context_off {
            // 普通消息在仅本轮下手动补回当前用户消息，否则工作集里只剩 system，模型看不到
            // 用户在问什么。
            messages.push(build_user_msg(
                &req.user_text,
                req.attachments.as_deref(),
                cfg.text_attach_limit,
            ));
        } else {
        match self.perceive(env, &req.session_id).await {
            Ok(h) => {
                // 双闸顺序（PLAN R3）：先对全量历史做压缩判断（超 TRIGGER 则摘要落盘），
                // 再对（可能已压缩的）工作集应用 HISTORY_LIMIT 窗口。
                let compacted = self.maybe_compact(env, &req.session_id, h, &cfg, 0).await;
                // P2：先把历史里的 **所有** system 剔除，再并入工作集——工作集里唯一的 system
                // 是上面刚构建的动态 system（在 [0]，带技能附录/看板/画像）。持久化历史里的
                // system 可能位于任意位置（历史是直接追加在动态 system 之后的），若原样并入
                // 就会出现「两个 system / system 不在首位」的非法工作集，且旧的持久化 system
                // 会顶掉权威的动态 system。动态 system 权威，历史 system 一律视为陈旧丢弃。
                let hist = apply_history_limit(cfg.history_limit, compacted);
                messages.extend(hist.into_iter().filter(|m| m.role != "system"));
                // 工作集尾部按 token 裁剪（P0-C）：压缩保留窗口由 COMPACT_KEEP（缺省 10）
                // 与预算 25% 封顶共同决定（见 compaction.rs::choose_keep）；旧实现留 30 条
                // 每轮原样发给模型 ≈ 120K tokens——每个请求的 cache_read 平台值
                // 因此高达 170–200K，而当日 77.1% 的 credits 来自 cache_read。
                // 这里只裁**发给模型的工作集**，不动持久层（memory 仍留全量，可回看/回滚）。
                if cfg.workset_budget() > 0 {
                    let tail = std::mem::take(&mut messages);
                    messages = trim_workset_by_tokens(tail, cfg.workset_budget());
                }
            }
            Err(e) => {
                self.trace(env, &req.session_id, json!({"type": "error", "where": "memory.get", "message": e.to_string()})).await;
                return json!({"ok": false, "error": {"code": e.code(), "message": format!("memory.get failed: {e}")}});
            }
        }
        }
        // G 轮：暂停回答注入。用户答的那句话作为一条 user 消息进工作集——模型看到的是
        // 「我问了、用户答了」，而不是一个孤立的 tool 结果（后者会让它重新规划、
        // 把已有进度丢掉）。这就是「暂停而不是结束」与「结束再开新回合」的区别所在。
        //
        // 用 `req.tool_reply` 的存在与否判定，而不是看 turn 状态：turn 已在
        // chat_body 里被接回 running（apply_reply 把它改了），这里判状态就永远为假。
        if let Some(rep) = req.tool_reply.as_ref() {
            let pending_q = turn::TurnStore::open()
                .and_then(|s| req.turn_id.as_deref().and_then(|id| s.load(id)))
                .and_then(|t| {
                    t.get("pending")
                        .and_then(|p| p.get("question"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_default();
            let msg = MemoryMsg {
                role: "user".into(),
                content: Some(format!(
                    "[用户回答（回合 {} 暂停中提问）]\n问题: {}\n回答: {}",
                    req.turn_id.as_deref().unwrap_or(""),
                    pending_q,
                    rep.answer
                )),
                tool_calls: None,
                tool_call_id: None,
                attachments: None,
            };
            // 两处都要写，缺一不可：
            // ① memory（持久层）——否则下一轮历史缺这段；
            // ② `messages`（本轮工作集）——第 ① 步只影响**下一次** perceive，
            //    本轮模型根本看不到它。原实现只做了 ①，端到端用例实测
            //    「回答消失」，模型于是重新规划。
            if !self.observe(env, &req.session_id, &[msg.clone()]).await {
                tracing::warn!(target: ID, session = %req.session_id, "暂停回答落库失败，本轮继续但历史会缺这段");
            }
            messages.push(msg);
        }
        // P0 prompt caching：动态环境上下文不进入 messages（也不落库），由 plan_with_retry
        // 在每次请求尾部临时追加（env_tail）——见上方 env_tail 定义。

        // 工具清单（每请求一次；失败视为无工具可用，模型直接作答）+ 保留名 task 声明
        let mut tools: Vec<ToolSpec> = match self.call(env, CAP_TOOLS, json!({"op": "list"}), tools_deadline()).await {
            Ok(v) => serde_json::from_value(v.get("tools").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
            Err(e) => {
                tracing::warn!(target: ID, "tools.list failed, proceeding without tools: {e}");
                vec![]
            }
        };
        tools.push(task_spec());
        // P2：跨 agent 派活保留工具。与 task 并列下发（`visible` 稍后由 `tools` 过滤
        // deferred 派生，故此处一次 push 即两处可见），闸①/闸⑤ 对它同样生效。
        tools.push(call_agent_spec());
        // 调度：异步派活保留工具（立即返回，回执由 host 回写本会话 trace）。
        tools.push(dispatch_agent_spec());

        // R9 清单组装：tools = 内置启用集 ∪ 当前会话已加载技能的已启用技能工具。
        // 会话技能集从 trace 重放推导（skill_loaded 事件）；失败降级为空不阻断主流程。
        let mut loaded_skills = self.trace_loaded_skills(env, &req.session_id).await;
        // 闸 ④（会话重放）：trace 里记着的已加载技能，若现在不在白名单内，**不许复活**。
        //
        // 这是四道闸门里最容易被漏掉、也最致命的一道：`skill_loaded` 事件是持久化的，
        // 白名单是配置。配置改窄之后，旧会话的 trace 仍会把它一个个重新 `skills.load` +
        // `install_skill_tools`——工具就进池了，界面看不见，模型却能调。前三个闸做得再对，
        // 漏了这一道，功能就是假的。判据与其它三闸共用 `skill_allowed`，不做「差不多」的判断。
        if !loaded_skills.is_empty() {
            let cfg = AgentLoopConfig::from_env(self.max_rounds);
            if cfg.skills_allow.is_some() {
                let before = loaded_skills.len();
                loaded_skills.retain(|n| super::skills::skill_allowed(&cfg, n));
                if before != loaded_skills.len() {
                    tracing::info!(
                        target: ID,
                        "会话重放按白名单收窄：{before} → {}（被过滤的技能不会复活）",
                        loaded_skills.len()
                    );
                }
            }
        }
        if !loaded_skills.is_empty() {
            // R18（重启恢复）：技能工具池是 tools 侧进程内存态（装载≠启用，重启即空）——
            // 重放恢复的作用域若不重装，skill_tools 空手而归、模型看不到已加载技能的工具。
            // 此处按注册声明静默重装（assets.load → tools.install，幂等：同技能覆写入池、
            // preset 装载即启用、用户技能经 TOOLS_ENABLED 延迟启用还原）；不重发
            // skill_loaded/skill_installed 事件（作用域已由重放恢复，避免 trace/前端刷屏）。
            // 技能已不可用（被删/改名）→ 装载自然失败，清单装配为空，不报错打断主流程。
            for name in &loaded_skills {
                match self
                    .call(env, CAP_ASSETS, json!({"op": "skills.load", "name": name}), ASSETS_DEADLINE)
                    .await
                {
                    Ok(v) if v.get("ok") == Some(&json!(true)) => {
                        let _ = self.install_skill_tools(env, name, &v).await;
                    }
                    _ => {}
                }
            }
            tools.extend(self.session_skill_tools(env, &loaded_skills).await);
        }

        // G 轮：按需装载（deferred）分流。工具 schema 随**每一轮**请求重发，MCP 接一台
        // server 就是十几件工具的完整 JSON Schema，而单轮真正用得上的通常只有 1-2 件。
        // 此处把 deferred 工具挡在下发清单之外（`visible`），只留一行名字摘要进系统提示词；
        // 模型调 load_tools 报名后，该工具的完整 schema 自下一轮起进入 `visible`。
        //
        // 为什么在技能工具装配**之后**做：`visible` 要一次建全，否则已加载技能的工具
        // 会漏出清单（「装了却看不见」是本仓库踩过的老坑）。
        // 为什么只挡 MCP：技能工具通常 1-3 件且刚 load_skill 就期待可见；MCP 才是
        // 「多而少用」的形态。默认策略在 tools guest 侧声明（见 tools_plugin.py）。
        if preset_plan.preset == super::presets::AgentPreset::Minimal {
            tools.retain(|t| t.name == "bash");
        }
        let mut deferred_names: Vec<String> = tools
            .iter()
            .filter(|t| t.deferred == Some(true))
            .map(|t| t.name.clone())
            .collect();
        // P0 prompt caching：工具清单（含 deferred 行）必须按名字稳定排序——
        // 顺序变化会改变 tools schema 与 system 尾部摘要的字节，直接击穿前缀缓存。
        deferred_names.sort();
        let mut visible: Vec<ToolSpec> = tools
            .iter()
            .filter(|t| t.deferred != Some(true))
            .cloned()
            .collect();
        if !deferred_names.is_empty() {
            let spec = tools_defer::load_tools_spec();
            tools.push(spec.clone());
            visible.push(spec);
            // 系统提示词在上面已经 format! 完，故此处追加而不重排构造顺序——改动面最小，
            // 且摘要天然落在提示词末尾（紧邻工具区，模型的注意力位置更合理）。
            let line = tools_defer::deferred_line(&deferred_names);
            append_to_system(&mut messages, &line);
        }
        // G 轮：ask_user 保留工具随清单下发（模型才看得见可调）。
        //
        // 门控 = 回合持久化可用：拿不到 turns 目录时暂停无处落盘，给了这个工具就是
        // 给一个承诺不了的承诺（模型暂停后用户回复会被丢弃，且没有任何报错）。
        if turn::TurnStore::open().is_some() {
            let spec = turn::ask_user_spec();
            tools.push(spec.clone());
            visible.push(spec);
        }
        // 闸①（工具白名单 `AGENT_TOOLS_ALLOW`）：白名单外的工具不下发——模型看不见。
        //
        // 位置必须在 `visible` 建全之后、`round_tools` 取引用之前（`Some(&visible[..])`
        // 是借用，之后的改动不会回溯生效）。三处来源都要过这一道：tools 插件内置工具、
        // 会话重放恢复的技能工具、以及 deferred 报名摘要里列出的名字。
        //
        // 这里**只**决定可见性，不是安全边界——真正的准入在 `tools_exec::act_exec`（闸⑤）。
        // 两道都要，理由与技能白名单的四闸同：只挡清单的话，历史里出现过的工具名照样能调。
        if cfg.tools_allow.is_some() {
            let before = (tools.len(), visible.len());
            tools.retain(|t| super::skills::tool_allowed(&cfg, &t.name));
            visible.retain(|t| super::skills::tool_allowed(&cfg, &t.name));
            if before != (tools.len(), visible.len()) {
                tracing::info!(
                    target: ID,
                    "工具清单按 AGENT_TOOLS_ALLOW 收窄：tools {}→{}，visible {}→{}",
                    before.0, tools.len(), before.1, visible.len()
                );
            }
        }
        let inner_tools = preset_plan.shape_catalog(&mut tools, &mut visible);
        let preset_rt = super::presets::PresetRuntime::new(preset_plan, inner_tools, &tools, &visible, cfg.tools_allow.clone());
        // 派来的活：摘掉 dispatch_agent（可见性）；执行闸在 tools_exec 同口径（preset_rt.from_dispatch）。
        let mut preset_rt = preset_rt;
        preset_rt.from_dispatch = from_dispatch;
        if from_dispatch {
            strip_dispatch_agent_tool(&mut tools, &mut visible);
        }
        // P0：下发清单按名字排序，保证跨轮/跨会话字节一致（缓存前缀稳定）。
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        visible.sort_by(|a, b| a.name.cmp(&b.name));
        // G 轮：本轮是否命中 ask_user（问题文本 + 那条调用的 id）。None = 正常跑。
        let mut paused_by_ask: Option<(String, String)> = None;

        let mut steps: Vec<StepRecord> = Vec::new();
        let mut rounds: u32 = 0;
        // RSI 策略钩子状态（仅 `self.policy` 开启时生效；提醒各只发一次，防死循环）。
        let policy = self.policy;
        let mut acceptance_seen = false;
        let mut contract_reminded = false;
        let mut verify_reminded = false;
        // P1 行为护栏：宣布式收尾（只说「现在开始…」不调工具）只提醒一次，防死循环。
        let mut act_nudged = false;
        // W9.4：逐轮思考留痕——流式旁路每轮覆写只留末轮，刷新重放看不到中间轮思考。
        // 各轮 reasoning 收集于此，随最终 assistant 事件持久化（轮次 + 文本）。
        let mut round_reasonings: Vec<(u32, String)> = Vec::new();
        // 流式旁路：宿主以 AGENT_STREAM_DIR 下发目录；未配置即退化为一问一答（行为同改造前）。
        let stream_path = stream_file_for(cfg.stream_dir.as_deref(), &req.session_id);
        let mut usage = UsageAcc::default();
        let mut timings = Timings::default();
        // E4-minimal：指标随 assistant 事件外抛（复用既有 trace 通道，不建新系统）——
        // llm_calls = 实际 LLM 轮数；retries = 瞬态重试次数；tool_failures = 失败工具数。
        let mut llm_calls: u32 = 0;
        let mut retries: u32 = 0;
        let mut tool_failures: u32 = 0;
        // 墙钟到点后的「强制收敛」状态（T4 语义修正）：置位后不再发起新工具，
        // 由下一轮 LLM 以 wrap-up 指令交出「已完成 / 未完成 / 下一步」。None = 未触发。
        let mut wrap_up: Option<StopReason> = None;
        // N1 空答案自愈闸：nudge 续跑只做一次，防网络持续故障时空转烧钱。
        let mut empty_nudged = false;
        // 截断（length）续写闸：与 empty_nudged 分开计数——空答案（瞬断）和截断（预算被思考吃光）
        // 是两种病，允许各自自愈一次。合计最多 2 次额外 LLM 调用。
        let mut length_resumed = false;
        // 上下文自动交接计数：换上下文不是无限权利，超过 cfg.ctx_handoff_limit
        // 说明任务本身已超出单上下文能力，必须停下把原因说清楚（而不是静默空转）。
        let mut handoffs: usize = 0;
        // 上一轮非空正文尾部：交接摘要里要带上「说到哪儿了」，否则新上下文
        // 只能看到工具名、看不到结论，容易把已定的方案重新讨论一遍。
        let mut last_answer: String = String::new();
        // P4c 无进展熔断：记上一次工具调用的 (工具名, 参数 JSON) 与连续重复次数。
        // 只统计「同一工具 + 同参数」**连续**重复——工具或参数任一变化即清零，
        // 因此「换着参数重试」不会被误判。阈值 cfg.no_progress_repeat_limit（缺省 4）。
        let mut last_tool_sig: Option<(String, Value)> = None;
        let mut repeat_streak: usize = 0;
        // P2 同回合工具去重：只读工具重复调用直接复用首次成功结果（省重复 I/O）。
        let mut turn_tool_cache: std::collections::HashMap<(String, String), Value> =
            std::collections::HashMap::new();
        // P1 只读循环护栏：连续只读工具调用计数 + 下次提醒阈值 + 退避步长（写入成功即清零）。
        // 实测 b8：664 次 read_file / 72 分钟 0 写入；b9 交接单加了「前 5 次调用必须写入」
        // 后 3 秒即写。提醒按 30 / 90 / 210 / 450… 退避，避免每轮刷屏。
        let mut read_only_streak: usize = 0;
        let mut read_only_nudge_step: usize = cfg.read_only_nudge_after.max(1);
        let mut next_read_only_nudge: usize = read_only_nudge_step;
        // 总预算（T4）：顶层取配置缺省；子代理继承父链衰减后的剩余（req.*_left）。
        // P4b：budget_root = 整条委派链共享的累计花费账键。顶层缺省取自身 session_id，
        // 子代理沿用父链透传的同一根；所有链按 (root, 自身 session) 写进同一本账。
        let budget_root = req.budget_root.clone().unwrap_or_else(|| req.session_id.clone());
        let budget = ChatBudget {
            deadline: req
                .budget_ms_left
                .map(|ms| Instant::now() + Duration::from_millis(ms))
                .or_else(|| cfg.budget.map(|d| Instant::now() + d)),
            tokens_left: req.tokens_left.or(cfg.token_budget),
            // A2：credits 上限 → 当日剩余额度（额度 − 今日已花；查不到账则当日已花=0）。
            credits_left: cfg
                .credit_budget
                .map(|cap| (cap - super::budget::usage_today_credits()).max(0.0)),
        };
        let max_rounds = cfg.max_rounds;
        for _round in 0..max_rounds {
            rounds += 1;
            // 停车检查点①：每轮开头——取消（硬中止，用户意愿最高）优先，
            // 其次预算：token 硬停，墙钟软收敛（见 budget::StopReason）。
            if let Some(v) = self.check_cancel(env, &req.session_id).await {
                return v;
            }
            // Q 轮 Phase 3：steering（软插队）——在取消检查之后、LLM 规划之前，把
            // 队列里 target=steer 的文本作为一条 user 消息注入当前工作集，不新开 chat。
            // 不写 trace user 事件：回滚按 trace 的 user 计数定位，注入不能污染该口径；
            // 该消息只在本轮 messages 里对模型可见（Model-visible 原文已由队列持久化）。
            let steers = queue::take_steers(&req.session_id);
            if !steers.is_empty() {
                let injected = MemoryMsg {
                    role: "user".into(),
                    content: Some(format!("[用户追加指令（轮次边界注入）]\n{}", steers.join("\n\n"))),
                    tool_calls: None,
                    tool_call_id: None,
                    attachments: None,
                };
                // 只用 messages 承载（本轮模型可见）；不写 trace 事件，避免触碰
                // FROZEN_EVENT_TYPES 契约与任何历史重放口径。
                messages.push(injected);
            }
            if let Some(reason) = self.check_budget(&budget, &usage) {
                if reason.is_hard() {
                    return self
                        .budget_stop(env, &req.session_id, rounds, &steps, reason, usage, timings, llm_calls, retries, tool_failures)
                        .await;
                }
                self.wrap_up_once(env, &req.session_id, &mut messages, &mut wrap_up, reason).await;
            }
            let sid = self.next_sid(&req.session_id); // 单调唯一（跨回合不碰撞），形状不变
            let stream = stream_path.as_deref().map(|p| (p, sid.as_str()));
            // P7/R5：发送前逐级收紧（token 闸启用且工作集超发送预算时）——窗口减半 →
            // tool_result 限额减半 → 仍超限即 CONTEXT_OVERFLOW，请求不发出。
            // 裁剪只影响本轮工作集，memory 全量历史不受影响。
            // 换上下文预判：工作集估算已超工作集预算时，先交接再发送。
            // 为什么不只靠下面的 tighten：tighten 一旦收紧失败就整轮 return 错误，
            // 用户看到的是「上下文超限」而不是「我继续做」——实测这是最贵的一种失败
            // （已做的工具调用全部作废）。交接后工作集只剩 system + 一条短摘要，
            // 估算立刻回落，所以这里不会连击。
            let gate = cfg.workset_budget();
            if gate > 0
                && handoffs < cfg.ctx_handoff_limit
                && context::estimate_messages(&messages) > gate
            {
                handoffs += 1;
                length_resumed = false; // 新上下文重新拥有一次续写机会
                let text = build_handoff_text(
                    &req.user_text, &steps, &last_answer, "工作集估算超出发送预算", handoffs,
                );
                self.trace(env, &req.session_id, json!({
                    "type": "policy", "where": "ctx_handoff", "cause": "context",
                    "n": handoffs, "message": "工作集超预算，已切换到全新上下文继续"
                })).await;
                reset_context_for_handoff(&mut messages, text);
                continue;
            }
            messages = match context::tighten_for_context(messages, &cfg) {
                Ok(m) => m,
                Err(v) => {
                    let msg = v["error"]["message"].as_str().unwrap_or_default().to_string();
                    self.trace(env, &req.session_id, json!({"type": "error", "where": "context", "message": msg})).await;
                    return v;
                }
            };
            // 收敛轮必须剥掉工具：手里还有工具，模型一定继续探索——预算就形同虚设。
            // 剥掉后它只剩「说话」这一个动作，被迫交出已完成/未完成。
            // G 轮按需装载：下发 `visible`（deferred 工具不在其中）。若模型上一轮
            // 调过 load_tools，清单已在本轮开头按报名并回 `visible`（见下方 loaded 并集）。
            let round_tools: Option<&[ToolSpec]> = if wrap_up.is_some() || preset_rt.plan.no_tools() { None } else { Some(&visible[..]) };
            if let Some(h) = &hb {
                h.beat_llm();
            }
            let resp = match self
                .plan_with_retry(
                    env, &req.session_id, &mut messages, round_tools, stream, &cfg, &mut retries,
                    None, env_tail.as_ref(),
                )
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    self.trace(env, &req.session_id, json!({"type": "error", "where": "llm.chat", "message": e.to_string()})).await;
                    return json!({"ok": false, "error": {"code": e.code(), "message": format!("llm chat failed: {e}")}});
                }
            };
            llm_calls += 1;
            usage.add(resp.usage.as_ref());
            // P5 观测：累计 provider 上报的 HTTP 尝试次数（None = 未上报，不参与累计）。
            usage.add_http_attempts(resp.http_attempts);
            // P4b：本链累计用量回写任务账（绝对值覆盖，非增量）。
            self.record_spent(&budget_root, &req.session_id, usage.total());
            timings.llm_ms += resp.elapsed_ms.unwrap_or(0);
            if !resp.ok {
                let err_val = resp.error.clone().unwrap_or_else(|| json!({"code":"LLM_ERROR","message":"llm-adapter 返回失败"}));
                let emsg = err_val
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "llm-adapter 返回失败".into());
                self.trace(env, &req.session_id, json!({"type": "error", "where": "llm.chat", "message": emsg})).await;
                return json!({"ok": false, "error": err_val});
            }
            if let Some(h) = &hb {
                h.beat_plan_done();
            }
            let answer_text = resp.content.clone().unwrap_or_default();
            if !answer_text.trim().is_empty() {
                last_answer = crate::tools_exec::truncate_chars(&answer_text, 600);
            }
            if has_acceptance_marker(&answer_text) {
                acceptance_seen = true;
            }
            // contract_first（默认关闭）：首个工具调用前要求验收清单；命中即放行，只拦一次。
            if policy.contract_first && !contract_reminded && !acceptance_seen && !resp.tool_calls.is_empty() {
                contract_reminded = true;
                self.trace(
                    env,
                    &req.session_id,
                    json!({"type": "policy", "where": "contract_first", "message": "缺少验收清单，已拦截首轮工具调用"}),
                )
                .await;
                let reminder = MemoryMsg {
                    role: "user".into(),
                    content: Some(CONTRACT_REMINDER.into()),
                    tool_calls: None,
                    tool_call_id: None,
                    attachments: None,
                };
                self.observe(env, &req.session_id, &[reminder.clone()]).await;
                messages.push(reminder);
                continue;
            }
            // 墙钟已到点而模型仍想调工具：不再执行——这是收敛轮的「不配合」，
            // 不能落回尾部再调一次 LLM（那是多花一次钱）。就地交进度报告收尾：
            // 已回喂的工具结果与思考都留在 messages 里，成果不丢。
            if let Some(reason) = wrap_up {
                if !resp.tool_calls.is_empty() {
                    let mut resp = resp;
                    resp.content = Some(Self::wrap_up_report(rounds, &steps, reason, &cfg));
                    resp.tool_calls.clear();
                    return self
                        .finish(
                            env, &req.session_id, resp, rounds, steps, sid, usage, timings,
                            std::mem::take(&mut round_reasonings), &cfg, llm_calls, retries, tool_failures,
                            wrap_up,
                            None,
                        )
                        .await;
                }
            }
            if resp.tool_calls.is_empty() {
                // verify_before_final（默认关闭）：非平凡任务（有工具步骤或验收痕迹）最终答复前
                // 需逐条核对验收清单；只提醒一次，答复后无论是否核对均收敛（防死循环）。
                let trivial = steps.is_empty() && !acceptance_seen;
                if policy.verify_before_final && !verify_reminded && !trivial && !has_acceptance_marker(&answer_text) {
                    verify_reminded = true;
                    self.trace(
                        env,
                        &req.session_id,
                        json!({"type": "policy", "where": "verify_before_final", "message": "最终答复缺少验收核对，已提醒一次"}),
                    )
                    .await;
                    let reminder = MemoryMsg {
                        role: "user".into(),
                        content: Some(VERIFY_REMINDER.into()),
                        tool_calls: None,
                        tool_call_id: None,
                        attachments: None,
                    };
                    self.observe(env, &req.session_id, &[reminder.clone()]).await;
                    messages.push(reminder);
                    continue;
                }
                // N1 空答案自愈（用户切网实测：网络瞬断/上游异常会产出 200 空内容
                // 响应，原逻辑按 K502 整轮失败——已回喂的工具结果全部作废）。
                // 截断（length）意味着上下文末尾被思考/前文占满、无正文可用，重试
                // 同输入大概率复现，定向收敛；其余空内容（瞬断类）追加一条 nudge
                // 消息就地续跑一轮，模型看到「上一轮为空」的显式反馈后重新作答。
                // wrap-up 收敛轮不介入（finish 会以进度报告兜底答案）；自愈只此
                // 一次：续轮再空按 K502 收敛，防网络持续故障时空转烧钱。
                if wrap_up.is_none() && resp.content.as_deref().map_or(true, |s| s.trim().is_empty()) {
                    // 截断（length）：输出预算在思考阶段就烧完了，正文一个字符都没有。
                    // 旧实现直接判死，但这是**唯一**一种重试真能救回来的失败：只要同时
                    // ① 缩短 prompt ② 明令跳过思考，输出余量就回来了。所以先续写一次，
                    // 二次才收敛（闸见 length_resumed，防同输入空转烧钱）。
                    if resp.finish_reason == "length" {
                        if !length_resumed {
                            length_resumed = true;
                            // 腾出余量：目标取「工作集预算的一半」——留出的那一半正是给
                            // 正文的输出余量。工作集本就短时 freed=0，仍续写（关思考即可）。
                            let target = cfg.workset_budget() / 2;
                            let freed = make_room_for_resume(&mut messages, &cfg, target);
                            let est_after = super::context::estimate_messages(&messages);
                            self.trace(env, &req.session_id, json!({
                                "type": "policy",
                                "where": "length_resume",
                                "message": format!("输出被推理 token 吃光，已腾出 {freed} tokens（剩余估算 {est_after}）并请求跳过思考直接作答"),
                            })).await;
                            let nudge = MemoryMsg {
                                role: "user".into(),
                                content: Some(LENGTH_RESUME_NUDGE.into()),
                                tool_calls: None,
                                tool_call_id: None,
                                attachments: None,
                            };
                            self.observe(env, &req.session_id, &[nudge.clone()]).await;
                            messages.push(nudge);
                            continue;
                        }
                        // 二次仍耗尽：不再判死，改为**换上下文继续**。
                        // 旧实现在这里 return K502，用户看到一条空回复，而本轮已做的
                        // 工作（读过的文件、改过的代码）全部作废——这是最贵的一种失败。
                        if handoffs < cfg.ctx_handoff_limit {
                            handoffs += 1;
                            length_resumed = false; // 新上下文重新拥有一次续写机会
                            let text = build_handoff_text(
                                &req.user_text, &steps, &last_answer,
                                "输出预算在思考阶段耗尽", handoffs,
                            );
                            self.trace(env, &req.session_id, json!({
                                "type": "policy", "where": "ctx_handoff", "cause": "length",
                                "n": handoffs, "message": "输出预算耗尽，已切换到全新上下文继续"
                            })).await;
                            reset_context_for_handoff(&mut messages, text);
                            continue;
                        }
                        let msg = LENGTH_EXHAUSTED_MSG;
                        self.trace(env, &req.session_id, json!({"type": "error", "where": "finish", "message": msg})).await;
                        self.summary_after_stop(env, &req.session_id, rounds, &steps, None, None, &usage, timings, llm_calls, retries, tool_failures).await;
                        return json!({"ok": false, "error": {"code": "K502", "reason": "length", "message": msg}});
                    }
                    if empty_nudged {
                        self.trace(env, &req.session_id, json!({"type": "error", "where": "finish", "message": "llm 返回了空答案"})).await;
                        self.summary_after_stop(env, &req.session_id, rounds, &steps, None, None, &usage, timings, llm_calls, retries, tool_failures).await;
                        return json!({"ok": false, "error": {"code": "K502", "message": "llm 返回了空答案"}});
                    }
                    empty_nudged = true;
                    self.trace(env, &req.session_id, json!({"type": "policy", "where": "empty_answer_nudge", "message": "空答案（可能网络瞬断），已请求模型重新作答"})).await;
                    let nudge = MemoryMsg {
                        role: "user".into(),
                        content: Some("[系统] 上一轮回复为空（可能网络瞬断），请直接给出最终答复。".into()),
                        tool_calls: None,
                        tool_call_id: None,
                        attachments: None,
                    };
                    self.observe(env, &req.session_id, &[nudge.clone()]).await;
                    messages.push(nudge);
                    continue;
                }
                // P1 行为护栏：宣布式收尾（「现在开始撰写…」却不调工具）→ 注入一次提醒续跑，
                // 不当成最终答复。实测 lane-5010-0 因此在 90 次调用后零产出收尾。
                if wrap_up.is_none()
                    && !act_nudged
                    && resp
                        .content
                        .as_deref()
                        .map(looks_like_action_announcement)
                        .unwrap_or(false)
                {
                    act_nudged = true;
                    self.trace(
                        env,
                        &req.session_id,
                        json!({
                            "type": "policy",
                            "where": "act_nudge",
                            "round": rounds,
                            "message": "最终答复只是行动宣告、未调用工具，已要求立刻执行",
                        }),
                    )
                    .await;
                    let reminder = MemoryMsg {
                        role: "user".into(),
                        content: Some(
                            "[系统] 你上一轮只宣布了接下来要做什么，但没有调用任何工具，任务并没有推进。\
请立刻实际执行：直接调用工具完成你刚才宣布的动作（如 write_file / edit_file / bash），\
不要再重复宣布或只输出计划；如果确实已经完成，请直接给出最终结论。"
                                .into(),
                        ),
                        tool_calls: None,
                        tool_call_id: None,
                        attachments: None,
                    };
                    self.observe(env, &req.session_id, &[reminder.clone()]).await;
                    messages.push(reminder);
                    continue;
                }
                return self
                    .finish(
                        env, &req.session_id, resp, rounds, steps, sid, usage, timings,
                        std::mem::take(&mut round_reasonings), &cfg, llm_calls, retries, tool_failures,
                        wrap_up,
                        None,
                    )
                    .await;
            }
            // 中间轮（带工具调用的轮次）思考留痕：最终轮由 finish 自行追加
            if let Some(t) = resp.reasoning.clone().filter(|s| !s.trim().is_empty()) {
                round_reasonings.push((rounds, t));
            }

            // 子代理预算快照（T4 + P4b 任务级公平切分）。
            //
            // 修复的缺陷：旧实现只把「父链当前剩余」塞给每个子代理，同一父轮派发 N 个子
            // 代理时它们各自看到同一份剩余（且并发执行、互相看不到对方花费）→ 实际可超支
            // N 倍。现在先读任务账得到「全体已花」，把「总额 − 已花」按**本批派发个数**
            // 均分（依次递减，末位吃掉零头），于是本批各子代理的额度之和恰等于剩余额度。
            // 墙钟仍按实际剩余毫秒透传（子代理 env.deadline 取用）。
            //
            // P4：`parent_left` 记下**切分前**的剩余，随快照传给 `run_subagent` 做第二道
            // 钳制（`clamp_tokens`）。切分点与派发点之间隔着整个波次调度，钳制不靠
            // 「切分逻辑不会改」这个假设。
            let budget_snaps: std::collections::HashMap<String, BudgetSnap> = {
                let task_ids: Vec<&str> = resp
                    .tool_calls
                    .iter()
                    .filter(|t| {
                        t.name == RESERVED_TASK
                            && t.arguments
                                .get("task")
                                .and_then(Value::as_str)
                                .map(|s| !s.trim().is_empty())
                                .unwrap_or(false)
                    })
                    .map(|t| t.id.as_str())
                    .collect();
                let n = task_ids.len();
                let mut out = std::collections::HashMap::new();
                if n > 0 {
                    let ms_left = budget
                        .deadline
                        .map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64);
                    let parent_left = budget.tokens_left.map(|t| t.saturating_sub(self.task_spent(&budget_root)));
                    let mut left = parent_left;
                    for (i, id) in task_ids.iter().enumerate() {
                        let toks = match left {
                            Some(l) => {
                                let share = l / (n - i) as u64;
                                left = Some(l - share);
                                Some(share)
                            }
                            None => None,
                        };
                        out.insert(
                            (*id).to_string(),
                            BudgetSnap { ms_left, tokens_left: toks, root: budget_root.clone(), parent_left },
                        );
                    }
                }
                out
            };

            // 行动 + 观察（P4/T2 并行）：
            // ① 全部 tool_call 事件按声明顺序先发（trace 顺序稳定，前端同轮卡片齐出）；
            // ② 按波次并发执行（波宽 = 自身 manifest.max_inflight，与内核在途许可对齐）；
            // ③ 结果按声明顺序回喂——tool_call_id 对应与 steps 顺序不变。
            // memory 即上下文来源，截断（PLAN R2）必须在入 memory 之前。
            for tc in &resp.tool_calls {
                if let Some(h) = &hb {
                    h.beat_tool(&tc.name);
                }
                self.act_begin(env, &req.session_id, rounds, tc).await;
            }
            let assistant_msg = MemoryMsg {
                role: "assistant".into(),
                content: resp.content.clone(),
                tool_calls: Some(resp.tool_calls.clone()),
                tool_call_id: None,
                attachments: None,
            };
            let mut round_msgs = vec![assistant_msg];
            // 波宽优先读运行时 env（前端保存后热生效）；未设/非法回退 manifest 缺省 8。
            let wave = std::env::var("AGENT_MAX_INFLIGHT")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|n| (2..=128).contains(n))
                .unwrap_or_else(|| self.manifest.max_inflight.unwrap_or(8))
                .max(1);
            let mut plan_exit_md_all: Option<String> = None;
            for group in resp.tool_calls.chunks(wave) {
                // 停车检查点②'：波次间取消。工具执行可能很长（bash 等到命令超时 / 技能
                // 工具 60s / web_search 引擎链），若只在轮末检查，「点了停止后台还在跑」
                // 的卡顿即来源于此。此刻 round_msgs 尚未入 memory（append 在波次循环
                // 之后），直接丢弃无孤儿消息。预算检查仍留在轮次边界，不在此重复。
                if let Some(v) = self.check_cancel(env, &req.session_id).await {
                    return v;
                }
                // A3：先为整波构造 future（同一类型），再按「只读并发 / 写串行」消费。
                // 为什么不是整波 join_all：写类工具可能改同一文件，并发会互相覆盖；
                // 只读工具（read_file/grep/symbols_search/list_dir/web_*）无写状态，成批并发。
                let mut futs: Vec<Option<_>> = group
                    .iter()
                    .map(|tc| {
                        // P2 同回合去重：只读工具 + 相同参数命中缓存则直接复用（ms=0）。
                        let cache_key = (tc.name.clone(), tc.arguments.to_string());
                        let cached = if is_turn_dedupable_tool(&tc.name) {
                            turn_tool_cache.get(&cache_key).cloned()
                        } else {
                            None
                        };
                        // P4b：按 tool_call id 取本批切分后的额度快照（非本批 task 调用为空）。
                        let snap = budget_snaps.get(&tc.id).cloned();
                        let deferred_ref = &deferred_names;
                        let preset_rt_ref = &preset_rt;
                        Some(async move {
                            if let Some(v) = cached {
                                return (v, 0u64);
                            }
                            self.act_exec(env, &req.session_id, req.depth, tc, snap, deferred_ref, rounds, preset_rt_ref).await
                        })
                    })
                    .collect();
                let wave_t0 = Instant::now();
                let mut done: Vec<(Value, u64)> = Vec::with_capacity(group.len());
                let mut wi = 0usize;
                while wi < group.len() {
                    if is_read_only_tool(&group[wi].name) {
                        let mut wj = wi;
                        while wj < group.len() && is_read_only_tool(&group[wj].name) {
                            wj += 1;
                        }
                        let batch: Vec<_> = futs[wi..wj].iter_mut().map(|f| f.take().expect("future 仅取一次")).collect();
                        done.extend(futures::future::join_all(batch).await);
                        wi = wj;
                    } else {
                        let f = futs[wi].take().expect("future 仅取一次");
                        done.push(f.await);
                        wi += 1;
                    }
                }
                // 波次墙钟（含并发等待）→ tool_ms；轮次计时三段之和恒等于墙钟。
                timings.tool_ms += wave_t0.elapsed().as_millis() as u64;
                let mut newly: HashSet<String> = HashSet::new();
                // G 轮：本波次里模型通过 load_tools 报名的工具名（自下一轮起下发 schema）
                let mut newly_visible: Vec<String> = Vec::new();
                for (tc, (result, ms)) in group.iter().zip(done) {
                    if tc.name == super::presets::RESERVED_EXIT_PLAN_MODE
                        && result.get("exit_plan_mode") == Some(&json!(true))
                    {
                        if let Some(p) = result.get("plan").and_then(Value::as_str) {
                            plan_exit_md_all = Some(p.to_string());
                        }
                    }
                    // R9/R9b：load_skill 或 skill_install 成功 → 已启用工具并入后续轮次清单
                    //（skill_loaded 事件已在 act_exec 内发出；HashSet 去重防重复并入）
                    if (tc.name == RESERVED_LOAD_SKILL || tc.name == RESERVED_SKILL_INSTALL)
                        && result.get("ok") == Some(&json!(true))
                    {
                        if let Some(name) =
                            tc.arguments.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                        {
                            if loaded_skills.insert(name.to_string()) {
                                newly.insert(name.to_string());
                            }
                        }
                    }
                    // G 轮：ask_user 成功 → 记下问题与调用 id，波次末统一收敛为 paused。
                    // 只记第一条：模型一轮里问两个问题是设计外的（第二个问题会随
                    // 回合挂起丢失），记第一条至少保住一个。
                    if paused_by_ask.is_none() && result.get("paused") == Some(&json!(true)) {
                        if let Some(q) = result.get("question").and_then(Value::as_str) {
                            let cid = result
                                .get("tool_call_id")
                                .and_then(Value::as_str)
                                .unwrap_or(tc.id.as_str())
                                .to_string();
                            paused_by_ask = Some((q.to_string(), cid));
                        }
                    }
                    // G 轮：load_tools 报名成功 → 这些名字的完整 schema 自下一轮起下发。
                    // 与技能工具那条并集互不干扰（技能工具走 loaded_skills，这里走 visible）。
                    if tc.name == RESERVED_LOAD_TOOLS && result.get("ok") == Some(&json!(true)) {
                        if let Some(names) = result.get("loaded").and_then(Value::as_array) {
                            for n in names.iter().filter_map(Value::as_str) {
                                newly_visible.push(n.to_string());
                            }
                        }
                    }
                    steps.push(StepRecord { round: rounds, tool: tc.name.clone(), ms });
                    // P2 同回合去重：成功的只读结果写入本回合缓存（失败不缓存，允许重试）。
                    if is_turn_dedupable_tool(&tc.name) && result.get("ok") == Some(&json!(true)) {
                        turn_tool_cache.insert((tc.name.clone(), tc.arguments.to_string()), result.clone());
                    }
                    if tc.name == "todo" {
                        // 验收清单落 todo = 「清单已建立」，contract_first 后续轮次放行。
                        acceptance_seen = true;
                    }
                    if result.get("ok") != Some(&json!(true)) {
                        tool_failures += 1;
                    }
                    // P4c：更新「同工具 + 同参数」连续重复计数（不论成败——同一失败调用反复
                    // 重放同样是无进展；真正换了参数的重试会重置计数，不受影响）。
                    let sig = (tc.name.clone(), tc.arguments.clone());
                    if last_tool_sig.as_ref() == Some(&sig) {
                        repeat_streak += 1;
                    } else {
                        last_tool_sig = Some(sig);
                        repeat_streak = 1;
                    }
                    // R16：胸牌查找（含波次间并入的技能工具）——观测分派元数据化
                    let obs = tools.iter().find(|t| t.name == tc.name).and_then(|t| t.obs.as_ref());
                    // P1 只读循环护栏：act_end 返回本次是否产生了 file_change（写/编辑/bash 改文件）。
                    let wrote = self.act_end(env, &req.session_id, rounds, tc, &result, ms, &cfg, obs).await;
                    // P1 修订：按「有没有产出文件改动」计数，而不是只数 read_file/grep 白名单——
                    // 实测 lane-5010-0 的 70 次 bash 只读扫描（python -c 翻源码）没被计入，
                    // 且 .scratch 临时脚本的写入被当成进度清零，导致 17 分钟零产出也没提醒。
                    // 现在：act_end 只在「非 .scratch 的文件改动」时返回 true。
                    if wrote {
                        read_only_streak = 0;
                        read_only_nudge_step = cfg.read_only_nudge_after.max(1);
                        next_read_only_nudge = read_only_nudge_step;
                    } else {
                        read_only_streak += 1;
                    }
                    // 可寻址 offload：超阈值结果完整落盘（.rsi/offload/...），回喂节选 + 路径标记；
                    // 回喂预算按工具分化（PLAN tools §十一）：信息密集型工具放宽。
                    let feed = super::offload::offload_tool_result(
                        &req.session_id,
                        &tc.id,
                        &tc.name,
                        &result.to_string(),
                        super::tools_exec::effective_result_limit(&tc.name, &cfg),
                        cfg.tool_offload_chars,
                    );
                    round_msgs.push(MemoryMsg {
                        role: "tool".into(),
                        content: Some(feed),
                        tool_calls: None,
                        tool_call_id: Some(tc.id.clone()),
                        attachments: None,
                    });
                }
                // G 轮：ask_user 命中 → 本回合**暂停**而不是结束。
                //
                // 判定放在波次末：同波次里可能还有别的工具在跑（并行），必须等它们
                // 都收尾、结果都落库，回合才能安全挂起——否则那些结果会随回合收敛丢失。
                // 收敛方式：写 `paused` + 问题与 tool_call_id 到 turn 文件，然后把
                // assistant 的「问题」作为本回合最终答复返回（前端据此渲染提问卡）。
                // **不进下一轮 LLM**：那会花一次钱再让模型自己说「我在等回答」。
                if let Some((q, call_id)) = paused_by_ask.as_ref() {
                    // P1：暂停也要记**真实**末尾游标——恢复后 `turn/replay` 的区间以它为界。
                    // 旧实现取 `trace.read(after=0).next`（分页首页消费位置），长 trace 上会把
                    // 暂停点钉在首页边界，恢复补播少给后半程事件。真实末尾由 Memory 的
                    // `trace.meta.end_cursor` 提供；失败退化为 `start_cursor`（宁可多给不漏）。
                    let end_cursor = self
                        .call(env, CAP_MEMORY, json!({"op": "trace.meta", "session_id": req.session_id}), MEM_DEADLINE)
                        .await
                        .ok()
                        .and_then(|v| v.get("end_cursor").and_then(Value::as_u64))
                        .unwrap_or(start_cursor);
                    if turn::mark_paused(&mut turn, q, call_id, end_cursor) {
                        if let Some(s) = turn_store.as_ref() {
                            s.save(&turn);
                        }
                        self.trace(
                            env,
                            &req.session_id,
                            json!({"type": "turn_paused", "turn_id": turn.get("turn_id"), "question": q, "tool_call_id": call_id}),
                        )
                        .await;
                        // 暂停不是失败：ok=true + paused=true，答案位放问题本身
                        // （前端可直接渲染成提问卡，不必再拼一句「我在等你说」）。
                        let mut out = json!({
                            "ok": true,
                            "answer": q,
                            "paused": true,
                            "turn_id": turn.get("turn_id"),
                            "pending": turn.get("pending"),
                            "rounds": rounds,
                            "steps": steps,
                            "session_id": req.session_id,
                        });
                        out["turn_status"] = json!("paused");
                        out["end_cursor"] = json!(end_cursor);
                        return out;
                    }
                }
                if !newly.is_empty() {
                    // 技能工具并集：tools 与 visible 同步（否则「装了却看不见」）
                    let extra = self.session_skill_tools(env, &newly).await;
                    tools.extend(extra.clone());
                    visible.extend(extra);
                }
                // G 轮：load_tools 报名过的工具并入 visible（已在下发集里则跳过，防同名双份）
                for n in newly_visible {
                    if visible.iter().any(|t| t.name == n) {
                        continue;
                    }
                    if let Some(spec) = tools.iter().find(|t| t.name == n).cloned() {
                        visible.push(spec);
                    }
                }
                // P0：新增技能/报名工具后重新排序，保持清单顺序确定。
                visible.sort_by(|a, b| a.name.cmp(&b.name));
            }
            // LOOP-P2/A2：每轮工具/观察结果必须落持久层，否则下一轮 perceive 的历史缺这段；
            // 连续失败 ≥3 才熔断（容忍偶发抖动），已产出内容仍在 trace 与前端可见。
            if !self.observe(env, &req.session_id, &round_msgs).await
                && self.append_fails.load(Ordering::SeqCst) >= 3
            {
                return json!({"ok": false, "error": {"code": "K503", "message": "memory.append 连续失败 3 次，熔断本轮（防工作集与持久层静默分叉）"}});
            }
            messages.extend(round_msgs);
            // 计划模式 exit_plan_mode：round_msgs（含该次工具调用与结果）已落持久层，
            // 直接以完整 Markdown 计划作为本轮最终答复收尾，等待用户确认。
            if let Some(plan_md) = plan_exit_md_all.take() {
                self.trace(env, &req.session_id, json!({"type": "plan_proposed", "round": rounds})).await;
                let mut final_resp = resp.clone();
                final_resp.content = Some(plan_md);
                final_resp.tool_calls.clear();
                return self.finish(env, &req.session_id, final_resp, rounds, steps, sid, usage, timings, std::mem::take(&mut round_reasonings), &cfg, llm_calls, retries, tool_failures, None, None).await;
            }
            if let Some(h) = &hb {
                h.beat_observe();
            }
            // 轮内压缩闸（P0-B）：历史此前**只在 chat 开头判一次**（chat.rs:464），
            // 于是长会话中途历史只增不减、每轮全量重发——成本 O(N²) 涨
            // （实测单会话 371 轮累计 cache_read 47.3M，当日 77.1% 的 credits
            // 来自 cache_read）。这里在轮末按 token 闸再判一次：超工作集预算就
            // 把旧史摘要掉（keep 最近若干条），让下一轮的上下文回到有界大小。
            //
            // 为什么放在轮末而不是轮首：轮末的 messages 已含本轮全部工具结果，
            // 此刻的估算最接近下一轮真正要发的规模；压缩后下一轮直接用新工作集。
            // 压缩是**软动作**（失败则保持原样，不中止），且幂等——未超预算时不触发。
            // P3 降开销：估算一次、复用。workset_budget 只算一次；压缩后（可能已缩短）
            // 只需再判一次决定是否裁剪尾部——trim_workset_by_tokens 内部本就会再估一次
            // （幂等：未超预算直接返回），故这里省掉一遍冗余估算。
            // P0 prompt caching：轮内不再就地折叠旧工具结果（旧实现在此处改写更早的
            // tool 消息 → 历史前缀每轮漂移，上游缓存反复失效）。历史保持只追加；
            // 真正超工作集预算时由下方 maybe_compact 统一做 checkpoint（摘要旧史）。
            let workset_budget = cfg.workset_budget();
            if workset_budget > 0 && context::estimate_messages(&messages) > workset_budget {
                // P3 降开销：把工作集整体 move 进压缩（std::mem::take），省掉进入前的
                // messages.clone()——长会话里每次 clone 都要复制整段历史内容（可达数十万
                // 字符）。压缩内部不满足条件时原样返回该 Vec，故语义等价。
                // P0-2：统一走 maybe_compact（保留窗口由 COMPACT_KEEP + 预算 25% 决定，
                // 不再硬编码 keep=8——轮内与 chat 开头同口径）。
                let compacted =
                    self.maybe_compact(env, &req.session_id, std::mem::take(&mut messages), &cfg, rounds).await;
                messages = compacted;
                // 工作集尾部按 token 裁剪（P0-C）：压缩后仍超预算（或未触发压缩）时收尾。
                if context::estimate_messages(&messages) > workset_budget {
                    let tail = std::mem::take(&mut messages);
                    messages = trim_workset_by_tokens(tail, workset_budget);
                }
            }
            // P1 只读循环护栏：连续只读调用达到阈值 → 注入一次「停止勘察、立即写入」提醒。
            // 放在轮末压缩/裁剪之后：确保提醒不被刚发生的压缩立刻摘要掉，下一轮 LLM 一定看见。
            // 软提醒不中止回合（只读分析类任务可忽略并直接给结论），写入成功即清零重计。
            if wrap_up.is_none()
                && cfg.read_only_nudge_after > 0
                && read_only_streak >= next_read_only_nudge
            {
                next_read_only_nudge = read_only_streak + read_only_nudge_step;
                read_only_nudge_step = read_only_nudge_step
                    .saturating_mul(2)
                    .min(cfg.read_only_nudge_after.saturating_mul(8).max(1));
                self.trace(
                    env,
                    &req.session_id,
                    json!({
                        "type": "policy",
                        "where": "read_only_nudge",
                        "streak": read_only_streak,
                        "round": rounds,
                        "message": "连续无产出改动达到阈值，已提醒立即写入或说明卡点",
                    }),
                )
                .await;
                let stop_hint = if cfg.read_only_stop_after > 0 {
                    format!("连续 {stop_hint_num} 次将强制收敛（停用工具、只允许交最终结论）。", stop_hint_num = cfg.read_only_stop_after)
                } else {
                    String::new()
                };
                let reminder = MemoryMsg {
                    role: "user".into(),
                    content: Some(format!(
                        "[系统] 已连续 {read_only_streak} 次工具调用（只读/扫描/查询等）没有产生实际产出文件的改动（.scratch 临时脚本不算）。{stop_hint}\n\
停止继续勘察，立即落一次实际写入（edit_file / write_file 或执行修改命令），或者直接回答「卡在哪个判断、需要什么」。\n\
如果本任务本来就是只读分析，请直接给出结论；不要重复读同一文件——读文件不是进度，写文件才是。\n\
若确实必须继续读取：请把互不依赖的 read_file/grep 合并进同一轮（一次回复可并发多个 tool_call），\
用 read_file/grep 读取片段，禁止用 bash python -c 反复逐段打印同一个文件（每次调用都会重发全部上下文）。"
                    )),
                    tool_calls: None,
                    tool_call_id: None,
                    attachments: None,
                };
                self.observe(env, &req.session_id, &[reminder.clone()]).await;
                messages.push(reminder);
            }
            // 只读硬上限：软提醒可被忽略（实测 501 轮只读扫描里注入了大量提醒仍在循环），
            // 达到上限即转入强制收敛轮（剥离工具、保留成果，不再空转烧钱）。
            if wrap_up.is_none()
                && cfg.read_only_stop_after > 0
                && read_only_streak >= cfg.read_only_stop_after
            {
                self.wrap_up_once(env, &req.session_id, &mut messages, &mut wrap_up, StopReason::ReadOnly).await;
            }
            // 单回合工具轮次软上限：覆盖「有少量写入重置只读计数、但整体无限循环」的长回合
            // （实测一条 501 轮 / 全程仅 1 个 tool_call/轮 / 0 次实际文件改动）。
            if wrap_up.is_none()
                && cfg.turn_round_limit > 0
                && rounds as usize >= cfg.turn_round_limit
            {
                self.wrap_up_once(env, &req.session_id, &mut messages, &mut wrap_up, StopReason::RoundLimit).await;
            }
            // 停车检查点②：工具波次完成后（不必等下一轮 LLM 调用才知道要停）
            if let Some(reason) = self.check_budget(&budget, &usage) {
                if reason.is_hard() {
                    return self
                        .budget_stop(env, &req.session_id, rounds, &steps, reason, usage, timings, llm_calls, retries, tool_failures)
                        .await;
                }
                self.wrap_up_once(env, &req.session_id, &mut messages, &mut wrap_up, reason).await;
            }
            // 停车检查点②c：无进展熔断（P4c）——同一工具 + 同参数连续重复达到阈值即收尾，
            // 交出「已完成 / 未完成 / 下一步」，而不是继续空转烧钱、占满轮次把真进度挤掉。
            // 只在**没有** wrap_up 时生效：预算软收敛已接管出口，不与非进展原因叠加。
            if wrap_up.is_none()
                && cfg.no_progress_repeat_limit > 0
                && repeat_streak >= cfg.no_progress_repeat_limit
            {
                let msg = format!(
                    "无进展熔断：同一工具 {} 连续 {} 次以相同参数重复调用（阈值 {}），已停止空转",
                    last_tool_sig.as_ref().map(|(n, _)| n.as_str()).unwrap_or("?"),
                    repeat_streak,
                    cfg.no_progress_repeat_limit
                );
                return self
                    .no_progress_stop(env, &req.session_id, rounds, &steps, &msg, usage, timings, llm_calls, retries, tool_failures)
                    .await;
            }
        }

        // 停车检查点③：轮次耗尽前的强制收敛轮（预算可能恰在此间耗尽）
        if let Some(reason) = self.check_budget(&budget, &usage) {
            if reason.is_hard() {
                return self
                    .budget_stop(env, &req.session_id, rounds, &steps, reason, usage, timings, llm_calls, retries, tool_failures)
                    .await;
            }
            wrap_up = Some(reason);
        }
        // 轮次耗尽：最后一轮不带工具，强制收敛（同样先过发送前收紧）
        rounds += 1;
        let sid = self.next_sid(&req.session_id); // 单调唯一，形状不变
        let stream = stream_path.as_deref().map(|p| (p, sid.as_str()));
        messages = match context::tighten_for_context(messages, &cfg) {
            Ok(m) => m,
            Err(v) => {
                let msg = v["error"]["message"].as_str().unwrap_or_default().to_string();
                self.trace(env, &req.session_id, json!({"type": "error", "where": "context", "message": msg})).await;
                return v;
            }
        };
        let resp = match self
            .plan_with_retry(
                env, &req.session_id, &mut messages, None, stream, &cfg, &mut retries,
                None, env_tail.as_ref(),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                self.trace(env, &req.session_id, json!({"type": "error", "where": "llm.chat", "message": e.to_string()})).await;
                return json!({"ok": false, "error": {"code": e.code(), "message": format!("llm chat failed: {e}")}});
            }
        };
        usage.add(resp.usage.as_ref());
        // P5 观测：收敛/强制轮的请求同样累计 HTTP 尝试次数（同一 usage 账）。
        usage.add_http_attempts(resp.http_attempts);
        // P4b：收敛/强制轮的计费同样回写任务账（同 siteA）。
        self.record_spent(&budget_root, &req.session_id, usage.total());
        timings.llm_ms += resp.elapsed_ms.unwrap_or(0);
        llm_calls += 1;
        if resp.ok && resp.tool_calls.is_empty() {
            return self
                .finish(
                    env, &req.session_id, resp, rounds, steps, sid, usage, timings,
                    std::mem::take(&mut round_reasonings), &cfg, llm_calls, retries, tool_failures,
                    wrap_up,
                    None,
                )
                .await;
        }
        // 收敛轮没交出答案（模型仍在发工具调用 / LLM 失败）：预算已到点，
        // 宁可交一份「进度报告」也不把本轮成果整批丢掉。
        if let Some(reason) = wrap_up {
            let report = Self::wrap_up_report(rounds, &steps, reason, &cfg);
            let mut resp = resp;
            resp.content = Some(report);
            resp.tool_calls.clear();
            return self
                .finish(
                    env, &req.session_id, resp, rounds, steps, sid, usage, timings,
                    std::mem::take(&mut round_reasonings), &cfg, llm_calls, retries, tool_failures,
                    wrap_up,
                    None,
                )
                .await;
        }
        self.trace(env, &req.session_id, json!({"type": "error", "where": "max_rounds", "message": format!("agent loop exhausted max_rounds={max_rounds}")})).await;
        // E7-C2：轮次耗尽出口也交画像（三出口闭环：自然收敛 / 预算停 / 失败收敛）。
        self.summary_after_stop(env, &req.session_id, rounds, &steps, None, None, &usage, timings, llm_calls, retries, tool_failures)
            .await;
        json!({"ok": false, "error": {"code": "K502", "message": format!("agent loop exhausted max_rounds={max_rounds}")}})
    }

    /// 预算硬停（仅 token）：成本上限已到，不再花任何一次 LLM 调用。
    /// 与旧实现一致地返回 K508——调用方（宿主/子代理）据此判断「被预算掐断」。
    async fn budget_stop(
        &self,
        env: &Envelope,
        session_id: &str,
        rounds: u32,
        steps: &[StepRecord],
        reason: StopReason,
        usage: UsageAcc,
        timings: Timings,
        llm_calls: u32,
        retries: u32,
        tool_failures: u32,
    ) -> Value {
        let msg = match reason {
            StopReason::Tokens => "chat 预算耗尽：token 超限",
            StopReason::Credits => "chat 预算耗尽：credits 超限",
            StopReason::Deadline => "chat 预算耗尽：时长超限",
            StopReason::ReadOnly => "连续只读工具调用达到上限",
            StopReason::RoundLimit => "单回合工具轮次达到上限",
        };
        self.trace(env, session_id, json!({"type": "error", "where": "budget", "message": msg})).await;
        // E7-C1：预算硬停也要交 chat_summary——「被掐断」的回合不该在效率画像里缺段。
        self.summary_after_stop(env, session_id, rounds, steps, Some(reason.tag()), None, &usage, timings, llm_calls, retries, tool_failures)
            .await;
        json!({"ok": false, "error": {"code": "K508", "message": msg}})
    }
    /// P4c 无进展熔断出口：同一工具 + 同参数连续重复达到阈值，立即停止空转。
    /// 与 budget_stop 同构——发 error 事件 + 交 chat_summary（stopped_reason 具名）+ 返回 K502。
    /// 错误码沿用 K502（轮次/收敛类兜底码），用扁平 `reason` 区分具体成因（不占用 K503/K508）。
    #[allow(clippy::too_many_arguments)]
    async fn no_progress_stop(
        &self,
        env: &Envelope,
        session_id: &str,
        rounds: u32,
        steps: &[StepRecord],
        msg: &str,
        usage: UsageAcc,
        timings: Timings,
        llm_calls: u32,
        retries: u32,
        tool_failures: u32,
    ) -> Value {
        self.trace(env, session_id, json!({"type": "error", "where": "no_progress", "message": msg})).await;
        // 熔断也要交 chat_summary：画像留段（stopped_by 沿用「非预算=null」，具名成因走 stopped_reason）。
        self.summary_after_stop(env, session_id, rounds, steps, None, Some("no_progress"), &usage, timings, llm_calls, retries, tool_failures)
            .await;
        json!({"ok": false, "error": {"code": "K502", "reason": "no_progress", "message": msg}})
    }

    /// E7-C1/C2：非收敛出口（预算硬停 / 空答案 / 轮次耗尽）的效率画像兜底。
    /// 此前三类出口只发 error、不发 chat_summary——脚本无法区分「没跑」与「跑了但失败」。
    /// 字段与 finish 的收敛版对齐，仅少 budget_secs/max_rounds（静态配置，失败画像非必需）；
    /// stopped_by=None 表示非预算原因（类型沿用收敛版："tokens"/"deadline"/null）。
    #[allow(clippy::too_many_arguments)]
    async fn summary_after_stop(
        &self,
        env: &Envelope,
        session_id: &str,
        rounds: u32,
        steps: &[StepRecord],
        stopped_by: Option<&str>,
        stopped_reason: Option<&str>,
        usage: &UsageAcc,
        timings: Timings,
        llm_calls: u32,
        retries: u32,
        tool_failures: u32,
    ) {
        let step_count = steps.len();
        self.trace(
            env,
            session_id,
            json!({
                "type": "chat_summary",
                "calls": step_count,
                "rounds": rounds,
                "steps": step_count,
                "llm_calls": llm_calls,
                "retries": retries,
                "failures": tool_failures,
                "failure_rate": if step_count == 0 { 0.0 } else {
                    (tool_failures as f64) / (step_count as f64)
                },
                "tokens": usage.to_value(),
                "llm_ms": timings.llm_ms,
                // A3 轮次计时：tool_ms = 工具波次累计，idle_gap_ms = 其余编排/压缩/落盘；
                // 三者之和 == wall_ms（见 Timings::idle_gap_ms 的差值定义）。
                "tool_ms": timings.tool_ms,
                "idle_gap_ms": timings.idle_gap_ms(),
                "wall_ms": timings.wall_ms(),
                "stopped_by": stopped_by,
                "stopped_reason": stopped_reason,
                // P5 观测：HTTP 尝试总次数（null = provider 未上报）。
                "http_attempts": usage.http_attempts_total(),
            }),
        )
        .await;
    }

    /// 墙钟到点：插入一次性 wrap-up 指令并置位软停状态（之后不再执行工具）。
    /// 只提醒一次（`wrap_up` 已置位即返回），防重复注入。
    async fn wrap_up_once(
        &self,
        env: &Envelope,
        session_id: &str,
        messages: &mut Vec<MemoryMsg>,
        wrap_up: &mut Option<StopReason>,
        reason: StopReason,
    ) {
        if wrap_up.is_some() {
            return;
        }
        *wrap_up = Some(reason);
        let (where_, message, text) = match reason {
            StopReason::ReadOnly => (
                "read_only_wrap_up",
                "连续无产出工具调用达到上限，转入强制收敛轮（剥离工具，保留成果）",
                WRAP_UP_READ_ONLY,
            ),
            StopReason::RoundLimit => (
                "round_limit_wrap_up",
                "单回合轮次达到上限，转入强制收敛轮（剥离工具，保留成果）",
                WRAP_UP_ROUND_LIMIT,
            ),
            _ => (
                "budget_wrap_up",
                "墙钟预算到点，转入强制收敛轮（成果保留）",
                WRAP_UP_DEADLINE,
            ),
        };
        self.trace(
            env,
            session_id,
            json!({"type": "policy", "where": where_, "message": message}),
        )
        .await;
        let reminder = MemoryMsg {
            role: "user".into(),
            content: Some(text.into()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        };
        self.observe(env, session_id, &[reminder.clone()]).await;
        messages.push(reminder);
    }

    /// 进度报告兜底：收敛轮没能给出答案时，用已记录的步骤自述进度。
    /// 宁可交一份可续做的清单，也不让本轮成果随中止消失。
    fn wrap_up_report(rounds: u32, steps: &[StepRecord], reason: StopReason, cfg: &AgentLoopConfig) -> String {
        let mut by_tool: Vec<(String, usize)> = Vec::new();
        for s in steps {
            match by_tool.iter_mut().find(|(t, _)| t == &s.tool) {
                Some((_, n)) => *n += 1,
                None => by_tool.push((s.tool.clone(), 1)),
            }
        }
        let detail = if by_tool.is_empty() {
            "（本次未执行工具调用）".to_string()
        } else {
            by_tool
                .iter()
                .map(|(t, n)| format!("{t}×{n}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        format!(
            "[预算到点，自动收敛] 原因：{}。\n\
             已完成：{} 轮、{} 个工具调用（{detail}）。\n\
             未完成：任务尚未收尾，模型未在收敛轮交出答案。\n\
             下一步：按上述进度从断点续做；如需更长单轮时长，调大 agent.budget_secs。",
            match reason {
                StopReason::Tokens => "token 预算耗尽".to_string(),
                StopReason::Credits => format!(
                    "credits 预算耗尽（上限 {:.2} credits，按 input/output/cache_read 折算）",
                    cfg.credit_budget.unwrap_or(0.0)
                ),
                StopReason::Deadline => format!("墙钟预算 {}s 到点", cfg.budget.map(|d| d.as_secs()).unwrap_or(0)),
                StopReason::ReadOnly => format!(
                    "连续只读/无产出工具调用达到上限（{} 次）",
                    cfg.read_only_stop_after
                ),
                StopReason::RoundLimit => format!(
                    "单回合工具轮次达到上限（{} 轮）",
                    cfg.turn_round_limit
                ),
            },
            rounds,
            steps.len(),
        )
    }

    /// 收敛：最终答案入记忆并返回（含 steps）。
    ///
    /// 事件带上 sid（与流式增量对位，供前端复用同一气泡）、reasoning、累计 usage 与
    /// LLM 总耗时。流式增量只经旁路文件实时外抛，不落日志；这条事件才是持久化与
    /// 刷新恢复的唯一依据，因此内容必须与流式所见一致（含思考）。
    /// W9.4：reasonings 携带全部轮次的思考（round + 文本，最终轮在末尾追加），
    /// 前端刷新重放按轮渲染——旁路每轮覆写只留末轮的局限由此补齐。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn finish(
        &self,
        env: &Envelope,
        session_id: &str,
        resp: LlmChatResp,
        rounds: u32,
        steps: Vec<StepRecord>,
        sid: String,
        usage: UsageAcc,
        timings: Timings,
        mut round_reasonings: Vec<(u32, String)>,
        cfg: &AgentLoopConfig,
        llm_calls: u32,
        retries: u32,
        tool_failures: u32,
        wrap_up: Option<StopReason>,
        stopped_reason: Option<&str>,
    ) -> Value {
        let mut answer = resp.content.clone().unwrap_or_default();
        if answer.trim().is_empty() && wrap_up.is_some() {
            // 预算软停：模型没给答案也要交进度报告（不能把成果随空答案一起丢掉）
            answer = Self::wrap_up_report(rounds, &steps, wrap_up.unwrap_or(StopReason::Deadline), cfg);
        }
        if answer.trim().is_empty() {
            // N1：空答案自愈已前移到主循环（本函数唯一的 wrap-up 入口在预算软停
            // 路径，nudge 续跑对其无意义——进度报告兜底已先行）。截断类在此处
            // 仍可能到达（wrap-up 收敛轮），给出与主循环一致的可行动错误。
            let truncated = resp.finish_reason == "length";
            // 与主循环共用同一常量：两处文案曾经各写一份，改一处漏一处。
            let msg = if truncated { LENGTH_EXHAUSTED_MSG } else { "llm 返回了空答案" };
            self.trace(env, session_id, json!({"type": "error", "where": "finish", "message": msg})).await;
            // E7-C2：失败出口同样交画像（steps 已落地的成果数如实上报）。
            self.summary_after_stop(env, session_id, rounds, &steps, None, None, &usage, timings, llm_calls, retries, tool_failures)
                .await;
            let mut err_val = json!({"code": "K502", "message": msg});
            if truncated {
                // P4c：统一改用扁平 reason（与主循环空答案出口同形，落在 error.reason，
                // 而非此前误写的 error.error.reason 畸形嵌套）。
                err_val["reason"] = json!("length");
            }
            return json!({"ok": false, "error": err_val});
        }
        self.observe(
            env,
            session_id,
            &[MemoryMsg {
                role: "assistant".into(),
                content: Some(answer.clone()),
                tool_calls: None,
                tool_call_id: None,
                attachments: None,
            }],
        )
        .await;
        let reasoning = resp.reasoning.clone();
        // 最终轮思考追加到留痕末尾（中间轮已在 chat_body 循环中收集）
        if let Some(t) = reasoning.clone().filter(|s| !s.trim().is_empty()) {
            round_reasonings.push((rounds, t));
        }
        let reasonings_json: Vec<Value> = round_reasonings
            .iter()
            .map(|(r, t)| json!({"round": r, "text": t}))
            .collect();
        // 答案文本兜底扫描（R10 前的既有设计，过滤改造时调用点曾遗失致 e2e 回归）：
        // 答案里提到的成品路径登记为 artifact（与 bash 输出同款启发式）；同一路径若
        // 已由 write_file 结构化登记，前端按回合+路径去重，不重复出卡。
        for p in Self::scan_artifact_paths(&answer, &cfg.output_dir) {
            if !self.fresh_artifact(session_id, &p) {
                continue; // 答案提及但非本轮生成（历史文件）：不上卡，点了也是 404
            }
            self.trace(env, session_id, json!({"type": "artifact", "path": p, "tool": "answer"}))
                .await;
        }
        self.trace(
            env,
            session_id,
            json!({
                "type": "assistant",
                "answer": answer,
                "rounds": rounds,
                "sid": sid,
                "reasoning": reasoning,
                "reasonings": reasonings_json,
                "usage": usage.to_value(),
                "elapsed_ms": timings.llm_ms,
                "tool_ms": timings.tool_ms,
                "idle_gap_ms": timings.idle_gap_ms(),
                // P5 观测：http_attempts = provider 上报的 HTTP 尝试总次数（null = 未上报）。
                "metrics": {
                    "llm_calls": llm_calls,
                    "retries": retries,
                    "tool_failures": tool_failures,
                    "http_attempts": usage.http_attempts_total(),
                },
            }),
        )
        .await;
        // D1 效率可观测：单条 chat_summary 汇总本轮效率画像，脚本无需重扫全部事件。
        // `calls`/`rounds` 同值（本实现每轮恰一次工具波次），保留两键以便未来分离。
        // `steps` = 实际执行的工具调用数（含并行波次内多个），是「调用量」真相源。
        let step_count = steps.len();
        self.trace(
            env,
            session_id,
            json!({
                "type": "chat_summary",
                "calls": step_count,
                "rounds": rounds,
                "steps": step_count,
                "llm_calls": llm_calls,
                "retries": retries,
                "failures": tool_failures,
                "failure_rate": if step_count == 0 { 0.0 } else {
                    (tool_failures as f64) / (step_count as f64)
                },
                "tokens": usage.to_value(),
                "llm_ms": timings.llm_ms,
                "tool_ms": timings.tool_ms,
                "idle_gap_ms": timings.idle_gap_ms(),
                "wall_ms": timings.wall_ms(),
                "budget_secs": cfg.budget.map(|d| d.as_secs()).unwrap_or(0),
                "max_rounds": cfg.max_rounds,
                // 预算停车原因（None = 自然收敛）：`tokens` 硬停 / `deadline` 软收敛。
                // 观测口径：前端不渲染，脚本据此区分「任务做完了」与「被时长掐断」。
                "stopped_by": wrap_up.map(|r| r.tag()),
                "stopped_reason": stopped_reason,
                // P5 观测：HTTP 尝试总次数（null = provider 未上报）。
                "http_attempts": usage.http_attempts_total(),
            }),
        )
        .await;
        json!({"ok": true, "answer": answer, "rounds": rounds, "steps": steps, "session_id": session_id})
    }
}

#[cfg(test)]
mod p2_system_tests {
    use super::*;

    fn m(role: &str, body: &str) -> MemoryMsg {
        MemoryMsg {
            role: role.into(),
            content: Some(body.into()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        }
    }

    /// split_system：不假定首位、只留一个、取最后一条非空、空内容视为无。
    #[test]
    fn split_system_takes_last_nonempty_and_drops_all_others() {
        let (sys, rest) = split_system(vec![
            m("system", "OLD"),
            m("user", "u1"),
            m("system", ""),      // 空内容 → 视为无
            m("assistant", "a1"),
            m("system", "NEW"),   // 最后一条非空 → 采用
        ]);
        assert_eq!(sys.as_ref().and_then(|x| x.content.as_deref()), Some("NEW"));
        let roles: Vec<_> = rest.iter().map(|x| x.role.clone()).collect();
        assert_eq!(roles, vec!["user", "assistant"], "除唯一 system 外全部保留，顺序不变");
        // 无 system 时返回 None
        let (none, rest2) = split_system(vec![m("user", "u"), m("assistant", "a")]);
        assert!(none.is_none());
        assert_eq!(rest2.len(), 2);
    }

    /// trim_workset_by_tokens：system 不在首位时也必须被识别并保留（不再假定 msgs[0]）。
    #[test]
    fn trim_workset_keeps_system_not_at_head() {
        let big = "x".repeat(8000);
        // 病态顺序：head 是 user，system 在中段——旧实现会误把 user 当 system 头保留、把真正
        // 的 system 当普通消息裁掉。
        let msgs = vec![
            m("user", "lead"),
            m("assistant", "a0"),
            m("system", "SYS"),
            m("tool", &big),
            m("tool", &big),
            m("user", "tail"),
        ];
        let out = trim_workset_by_tokens(msgs, 40);
        // 唯一 system 必留且被规范化到首位
        assert_eq!(out.first().map(|x| x.role.as_str()), Some("system"), "{:?}", out.iter().map(|x| x.role.clone()).collect::<Vec<_>>());
        assert_eq!(out[0].content.as_deref(), Some("SYS"));
        // 结果里绝无第二个 system
        assert_eq!(out.iter().filter(|x| x.role == "system").count(), 1);
        // 前缘孤儿 tool 被丢弃
        assert!(out.iter().skip(1).all(|x| x.role != "tool" || x.content.as_deref() == Some("SYS")));
    }

    /// trim_workset_by_tokens：出现多个 system 时只留一个（取最后一条非空、置顶）。
    #[test]
    fn trim_workset_keeps_single_system() {
        // 需要超预算才会进入规范化裁剪路径（预算内直接幂等返回、不重排）；
        // 故在两条 system 之间夹一条超预算大消息，强制走裁剪分支。
        let big = "x".repeat(8000);
        let msgs = vec![
            m("system", "OLD"),
            m("user", "u1"),
            m("system", "NEW"),
            m("tool", &big),
            m("user", "u2"),
        ];
        let out = trim_workset_by_tokens(msgs, 60);
        assert_eq!(out.iter().filter(|x| x.role == "system").count(), 1);
        assert_eq!(out[0].content.as_deref(), Some("NEW"), "取最后一条 system");
        assert_eq!(out.first().map(|x| x.role.as_str()), Some("system"));
    }

    /// 0.3.2：仅本轮上下文模式识别（none/off/本轮/only/local；其余按完整上下文）。
    #[test]
    fn context_mode_is_off_recognizes_only_round_values() {
        for v in ["none", "off", "本轮", "only", "local", " NONE "] {
            assert!(context_mode_is_off(Some(v)), "{v} 应识别为仅本轮");
        }
        for v in ["full", "", "anything"] {
            assert!(!context_mode_is_off(Some(v)), "{v} 应按完整上下文");
        }
        assert!(!context_mode_is_off(None));
    }

    /// append_to_system：不假定首位——对唯一 system 追加；无 system 时不 panic 不新增。
    #[test]
    fn append_to_system_targets_unique_system_anywhere() {
        let mut msgs = vec![m("user", "u"), m("system", "SYS")];
        append_to_system(&mut msgs, "-TAIL");
        assert_eq!(msgs[1].content.as_deref(), Some("SYS-TAIL"));
        let mut no_sys = vec![m("user", "u")];
        append_to_system(&mut no_sys, "-X");
        assert_eq!(no_sys.len(), 1);
        assert_eq!(no_sys[0].content.as_deref(), Some("u"), "无 system 时静默不追加");
    }

    /// P1 行为护栏：宣布式收尾识别（实测 lane-5010-0：「现在开始撰写方案稿。」）。
    #[test]
    fn action_announcement_detection() {
        assert!(looks_like_action_announcement("现在开始撰写方案稿。"));
        assert!(looks_like_action_announcement("Now I'll write the file."));
        assert!(looks_like_action_announcement("接下来我将修改 summary_builder.py"));
        assert!(!looks_like_action_announcement("已完成，产物在 outputs/report.md。"));
        assert!(!looks_like_action_announcement(""));
        let long = format!("现在开始撰写方案稿。{}", "正文".repeat(120));
        assert!(!looks_like_action_announcement(&long), "过长正文不算行动宣告");
    }

    /// A3：Timings 三段恒等式——llm_ms + tool_ms + idle_gap_ms == wall_ms()。
    /// idle 取差值得来，因此只要 llm+tool 不超过墙钟，三段之和必须恰好等于墙钟。
    #[test]
    fn timings_three_segments_sum_to_wall() {
        let t = Timings {
            started: std::time::Instant::now() - std::time::Duration::from_millis(500),
            llm_ms: 120,
            tool_ms: 300,
        };
        let wall = t.wall_ms();
        assert!(wall >= 500, "墙钟应至少有 500ms，实际 {wall}");
        assert_eq!(t.llm_ms + t.tool_ms + t.idle_gap_ms(), wall);
        // llm+tool 超过墙钟时 idle 饱和为 0，不出现下溢 panic
        let over = Timings {
            started: std::time::Instant::now(),
            llm_ms: 5_000,
            tool_ms: 5_000,
        };
        assert_eq!(over.idle_gap_ms(), 0, "超额计时不得下溢");
    }

    /// 派来的活（`from_dispatch`）：下发清单与 visible 同口径摘掉 dispatch_agent，
    /// 别的工具一个不少；配套的 system 尾注写明「自己做完、不要再派」。
    #[test]
    fn from_dispatch_strips_dispatch_agent_and_notes_self_do() {
        let spec = |n: &str| ToolSpec {
            name: n.into(),
            description: String::new(),
            parameters: Value::Null,
            obs: None,
            deferred: None,
        };
        let mut tools = vec![spec(RESERVED_DISPATCH_AGENT), spec("read_file"), spec("bash")];
        let mut visible = vec![spec(RESERVED_DISPATCH_AGENT), spec("read_file")];
        strip_dispatch_agent_tool(&mut tools, &mut visible);
        assert!(tools.iter().all(|t| t.name != RESERVED_DISPATCH_AGENT), "tools 仍需摘掉: {:?}", tools.iter().map(|t| &t.name).collect::<Vec<_>>());
        assert!(visible.iter().all(|t| t.name != RESERVED_DISPATCH_AGENT));
        assert_eq!(tools.len(), 2, "只摘 dispatch_agent，其余工具不许动");
        assert_eq!(visible.len(), 1);

        // 系统尾注：有 system 时追加在尾部，且只有 from_dispatch 才加这条句子。
        let mut msgs = vec![m("system", "SYS"), m("user", "派给你的活")];
        append_to_system(&mut msgs, FROM_DISPATCH_SYSTEM_NOTE);
        let sys = msgs[0].content.clone().unwrap_or_default();
        assert!(sys.contains("这是派给你的活"), "缺自做提示: {sys}");
        assert!(sys.contains("dispatch_agent"), "应点明已禁用哪个工具: {sys}");
    }
}
