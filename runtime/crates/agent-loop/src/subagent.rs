//! 子代理委派（R12 拆分自 lib.rs）。
//!
//! 职责：`run_subagent`（新会话复用 agent.chat 全链路，委派深度与预算随链传播 +
//! R11 事件镜像注册）与 `task_spec`（`task` 保留工具的声明，随 tools 下发使模型可见可调）。

use super::*;
use std::sync::atomic::Ordering;

/// `task` 保留工具的声明（随 tools 传给模型，使其在严格函数调用协议下可见可调）。
pub(super) fn task_spec() -> ToolSpec {
    ToolSpec {
        name: RESERVED_TASK.into(),
        obs: None,
        deferred: None,
        description: "Delegate a self-contained subtask to a sub-agent (fresh session, same tools). \
Returns only the final answer. Use for heavy research/exploration/summarization to keep this context clean."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "Self-contained task description with all needed context"}
            },
            "required": ["task"]
        }),
    }
}

/// I-3：子代理失败的两支（成功支见 `run_subagent`，返回结构不变）。
///
/// 为什么必须分开：模型拿到的若是 `failed`（答复回来了，内容是失败），重试是合理的；
/// 若是 `unknown`（内核没交出答复：整体 deadline 到期被 K502 掐断、调度拒收、插件 panic
/// 被隔离），子会话**可能仍在跑或已产出部分结果**——直接重跑会同时烧两份预算，并留下
/// 两份互相矛盾的结果。故 `unknown` 的消息里点名子会话 id 并要求「先查 trace，不要直接重跑」。
///
/// 判据边界（诚实声明）：`e.code()` 来自外部 `agent_kernel_sdk`，不是仓库内文件，故
/// `unknown` 的判据是「内核没交出答复」这一事实，而不是某个错误码清单。
pub(super) fn subagent_failure(outcome: &str, emsg: &str, sub_session: &str) -> Value {
    let message = if outcome == "unknown" {
        format!(
            "子代理结果未知（内核未返回答复）: 子会话 {sub_session} 可能仍在运行或已产出部分结果，\
             重试前先查它的 trace（按 session_id 过滤），不要直接重跑。原始错误: {emsg}"
        )
    } else {
        format!("子代理失败: {emsg}")
    };
    json!({
        "ok": false,
        "outcome": outcome,
        "sub_session": sub_session,
        "error": {"code": "SUBAGENT_FAILED", "message": message},
    })
}


impl AgentLoopPlugin {
    /// 子代理（Phase 3-3）：新 session_id 复用 agent.chat 全链路（提示词组装/记忆/工具/事件日志）。
    /// 委派深度随链传播：`depth >= 1`（已在子代理内）→ 字段级拒绝再嵌套；
    /// 子会话事件日志独立（session_id 关联可追溯）。
    /// 预算随链衰减（T4）+ 任务级共享账（P4b）：`budget_snap` =
    /// `(剩余ms, 剩余token, 任务根会话id)` 写入子 chat 请求；剩余 token 由父链按本批
    /// 派发个数切分（兄弟子代理分食同一份剩余，不再各拿满额）。
    /// 预算未启用（两者皆 None）→ 只透传任务根，子链退化为各自的 env 缺省（同为禁用）。
    pub(super) async fn run_subagent(
        &self,
        src: &Envelope,
        parent_session: &str,
        task_text: &str,
        depth: u32,
        budget_snap: Option<(Option<u64>, Option<u64>, String)>,
    ) -> Value {
        if depth >= 1 {
            return json!({"ok": false, "error": {"code": "K400", "message": "task 不支持嵌套委派（子代理内不可再调用 task）"}});
        }
        let n = self.sub_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let sub_session = format!("{parent_session}#sub-{n}");
        self.trace(src, parent_session, json!({"type": "subagent", "sub_session": sub_session, "task": task_text}))
            .await;
        let mut payload = json!({"op": "chat", "session_id": sub_session, "user_text": task_text, "depth": depth + 1});
        if let Some((ms_left, toks_left, ref root)) = budget_snap {
            if let Some(ms) = ms_left {
                payload["budget_ms_left"] = json!(ms);
            }
            if let Some(toks) = toks_left {
                payload["tokens_left"] = json!(toks);
            }
            // P4b：任务根会话 id 随链透传——子代理据此把用量写进同一本花费账。
            payload["budget_root"] = json!(root);
        }
        // D2 对齐（内核 v0.1.4+）：子代理回归内核 dispatch——不再进程内直调 chat_body。
        // 收益：① 嵌套编排进入调度账本（per-plugin max_inflight / 全局闸真实计数，
        // 此前的调度盲区闭合）；② Draining 期间被 K403 正确拒收；③ panic 经 B2 隔离；
        // ④ 整体 deadline 由内核 select 强制（取自随链衰减的剩余预算）。
        // trace 连续性：显式拷贝父 trace_id（call_capability 每次生成新 trace，不满足
        // 链路语义，故此处走 call_plugin；寻址按自身 PluginId，组合根装配的名字）。
        let mut env = Envelope::new(PluginId::new(ID), payload);
        env.trace_id = src.trace_id;
        if let Some((Some(ms), _, _)) = budget_snap {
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
