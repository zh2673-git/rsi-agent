//! 跨 agent 派活（P2）：`call_agent` 保留工具。
//!
//! 与 `task`（`subagent.rs`）的分工——两者都是「把活交出去」，但边界不同：
//!
//! | | `task` | `call_agent` |
//! |---|---|---|
//! | 目标 | **本进程内**，同一 agent-loop、同一人格 | **另一个 agent 实例**（独立 host 进程、独立端口、独立人格/模型/技能白名单） |
//! | 寻址 | 自身 PluginId（`call_plugin`） | capability `agents.call`（宿主侧插件按名字解析端口） |
//! | 会话 | 新 session（`#sub-N`） | 对方侧的会话（缺省 `<本实例>#to-<目标>`，可显式给） |
//! | 用途 | 上下文减负：重活外包，只要结论 | 专业分工：把「前端/后端/文案」的活交给挂着那套技能与人格的 agent |
//!
//! 为什么 agent-loop **不自己发 TCP**：它没有端口表（`.instances/<name>/instance.json`
//! 在宿主侧），也没有身份探活判据。把 TCP 写在两个地方 = 两套 bug、两套超时语义。
//! 故本文件只做三件事：参数校验、深度闸、按 capability 寻址；真正的往返在
//! `host/src/agents.rs`（`AgentsPlugin`）。
//!
//! 错误码：`K504 AGENT_TIMEOUT` / `K404`（目标不存在或未在线）/ `K400`（参数或深度）。
//! ★ `K504` 在本 crate 的**响应体**里表示「跨 agent 派活超时」，与内核 `KernelError`
//! 的 `K504 = GenerationMismatch`（`core/src/error.rs`）**没有任何关系**——两者是不同域
//! 的码表（agent-loop 响应体自成一域，既有先例：`K499`/`K508` 为自造码）。注释在此钉死，
//! 免得后来者看到 K504 就去查 GenerationMismatch。

use super::config::AgentLoopConfig;
use super::*;

/// 缺省派活超时：对方要跑完一整轮 ReAct（LLM 往返 + 工具波次），30s 不够、10min 太久。
const DEFAULT_CALL_TIMEOUT_MS: u64 = 120_000;

/// 派活超时上限。存在的理由是资源：每次派活占住一条 TCP + 对方一个在途许可，
/// 无上限 = 「一个写错的调用可以永久占位」。
const MAX_CALL_TIMEOUT_MS: u64 = 600_000;

/// `call_agent` 保留工具的声明（随 tools 下发使模型可见可调）。
///
/// 形状照 `task_spec`：`obs`/`deferred` 均为 None（保留工具不经 deferred 报名机制），
/// `required` 只列真正必填的两个字段——`timeout_ms` 与 `session_id` 有缺省，
/// 列进 required 会逼模型编一个数字出来。
pub(super) fn call_agent_spec() -> ToolSpec {
    ToolSpec {
        name: RESERVED_CALL_AGENT.into(),
        obs: None,
        deferred: None,
        description: "Hand a task to ANOTHER agent instance (a separate rsi-agent window with its own persona, \
model and skill set), and get its final answer back. Use it when the work needs a specialist rather than \
more context — e.g. delegate UI work to a frontend agent. Unlike `task` (which spawns a sub-agent of \
yourself), the target agent keeps its own memory and can be addressed again later. \
Discover names via the `@` candidates in the UI or `agents.list`."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Target agent instance name (e.g. 'frontend-agent'); ASCII, no spaces"},
                "message": {"type": "string", "description": "Self-contained task description with all needed context; the target agent cannot see this conversation"},
                "session_id": {"type": "string", "description": "Optional conversation key on the target side; reuse it to continue the same thread (default: derived from your instance and the target name)"},
                "timeout_ms": {"type": "integer", "description": "Optional wall-clock budget for the whole remote turn (default 120000, max 600000)"}
            },
            "required": ["name", "message"]
        }),
    }
}

