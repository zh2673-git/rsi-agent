//! 子代理委派（R12 拆分自 lib.rs）。
//!
//! 职责：`run_subagent`（新会话复用 agent.chat 全链路，委派深度与预算随链传播 +
//! R11 事件镜像注册）与 `task_spec`（`task` 保留工具的声明，随 tools 下发使模型可见可调）。
//!
//! P4 三件：
//! 1. 交接单 `handoff`——父→子从「一句话」升级为「带验收标准的合同」。走 chat payload
//!    透传（`ChatReq.handoff`），子侧由 `handoff_section` 拼进 system 尾部。
//! 2. 失败三分中的 `needs_input`——子代理在等一个父能自己回答的问题，**不计入 `failed`**。
//! 3. 预算钳制 `clamp_tokens`——第二道保险，主闸在 `chat.rs` 的 `budget_snaps` 切分。

use super::*;
use std::sync::atomic::Ordering;

/// 交接单字数上限。
///
/// 为什么必须有：`handoff` 是模型生成的自由文本，长度不可控；而 system **每轮都重发**。
/// 一段一万字的交接单会把子会话预算吃掉一半，症状是「子代理莫名早早收尾」——红的原因
/// 与「交接单太长」毫无可见关联，属于最难查的一类。4000 字符 ≈ 1.5K token：够写清
/// 验收标准、硬约束、已定决策；不足以搬历史（要搬历史应该让子代理自己 read_file）。
pub(super) const HANDOFF_MAX_CHARS: usize = 4000;

/// `task` 保留工具的声明（随 tools 传给模型，使其在严格函数调用协议下可见可调）。
pub(super) fn task_spec() -> ToolSpec {
    ToolSpec {
        name: RESERVED_TASK.into(),
        obs: None,
        deferred: None,
        description: "Delegate a self-contained subtask to a sub-agent (fresh session, same tools). \
Returns only the final answer. Use for heavy research/exploration/summarization to keep this context clean. \
Pass `handoff` whenever the subtask has acceptance criteria, hard constraints, or a decision already made — \
the sub-agent cannot see this conversation."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "Self-contained task description with all needed context"},
                "handoff": {"type": "string", "description": "Optional handoff note appended to the sub-agent's system prompt: what it must know that the task text does not say — acceptance criteria, constraints, decisions already made, what NOT to redo. Omit when the task text is already complete."}
            },
            "required": ["task"]
        }),
    }
}

/// 交接单段（子侧 system 尾部追加的文本）。空/全空白 → `None`。
///
/// 为什么不发空段：`task` 每次派发都会过这里，发一个空标题等于每轮白烧几十 token，
/// 还会让子代理以为自己漏看了什么。
///
/// 为什么措辞要写「wins over your own reading」：模型对 system 里的两段指令冲突时的
/// 默认行为是折中或忽略后者；交接单是父代理**明确决定过**的事（验收标准、不许重做的部分），
/// 折中就等于把父的决策丢了。冲突时点名上报，比静默折中可查。
pub(super) fn handoff_section(raw: &str) -> Option<String> {
    let body = raw.trim();
    if body.is_empty() {
        return None;
    }
    let total = body.chars().count();
    let (body, cut) = if total > HANDOFF_MAX_CHARS {
        (body.chars().take(HANDOFF_MAX_CHARS).collect::<String>(), true)
    } else {
        (body.to_string(), false)
    };
    let mut s = String::from(
        "\n### Handoff（上级代理写给你的交接单）\n\
This is not a suggestion: it comes from the agent that dispatched you, and it wins over your own \
reading of the task text. If the two contradict, follow the handoff and say so in your answer.\n\n",
    );
    s.push_str(&body);
    if cut {
        s.push_str("\n…（交接单超长，已按字符上限截断；缺失部分请自行核实，不要凭猜补全）");
    }
    s.push('\n');
    Some(s)
}

/// 预算钳制（第二道保险）：子代理拿到的 token 额度不得超过父链此刻剩余。
///
/// 主闸在 `chat.rs` 的 `budget_snaps`——那里按本批派发个数把剩余额度**切分**给兄弟
/// 子代理，各份之和恰等于剩余。这里再钳一次的理由：切分点与派发点之间隔着整个波次
/// 调度，将来任何一处改动（例如给 `task` 加一个「按需追加额度」入口）都可能让某个子
/// 代理凭空拿到超过父剩余的额度，而症状是「总账超支、单看每个子代理都合规」。
/// 宁可多一道 `min`，也不靠「切分逻辑不会改」这个假设。
///
/// 语义：父侧无上限（None）→ 子侧也不该被凭空限住；子侧无额度（None）→ 保持 None
/// （None 表示「不启用预算」，不是「零预算」——钳成 0 会让子代理一次 LLM 都发不出）。
pub(super) fn clamp_tokens(child: Option<u64>, parent_left: Option<u64>) -> Option<u64> {
    match (child, parent_left) {
        (Some(c), Some(p)) => Some(c.min(p)),
        (Some(c), None) => Some(c),
        (None, _) => None,
    }
}

