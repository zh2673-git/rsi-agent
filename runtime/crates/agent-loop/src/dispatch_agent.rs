//! 异步派活（S 轮）：`dispatch_agent` 保留工具。
//!
//! 与 `call_agent`（`call_agent.rs`）的**唯一**区别是等待方式，不是目的地：
//!
//! | | `call_agent` | `dispatch_agent` |
//! |---|---|---|
//! | 返回时机 | 对面这一轮**跑完**才返回 | **立即**返回 `delivery_id` |
//! | 调用方这一轮 | 被挂住（最长 10min） | 继续往下走 |
//! | 答复怎么回来 | 本 tool 结果里 | 宿主写回执到本会话 trace + `queue/enqueue` 唤醒本 agent 跑一轮 |
//! | 谁用 | 业务 agent 偶尔问一句同事 | **调度 agent**（它要派完继续处理别的单子） |
//!
//! 为什么必须新增工具而不是给 `call_agent` 加一个 `async: true` 参数：两个工具的
//! **tool 结果形状不同**（一个有 `answer`，一个只有 `delivery_id`），而模型靠 schema 与
//! 结果形状决定下一步。塞进一个工具会让「我到底要不要等」变成模型必须猜的隐式状态，
//! 猜错的代价是「以为派完了其实还在跑」——这正是本工具要消灭的那类 bug。
//!
//! 错误码口径与 `call_agent` 一致（`K400` 参数/深度、`K404` 目标未在线 + `hint`、
//! `K502` 内核未交出答复），因为两者走的是同一个 capability `agents.call`，
//! 只是 op 不同（`dispatch` vs `call`）。宿主侧实现见 `host/src/agents.rs::dispatch_op`。

use super::config::AgentLoopConfig;
use super::*;