impl AgentLoopPlugin {
    /// 执行一次跨 agent 派活。返回值直接作为 tool 结果回喂模型。
    ///
    /// `depth` 是**本会话**的委派深度（顶层 0，`task`/`call_agent` 各 +1）。
    /// 与 `task` 的差别：`task` 在 `depth >= 1` 时一刀切禁止（子代理内不许再委派），
    /// `call_agent` 允许到 `max_call_depth`（缺省 2）——因为「专业 agent 再问一次另一个
    /// 专业的同事」是群聊的正常形态，而 `task` 的嵌套会指数级复制同一份工作集。
    /// 上限仍然必须有：A→B→A 就是活锁，而每一跳都带一份完整上下文。
    pub(super) async fn run_call_agent(
        &self,
        src: &Envelope,
        session_id: &str,
        depth: u32,
        tc: &ToolCall,
    ) -> Value {
        let name = tc.arguments.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() {
            return json!({"ok": false, "error": {"code": "K400", "field": "name",
                "message": "call_agent 需非空参数 {\"name\": str}（目标 agent 实例名）"}});
        }
        let message = tc.arguments.get("message").and_then(Value::as_str).unwrap_or("");
        if message.trim().is_empty() {
            return json!({"ok": false, "error": {"code": "K400", "field": "message",
                "message": "call_agent 需非空参数 {\"message\": str}（自包含的任务描述）"}});
        }
        let cfg = AgentLoopConfig::from_env(self.max_rounds);
        let max_depth = cfg.max_call_depth;
        if depth as usize >= max_depth {
            // 不重试：重试只会更深。把「现在是几层、上限多少」说清楚，模型才知道
            // 该自己做完，而不是换个措辞再派一次。
            return json!({"ok": false, "error": {"code": "K400", "field": "depth",
                "message": format!(
                    "call_agent 超出委派深度上限（当前深度 {depth}，上限 {max_depth}）：请自己完成这一步，不要再派给别的 agent"
                )}});
        }
        let timeout_ms = tc
            .arguments
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_CALL_TIMEOUT_MS)
            .clamp(1_000, MAX_CALL_TIMEOUT_MS);
        let session_arg = tc
            .arguments
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // trace：前端据此画「派给了谁」。与 `subagent` 事件分开命名——子代理与跨实例
        // 派活在界面上是两种框（一个在会话内嵌，一个跳到另一个窗口）。
        self.trace(
            src,
            session_id,
            json!({"type": "agent_call", "agent": name, "depth": depth + 1, "timeout_ms": timeout_ms}),
        )
        .await;

        let mut payload = json!({"op": "call", "name": name, "message": message, "timeout_ms": timeout_ms});
        if let Some(sid) = session_arg {
            payload["session_id"] = json!(sid);
        }
        // 只发 capability，不自建 TCP：寻址、身份探活、超时兜底全在宿主侧插件里。
        // `call()` 会延续本链的 trace_id / priority（内核 v0.1.7 `call_capability_as`）。
        let dispatched = self
            .call(src, CAP_AGENTS, payload, Duration::from_millis(timeout_ms))
            .await;
        match dispatched {
            Ok(v) if v.get("ok") == Some(&json!(true)) => json!({
                "ok": true,
                "agent": name,
                // 字段名与 agent-loop 最终响应一致（`answer`）——两个方向同一契约。
                "answer": v.get("answer").cloned().unwrap_or(Value::Null),
                "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
                "elapsed_ms": v.get("elapsed_ms").cloned().unwrap_or(Value::Null),
            }),
            Ok(v) => {
                // 对面明确回了失败（K400/K404/K502…）：原样透传 code 与 message，
                // 只补 agent 名。重写错误码会让「对面参数错」看起来像「本地失败」。
                let mut out = json!({"ok": false, "agent": name});
                out["error"] = v.get("error").cloned().unwrap_or(json!({
                    "code": "K502", "message": "目标 agent 返回失败但未带 error 字段"
                }));
                if let Some(el) = v.get("elapsed_ms") {
                    out["elapsed_ms"] = el.clone();
                }
                out
            }
            Err(e) => {
                // 内核没交出答复：可能是 deadline 到期（K502）、调度拒收（K403）、
                // 提供方 panic 被隔离。三种都是「结果未知」——对方窗口可能仍在跑，
                // 直接重试会烧两份预算并留下两份矛盾结果。故点名让对方先查 trace。
                let code = e.code();
                let unknown = code == "K502" || code == "K403" || code == "K504";
                let msg = if unknown {
                    format!(
                        "跨 agent 派活未拿到答复（{code}: {e}）：目标 {name} 可能仍在运行或已产出部分结果，\
                         重试前先查它的会话 trace，不要直接重跑"
                    )
                } else {
                    format!("跨 agent 派活失败（{code}: {e}）")
                };
                // ★ K504 = 本 crate 响应体码「派活超时」，与内核 GenerationMismatch 无关。
                json!({
                    "ok": false,
                    "agent": name,
                    "outcome": if unknown { "unknown" } else { "failed" },
                    "error": {"code": "K504", "message": msg, "kernel_code": code}
                })
            }
        }
    }
}