/// 派发时给子代理的预算快照（`chat.rs` 的 `budget_snaps` 构造，`tools_exec` 透传）。
///
/// 为什么是结构体而不是元组：`ms_left` / `tokens_left` / `parent_left` 三个都是
/// `Option<u64>`，元组下标写错不会报错，只会把毫秒当 token 用——而那类 bug 的表现是
/// 「预算莫名其妙很紧」，没人会想到去看元组顺序。
#[derive(Debug, Clone)]
pub(super) struct BudgetSnap {
    /// 墙钟剩余毫秒（子代理 `env.deadline` 取用）。
    pub ms_left: Option<u64>,
    /// 本批切分给这个子代理的 token 额度。
    pub tokens_left: Option<u64>,
    /// 任务根会话 id（整条链共享同一本花费账）。
    pub root: String,
    /// 切分**前**父链此刻的剩余 token —— `clamp_tokens` 的参照系。
    pub parent_left: Option<u64>,
}

/// I-3 + P4：子代理失败的**三支**（成功支见 `run_subagent`，返回结构不变）。
///
/// 为什么必须分开：
/// - `failed`：答复回来了，内容是失败 → 重试是合理的。
/// - `unknown`：内核没交出答复（整体 deadline 到期被 K502 掐断、调度拒收、插件 panic
///   被隔离）→ 子会话**可能仍在跑或已产出部分结果**，直接重跑会同时烧两份预算，并留下
///   两份互相矛盾的结果。故消息里点名子会话 id 并要求「先查 trace，不要直接重跑」。
/// - `needs_input`（P4）：子代理**明确在等一个父能自己回答的问题**（它调了 `ask_user`，
///   而子会话不在前端车道上，用户看不见那张提问卡——所以问题必须回到父这里）。它不是
///   失败：重试同样的 task 只会得到同样的问题。正确动作是父把答案写进 `handoff`
///   或 task 文本，重新派发一次。**不计入 `failed`** 正是为了让模型看到不同的动作指令。
///
/// 判据边界（诚实声明）：`e.code()` 来自外部 `agent_kernel_sdk`，不是仓库内文件，故
/// `unknown` 的判据是「内核没交出答复」这一事实，而不是某个错误码清单。
/// `needs_input` 的判据是「答复是 `paused: true`」——`ask_user` 是当前唯一能让 chat
/// 返回 `paused` 的路径；将来若出现第二个暂停源，这里要跟着复核。
pub(super) fn subagent_failure(outcome: &str, emsg: &str, sub_session: &str) -> Value {
    let (code, message) = match outcome {
        "unknown" => (
            "SUBAGENT_FAILED",
            format!(
                "子代理结果未知（内核未返回答复）: 子会话 {sub_session} 可能仍在运行或已产出部分结果，\
                 重试前先查它的 trace（按 session_id 过滤），不要直接重跑。原始错误: {emsg}"
            ),
        ),
        "needs_input" => (
            "SUBAGENT_NEEDS_INPUT",
            format!(
                "子代理在等一个你能自己回答的问题（子会话 {sub_session}）: {emsg}\n\
                 这不是失败，不要原样重试。把答案写进 handoff（或直接补进 task 文本）后重新派发一次。"
            ),
        ),
        _ => ("SUBAGENT_FAILED", format!("子代理失败: {emsg}")),
    };
    json!({
        "ok": false,
        "outcome": outcome,
        "sub_session": sub_session,
        "error": {"code": code, "message": message},
    })
}