impl AgentLoopPlugin {
    /// 执行一次异步派活。返回值直接作为 tool 结果回喂模型。
    ///
    /// `depth` 与 `call_agent` 同口径（本会话的委派深度），但**不**额外加闸：
    /// 派活本身不再占着调用方的轮次，深度上限的意义从「防上下文指数复制」变成
    /// 「防 A→B→A 活锁」，而活锁的判据与 `call_agent` 完全相同，故复用同一个
    /// `max_call_depth`（两个工具各有一套深度上限只会让「为什么这里能派、那里不能」无法解释）。
    pub(super) async fn run_dispatch_agent(
        &self,
        src: &Envelope,
        session_id: &str,
        depth: u32,
        tc: &ToolCall,
    ) -> Value {
        let workspace = tc
            .arguments
            .get("workspace")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if workspace.is_empty() {
            return json!({"ok": false, "error": {"code": "K400", "field": "workspace",
                "message": "dispatch_agent 需非空参数 {\"workspace\": str}（目标工作区的绝对路径）"}});
        }
        let message = tc.arguments.get("message").and_then(Value::as_str).unwrap_or("");
        if message.trim().is_empty() {
            return json!({"ok": false, "error": {"code": "K400", "field": "message",
                "message": "dispatch_agent 需非空参数 {\"message\": str}（自包含的任务描述，对面看不到本会话）"}});
        }
        let cfg = AgentLoopConfig::from_env(self.max_rounds);
        let max_depth = cfg.max_call_depth;
        if depth as usize >= max_depth {
            return json!({"ok": false, "error": {"code": "K400", "field": "depth",
                "message": format!(
                    "dispatch_agent 超出委派深度上限（当前深度 {depth}，上限 {max_depth}）：请自己完成这一步，不要再派给别的 agent"
                )}});
        }
        let name = tc
            .arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let session_arg = tc
            .arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // K1：被派任务ID（可选）。透传给 host，写进 Delivery / 回执，让派活行能跳任务卡。
        // 非法/缺失一律 null，不编造；读侧缺字段即 null（向后兼容）。
        let task_id = tc
            .arguments
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // trace：前端据此画「派给了谁」。事件名与 `call_agent` 的 `agent_call` **分开**——
        // 一个是「我等着它答」，一个是「我已经往下走了」，在时间轴上不是同一种框。
        self.trace(
            src,
            session_id,
            json!({"type": "agent_dispatch", "agent": name, "workspace": workspace, "depth": depth + 1}),
        )
        .await;

        let mut payload = json!({
            "op": "dispatch",
            "workspace": workspace,
            "message": message,
            // origin 是回执的**投递地址**：没有它，宿主不知道把「对面跑完了」写到哪个会话、
            // 唤醒哪个 agent。故两个字段都显式给，不依赖宿主侧猜。
            "origin": { "instance": std::env::var("REACT_INSTANCE_NAME").unwrap_or_default(),
                        "session": session_id },
        });
        if let Some(n) = name {
            payload["name"] = json!(n);
        }
        if let Some(sid) = session_arg {
            payload["session_id"] = json!(sid);
        }
        if let Some(t) = tc.arguments.get("timeout_ms").and_then(Value::as_u64) {
            payload["timeout_ms"] = json!(t);
        }
        if let Some(tid) = task_id {
            payload["task_id"] = json!(tid);
        }
        // deadline 只约束**这一次调用**（校验 + 目标解析 + 登记），不约束对面跑多久：
        // 投递是异步的，把对面的预算塞进本调用的 deadline 等于让「对面在跑」变成超时失败。
        // 60s 足够覆盖 1.5s 身份探活与磁盘读；再多就是本调用自己出问题了。
        let dispatched = self.call(src, CAP_AGENTS, payload, Duration::from_secs(60)).await;
        match dispatched {
            Ok(v) if v.get("ok") == Some(&json!(true)) => {
                // 0.3.1：派活成功后往主会话 trace 补一条 `dispatch_live`——前端据此在时间线上
                // 渲染「任务进行中」折叠卡，直接轮询 /api/dispatch/activity 展示对面进度，
                // 不再靠主窗 LLM 查账（可见性归 UI，不花 token）。
                self.trace(
                    src,
                    session_id,
                    json!({
                        "type": "dispatch_live",
                        "delivery_id": v.get("delivery_id").cloned().unwrap_or(Value::Null),
                        "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
                        "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
                        "agent": v.get("dispatched_to").cloned().unwrap_or(Value::Null),
                        "workspace": workspace.clone(),
                    }),
                )
                .await;
                dispatch_success_result(&v)
            }
            Ok(v) => {
                // 对面明确回了失败（K400/K404+hint/K500…）：原样透传 code/message/hint，
                // 只补 workspace。重写错误码会让「工作区没实例」看起来像「本地失败」。
                let mut out = json!({"ok": false, "workspace": workspace});
                out["error"] = v.get("error").cloned().unwrap_or(json!({
                    "code": "K502", "message": "目标返回失败但未带 error 字段"
                }));
                if let Some(h) = v.get("hint") {
                    out["hint"] = h.clone();
                }
                out
            }
            Err(e) => {
                // 内核没交出答复（deadline / 拒收 / 提供方 panic）：**没有**登记过，
                // 故确定没派出去——与 `call_agent` 的「结果未知」不同，这里可以直说重试。
                let code = e.code();
                json!({
                    "ok": false,
                    "workspace": workspace,
                    "outcome": "not_dispatched",
                    "error": {
                        "code": "K502",
                        "message": format!("异步派活未提交（{code}: {e}）：目标可能未收到消息，可修正后重试"),
                        "kernel_code": code,
                    }
                })
            }
        }
    }
}