impl AgentLoopPlugin {
    /// 子代理（Phase 3-3）：新 session_id 复用 agent.chat 全链路（提示词组装/记忆/工具/事件日志）。
    /// 委派深度随链传播：`depth >= 1`（已在子代理内）→ 字段级拒绝再嵌套；
    /// 子会话事件日志独立（session_id 关联可追溯）。
    /// 预算随链衰减（T4）+ 任务级共享账（P4b）：`budget_snap` 携带
    /// `(剩余ms, 切分后token, 任务根会话id, 切分前父剩余)` 写入子 chat 请求；剩余 token 由父链按本批
    /// 派发个数切分（兄弟子代理分食同一份剩余，不再各拿满额）。
    /// 预算未启用（两者皆 None）→ 只透传任务根，子链退化为各自的 env 缺省（同为禁用）。
    ///
    /// P4：`handoff` 非空即随 payload 透传（`ChatReq.handoff`），子侧拼进 system 尾部；
    /// 同时进 `subagent` trace 事件（可回放「父当时到底交代了什么」——事后追查
    /// 「子代理为什么这么做」时，这是唯一的原始凭据）。
    pub(super) async fn run_subagent(
        &self,
        src: &Envelope,
        parent_session: &str,
        task_text: &str,
        handoff: Option<&str>,
        depth: u32,
        budget_snap: Option<BudgetSnap>,
    ) -> Value {
        if depth >= 1 {
            return json!({"ok": false, "error": {"code": "K400", "message": "task 不支持嵌套委派（子代理内不可再调用 task）"}});
        }
        // 空白交接单等同于没给（模型常把可选参数填成 ""）：不发空段，也不进 trace。
        let handoff = handoff.map(str::trim).filter(|h| !h.is_empty());
        let n = self.sub_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let sub_session = format!("{parent_session}#sub-{n}");
        let mut ev = json!({"type": "subagent", "sub_session": sub_session, "task": task_text});
        if let Some(h) = handoff {
            ev["handoff"] = json!(h);
        }
        self.trace(src, parent_session, ev).await;
        let mut payload = json!({"op": "chat", "session_id": sub_session, "user_text": task_text, "depth": depth + 1});
        if let Some(h) = handoff {
            payload["handoff"] = json!(h);
        }
        if let Some(snap) = budget_snap.as_ref() {
            if let Some(ms) = snap.ms_left {
                payload["budget_ms_left"] = json!(ms);
            }
            // 第二道钳制：切分已保证 `tokens_left <= parent_left`，这里再 min 一次。
            if let Some(toks) = clamp_tokens(snap.tokens_left, snap.parent_left) {
                payload["tokens_left"] = json!(toks);
            }
            // P4b：任务根会话 id 随链透传——子代理据此把用量写进同一本花费账。
            payload["budget_root"] = json!(snap.root);
        }
        // D2 对齐（内核 v0.1.4+）：子代理回归内核 dispatch——不再进程内直调 chat_body。
        // 收益：① 嵌套编排进入调度账本（per-plugin max_inflight / 全局闸真实计数，
        // 此前的调度盲区闭合）；② Draining 期间被 K403 正确拒收；③ panic 经 B2 隔离；
        // ④ 整体 deadline 由内核 select 强制（取自随链衰减的剩余预算）。
        // trace 连续性：显式拷贝父 trace_id（call_capability 每次生成新 trace，不满足
        // 链路语义，故此处走 call_plugin；寻址按自身 PluginId，组合根装配的名字）。
        let mut env = Envelope::new(PluginId::new(ID), payload);
        env.trace_id = src.trace_id;
        if let Some(Some(ms)) = budget_snap.as_ref().map(|s| s.ms_left) {
            env.deadline = Some(Duration::from_millis(ms));
        }
        let Some(host) = self.host.get() else {
            return json!({"ok": false, "error": {"code": "K500", "message": "agent-loop: host not initialized"}});
        };
        // R11 事件镜像：委派期间子会话 trace 事件同步透传到父 trace（trace() 据 mirrors 表），
        // 前端「子代理」框据此实时呈现过程（思考流式帧另经旁路文件由网关 tail 透传）。
        self.mirrors.lock().unwrap().insert(sub_session.clone(), parent_session.to_string());
        let dispatched = host.call_plugin(env).await;
        self.mirrors.lock().unwrap().remove(&sub_session);
        // I-3：`kernel_error` 记住「答复从未到达」。下面这个 match 把内核 Err 压成同一个
        // 失败对象，于是只看 `resp` 分不出「拿到一个失败答复」与「根本没拿到答复」。
        let (resp, kernel_error) = match dispatched {
            Ok(v) => (v, false),
            Err(e) => (
                json!({"ok": false, "error": {"code": e.code(), "message": e.to_string()}}),
                true,
            ),
        };
        // P4：`paused` 必须判在 `ok` 之前——`ask_user` 暂停时子会话返回的正是
        // `ok: true, paused: true, answer: <问题文本>`。若先走成功支，父会把那句**问题**
        // 当成子代理的最终答案收下（子代理其实什么活都还没干），而且没有任何报错。
        //
        // 重派发的语义：`sub_counter` 每次派发自增，故「父补齐信息后重新派发」会落到
        // **新的** sub_session（`#sub-{n+1}`），不会撞上那个还停在 paused 的旧会话
        // （同 session 并发即 K409）。旧会话的 turn 文件留在 paused 状态，是历史记录，
        // 不是需要清理的垃圾。
        if resp.get("paused") == Some(&json!(true)) {
            let q = resp.get("answer").and_then(Value::as_str).unwrap_or("（子代理未说明缺什么）");
            return subagent_failure("needs_input", q, &sub_session);
        }
        if resp.get("ok") == Some(&json!(true)) {
            json!({
                "ok": true,
                "answer": resp.get("answer").cloned().unwrap_or(Value::Null),
                "sub_session": sub_session,
            })
        } else {
            // 错误消息瘦身（PLAN E2）：只取 error.message，不再把整个响应 JSON 塞进错误
            let emsg = resp
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            let outcome = if kernel_error { "unknown" } else { "failed" };
            subagent_failure(outcome, emsg, &sub_session)
        }
    }
}