/// host dispatch 回执 → 模型看到的 tool 结果的**成功分支形状**。
/// 单独成函数是为了让字段透传可被单测直接钉住（run_dispatch_agent 要起内核，测不起）。
/// 新增字段必须在这里显式列出，白名单式转发——这样漏透传在 review 和测试里都看得见。
fn dispatch_success_result(v: &Value) -> Value {
    json!({
        "ok": true,
        "dispatched_to": v.get("dispatched_to").cloned().unwrap_or(Value::Null),
        "delivery_id": v.get("delivery_id").cloned().unwrap_or(Value::Null),
        "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
        "workspace": v.get("workspace").cloned().unwrap_or(Value::Null),
        // v0.2.7 起 K404 由 host 自动拉起目标窗口再重派；这个布尔是回执里唯一能
        // 区分「复用已有窗」与「顺手拉起一个窗」的字段，必须原样交给模型——
        // 漏掉它就与 dispatch_agent_spec() 里的 auto_ensured 说明自相矛盾。
        "auto_ensured": v.get("auto_ensured").cloned().unwrap_or(Value::Null),
        "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
        // 明确告诉模型「现在**不要**等」：它会看到 ok:true 就想去取结果，
        // 而结果还没产生。这一行是行为约束，不是装饰。
        "note": "已投递，对面正在跑。**不要**在这里等结果，也不要轮询/查账（界面会实时显示\
                 对面进度）；对面跑完会自动给你一条回执并唤醒你。可继续处理别的单子。",
    })
}

/// `dispatch_agent` 保留工具的声明（随 tools 下发使模型可见可调）。
///
/// 形状照 `call_agent_spec`：`obs`/`deferred` 均为 None，`required` 只列真正必填的两个字段
/// （`timeout_ms` / `session_id` / `name` 都有缺省——`name` 缺省时按工作区找在线实例）。
pub(super) fn dispatch_agent_spec() -> ToolSpec {
    ToolSpec {
        name: RESERVED_DISPATCH_AGENT.into(),
        obs: None,
        deferred: None,
        description: "Hand a task to the agent that owns a WORKSPACE, and return IMMEDIATELY without waiting. \
Use this instead of `call_agent` whenever you must keep working after delegating (e.g. dispatch several \
tasks, then report). The target agent runs in its own window with its own persona/model/skills; you get \
back a `delivery_id` now, and a receipt is written into this conversation when the remote turn finishes \
(the receipt also wakes you for a follow-up turn). Do NOT wait for the answer here and do NOT dispatch \
the same task twice. For a follow-up batch of the SAME task, pass the session_id from the previous \
receipt so the target keeps its context instead of re-reading the repo. If the workspace has no online instance the host now opens one itself and \
retries once (the result then carries `auto_ensured: true`), so you never need to create a window \
yourself and must never fall back to doing the work locally."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "workspace": {"type": "string", "description": "Absolute path of the target workspace. The agent instance that owns this workspace receives the task"},
                "message": {"type": "string", "description": "Self-contained task description with all needed context; the target agent cannot see this conversation"},
                "name": {"type": "string", "description": "Optional instance name; omit to use whichever instance owns the workspace"},
                "session_id": {"type": "string", "description": "Optional conversation key on the target side. For a follow-up batch/rework of the SAME task, pass the session_id from the previous receipt (e.g. lane-xxxx) so the target keeps its context; omit only for a brand-new task (default: a fresh per-delivery session)"},
                "timeout_ms": {"type": "integer", "description": "Optional budget for the remote turn (default 3600000 = 60min). A timeout is a STATUS, not a failure: the target may still be running; check board/activity before deciding to re-dispatch"},
                "task_id": {"type": "string", "description": "Optional task id this dispatch belongs to (e.g. T-20261219-27); carried into the receipt so the dispatch row can link to the task card"},
                "executor": {"type": "string", "description": "Optional external executor id of the form `ext:<kind>` (e.g. `ext:claude`). When given, the host does NOT look for an rsi-agent window by workspace: it routes to that external executor session (fail-closed: K404 if it cannot be created/found, NEVER falls back to an rsi-agent window). `workspace` then only names the cwd / writable boundary."}
            },
            "required": ["workspace", "message"]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `required` 必须正好是这两个：漏一个模型就会编值（尤其 `workspace`——编出来的路径
    /// 会让它派到不存在的目录，报错信息还指着「工作区没有在线实例」）。
    #[test]
    fn spec_requires_workspace_and_message_only() {
        let spec = dispatch_agent_spec();
        assert_eq!(spec.name, RESERVED_DISPATCH_AGENT);
        assert_eq!(spec.name, "dispatch_agent");
        let req = spec.parameters["required"].as_array().expect("required 必须是数组");
        let names: Vec<&str> = req.iter().filter_map(Value::as_str).collect();
        assert_eq!(names, vec!["workspace", "message"]);
        // 三个可选项必须在 properties 里（模型据此知道能传），但不在 required 里。
        for k in ["name", "session_id", "timeout_ms"] {
            assert!(spec.parameters["properties"].get(k).is_some(), "缺可选项 {k}");
            assert!(!names.contains(&k), "{k} 有缺省，不能进 required");
        }
        // 保留工具不经 deferred 报名（否则模型第一轮看不到它）。
        assert!(spec.deferred.is_none());
        assert!(spec.obs.is_none());
    }

    /// 描述里必须写清「别等、别重复派」——模型对这两个动作的默认倾向是错的
    /// （看到 ok:true 就想去取结果；没结果就再派一次）。
    #[test]
    fn spec_description_warns_against_waiting_and_duplicates() {
        let d = dispatch_agent_spec().description;
        assert!(d.contains("IMMEDIATELY"), "必须说清立即返回: {d}");
        assert!(d.contains("do NOT dispatch"), "必须禁止重复派活: {d}");
        // v0.2.7：K404 由 host 自动拉起并重试一次，描述里必须写清这一点，否则模型仍会
        // 自己去找窗 / 建窗，或者退回本机干活。
        assert!(d.contains("auto_ensured"), "自动拉起的回执字段要写在描述里: {d}");
        assert!(d.contains("never fall back"), "必须禁止退回本机干活: {d}");
    }

    /// v0.2.8：host 的 dispatch 回执带 auto_ensured（K404 自动拉起标记），
    /// 转发层必须原样透传——漏掉时模型侧的 spec 说明就成了谎话。
    /// 直接测转发函数本体（run_dispatch_agent 要起内核，单测里造不出来）。
    #[test]
    fn success_result_forwards_auto_ensured() {
        for flag in [true, false] {
            let host_reply = json!({
                "ok": true,
                "dispatched_to": "worker",
                "delivery_id": "d-1",
                "session_id": "s-1",
                "workspace": "D:/ws",
                "auto_ensured": flag,
            });
            let out = dispatch_success_result(&host_reply);
            assert_eq!(out.get("auto_ensured"), Some(&json!(flag)),
                "auto_ensured={flag} 必须原样透传给模型");
            assert_eq!(out["dispatched_to"], json!("worker"));
            assert_eq!(out["delivery_id"], json!("d-1"));
        }
        // 对面旧版/异常回执没带该字段时，形状里仍要有这个 key（值为 null），
        // 模型看到的是「未知」而不是「字段不存在」。
        let out = dispatch_success_result(&json!({"ok": true}));
        assert!(out.get("auto_ensured").is_some(), "缺字段时也要保留 key");
        assert_eq!(out["auto_ensured"], Value::Null);
    }

    /// K1：task_id 必须与 auto_ensured 同口径转发——有值原样给，缺省保留 key=null。
    #[test]
    fn success_result_forwards_task_id_nullable() {
        let out = dispatch_success_result(&json!({"ok": true, "task_id": "T-20261219-27"}));
        assert_eq!(out["task_id"], json!("T-20261219-27"));
        let missing = dispatch_success_result(&json!({"ok": true}));
        assert!(missing.get("task_id").is_some(), "缺 task_id 也要保留 key");
        assert_eq!(missing["task_id"], Value::Null);
        let spec = dispatch_agent_spec();
        assert!(spec.parameters["properties"].get("task_id").is_some());
        let req = spec.parameters["required"].as_array().expect("required 数组");
        assert!(!req.iter().any(|v| v.as_str() == Some("task_id")), "task_id 可选，不进 required");
    }
}
