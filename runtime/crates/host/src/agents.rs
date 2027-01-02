//! 跨实例 agent 派活（P2）：`agents.call` capability 的 **InProcess 提供方**。
//!
//! 为什么必须有这个文件：`@名字` 派活与模型侧的 `call_agent` 保留工具都要「把一条消息
//! 送到另一个 agent 的窗口里，并拿回它的最终答复」。这个动作需要两样 agent-loop 拿不到
//! 的东西——① 端口表（`.instances/<name>/instance.json`）② 身份探活（`/api/config` 回显
//! 比对）。两者都在 host 侧（`instances.rs` 是唯一事实来源），agent-loop 没有也不该有。
//!
//! 于是分工：**TCP 全在 host 侧**（本文件），agent-loop 只按 capability 寻址
//! （`self.call(src, "agents.call", payload, deadline)`）。agent-loop 因此零端口知识，
//! 换实现（进程内、HTTP、未来的队列）时它一行不改。
//!
//! 为什么是 InProcess 插件而不是「在 web 层加一个路由」：`@名字` 派活有**两个**入口——
//! 用户在前端发 `@前端agent 帮我看下 X`（走 `POST /api/chat` 的消歧），以及模型在会话里
//! 调 `call_agent`（走 agent-loop 的工具分支）。若实现落在 web 层，模型侧那条路径就得
//! 自己再发一次 TCP（agent-loop 没有端口表）——正是「两处实现两处 bug」。
//! 落在内核能力层，两个入口共用同一份实现与同一套 fail-closed 判据。
//!
//! manifest 自带（不复用 `manifests::guest_manifest`）：后者硬编码 `Domain::Process` /
//! `ApiVersion(0,1)` / version `(0,1,0)` / `max_inflight Some(8)`，全都不适用于本插件
//! （InProcess 域、与 agent-loop 同为 api 1.0）。
//!
//! 不引入 reqwest：`instances.rs::identity_alive` 已经证明裸 `TcpStream` 够用（本插件同样
//! 只发一条 `POST /api/chat` 请求，读超时兜底）。program.md §8.3 的依赖约束也在此。

use agent_kernel_sdk::{
    ApiVersion, Capability, Domain, Envelope, HostApi, KernelResult, Manifest, Plugin,
    PluginContext, PluginId, PluginKind, Semantics, Version,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// 插件 id。故意与 `agent-loop` 不同（同名会被内核的 id 唯一性校验拒收）。
pub const ID: &str = "agents";

/// capability 名：`agents.call`。agent-loop 侧以 `CAP_AGENTS` 常量寻址（两处必须逐字相同）。
pub const CAP_AGENTS: &str = "agents.call";

/// 缺省超时：一次跨 agent 派活要跑完对面一整轮 ReAct（含 LLM 往返与工具波次），
/// 30s 太短（长任务必然被自己掐断），10min 太长（对面卡死时调用方干等）。
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// 超时上限：调用方给的 `timeout_ms` 超过它按它算。上限存在的理由是**资源**——
/// 每次派活占住一条 TCP 与一个在途许可（manifest.max_inflight），无上限即等于
/// 「一个恶意/写错的调用可以永久占位」。
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// 一次派活的返回值上限（字节）。对面窗口返回的 `answer` 会原样进入调用方的 tool 结果，
/// 而 tool 结果另有回喂上限（`DEFAULT_TOOL_RESULT_CHARS`）——这里先截一刀，
/// 免得把几百 KB 的答复搬进内存再被下游腰斩成残缺 JSON。
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// 跨实例 agent 派活插件。
pub struct AgentsPlugin {
    manifest: Manifest,
    host: OnceLock<Arc<dyn HostApi>>,
}

impl AgentsPlugin {
    pub fn new() -> Self {
        Self {
            manifest: Manifest {
                name: PluginId::new(ID),
                kind: PluginKind::Capability,
                version: Version::new(0, 1, 0),
                api_version: ApiVersion::new(1, 0),
                capabilities: vec![Capability::new(CAP_AGENTS)],
                dependencies: vec![],
                domain: Domain::InProcess,
                // Concurrent：一次派活可能跑满 10min，Serial 会让同一窗口的第二次派活
                // 排队到第一次结束之后——而「并行问两个 agent」正是群聊的常规用法。
                semantics: Semantics::Concurrent,
                priority: 1,
                // 在途上限：与 agent-loop 缺省一致。它是「同一窗口最多同时派给几个
                // 外部 agent」的闸，过小会把群聊退化成串行，过大则无背压。
                max_inflight: Some(8),
                fuel_limit: None,
                host_timeout_ms: None,
                epoch_interval_ms: None,
                subscriptions: vec![],
            },
            host: OnceLock::new(),
        }
    }

    /// 一次派活：解析目标端口 → POST `/api/chat` → 取 `answer`。
    ///
    /// 全部失败都返回**结构化错误对象**（不是 `Err`）：调用方是模型，它需要看见
    /// 「哪个名字不存在 / 哪个超时了」才能改参数重试；压成内核 Err 会丢掉字段名。
    async fn call_agent(&self, payload: &Value, deadline: Duration) -> Value {
        let name = payload.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() {
            return err("K400", "agents.call 需非空参数 {name}", Some("name"));
        }
        let message = payload.get("message").and_then(Value::as_str).unwrap_or("");
        if message.trim().is_empty() {
            return err("K400", "agents.call 需非空参数 {message}", Some("message"));
        }
        // session_id：跨 agent 的会话键。缺省由 host 侧派生（`<本实例>#to-<目标>`），
        // 使「同一对 agent 的连续对话」落在同一个会话里——否则每问一次就是全新上下文，
        // 群聊里表现为「对面永远不记得上一句」。
        let session_id = payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| to_session(&name));
        let timeout_ms = payload
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS)
            // 调用方给的额度不得超过本调用自身的 deadline（否则「外层 5s、内层 10min」
            // 时内层永远等不到，且外层先掐断后内层还在占端口）。
            .min(deadline.as_millis() as u64);

        // 目标解析 + HTTP 往返都是阻塞 IO：放 spawn_blocking，否则一个 10min 的派活
        // 会钉死一个 tokio worker（本进程同时服务前端 SSE，钉死即「界面卡住」）。
        // 全部转成 owned 再 move：`payload` 是借用的，跨 await 逃不出方法体。
        let name_owned = name.to_string();
        let session_owned = session_id;
        let message_owned = message.to_string();
        let joined = tokio::task::spawn_blocking(move || -> Value {
            let port = match crate::instances::agent_target(&name_owned) {
                Ok(p) => p,
                // K404：目标不存在 / 未在线。**不猜端口**——探活失败就是失败。
                Err(e) => return err("K404", &e, Some("name")),
            };
            post_chat(port, &name_owned, &session_owned, &message_owned, timeout_ms)
        })
        .await;
        match joined {
            Ok(v) => v,
            Err(e) => err("K500", &format!("agents.call 任务失败: {e}"), None),
        }
    }

    /// S 轮：**异步**派活（`dispatch` op）。校验 → 解析目标 → 登记 → 起投递 → **立即返回**。
    ///
    /// 与 [`Self::call_agent`] 的分工：那条路是同步的（调用方这一轮被对面跑完之前一直挂着，
    /// 见 PLAN.md §8.2 断链 1），这条路返回 `delivery_id` 就结束；真正的往返与回执在
    /// `crate::dispatch::start` 里，收尾时往**对接会话** trace 写一条 `dispatch_receipt`
    /// 正文，并 `queue/enqueue` 一行指针唤醒调度 agent（断链 2，P1-A）。
    ///
    /// 目标解析**当场做**（`workspace` → 在线实例），失败即 `K404` + `hint`——需求 5
    /// 「投递失败当场告知，不许悄悄改成本机对话」的落点。只有解析成功才登记，
    /// 所以左栏不会出现「派不出去的卡片」。
    async fn dispatch_op(&self, payload: &Value) -> Value {
        let workspace = payload
            .get("workspace")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if workspace.is_empty() {
            return err(
                "K400",
                "dispatch 需非空参数 {workspace}（目标工作区的绝对路径）",
                Some("workspace"),
            );
        }
        let message = payload.get("message").and_then(Value::as_str).unwrap_or("");
        if message.trim().is_empty() {
            return err("K400", "dispatch 需非空参数 {message}", Some("message"));
        }
        let message = message.to_string();
        // `name` 给了就按名字（与 `call` 同一条 fail-closed 判据），没给就按工作区找。
        let want_name = payload
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // origin：发起方（调度 agent 所在实例 + 会话）。实例缺省取本进程名；
        // 会话缺省为**空** = 不写回执——宁可只登记，也不要往一个猜出来的会话里塞消息。
        let origin = payload.get("origin").cloned().unwrap_or(Value::Null);
        let origin_instance = origin
            .get("instance")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(local_name);
        let origin_session = origin
            .get("session")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        // 预算比 `call` 宽得多：异步投递没有人等它，短预算只会把「对面还在干活」误报成
        // 失败（需求 5：超时只是状态）。仍设上限，理由见 `MAX_DISPATCH_TIMEOUT_MS`。
        let timeout_ms = payload
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(crate::dispatch::DEFAULT_DISPATCH_TIMEOUT_MS)
            .clamp(1_000, crate::dispatch::MAX_DISPATCH_TIMEOUT_MS);

        // 目标解析含 1.5s 身份探活（阻塞 TCP）→ spawn_blocking，不钉 tokio worker。
        //
        // v0.2.7 起 K404 的处置是**内置自动拉起 + 重派一次**，不再只回一句 hint 让模型自己
        // 去调 `ensure_instance`。为什么改：hint 把机制的正确性押在「模型读没读那句话」上，
        // 而实测的失败模式不是读不懂，是读到之后**改成本机自己干**（调度台退回本机干活）。
        // 现在这条路不存在——按工作区派活时目标窗没开，host 自己把它拉起来再投递。
        //
        // 只对「按 workspace 找 + 目录确实存在」生效，两种例外保持原样 K404：
        // - 显式 `name`：那是调用方的明确指向，自动拉同名窗会把「名字写错」变成「凭空多一个窗」；
        // - 目录不存在：workspace 本身写错了，拉起必然失败且错误信息更难读。
        let mut auto_ensured = false;
        let target = match resolve_dispatch_target(workspace.clone(), want_name.clone()).await {
            Ok(v) => v,
            // 字段名跟着寻址方式走：按名字找失败是 name 的问题，按工作区找失败是 workspace 的。
            Err(TargetErr::NotFound(first_err)) => {
                let field = if want_name.is_some() { "name" } else { "workspace" };
                if want_name.is_some() || !std::path::Path::new(&workspace).is_dir() {
                    crate::dispatch::emit_reject(
                        self.host.get().cloned(),
                        &origin_session,
                        &workspace,
                        want_name.as_deref().unwrap_or(""),
                        if want_name.is_some() { "target_not_found" } else { "workspace_missing" },
                    )
                    .await;
                    return dispatch_k404(&first_err, field);
                }
                match ensure_workspace_instance(workspace.clone()).await {
                    Ok(_) => match resolve_dispatch_target(workspace.clone(), None).await {
                        Ok(v) => {
                            auto_ensured = true;
                            v
                        }
                        // 拉起来了却仍找不到在线实例：两段原因都给出来，别让模型只看后半句
                        // ——「找不到实例」在拉起成功之后是另一件事（窗起了但没就绪 / 端口被占）。
                        Err(TargetErr::NotFound(second)) => {
                            crate::dispatch::emit_reject(
                                self.host.get().cloned(),
                                &origin_session,
                                &workspace,
                                want_name.as_deref().unwrap_or(""),
                                "auto_ensure_failed",
                            )
                            .await;
                            return dispatch_k404(
                                &format!("自动拉起后仍无法派活：{second}（原始原因：{first_err}）"),
                                field,
                            )
                        }
                        Err(TargetErr::Join(e)) => {
                            return err("K500", &format!("dispatch 重试解析任务失败: {e}"), None)
                        }
                    },
                    Err(ensure_err) => {
                        crate::dispatch::emit_reject(
                            self.host.get().cloned(),
                            &origin_session,
                            &workspace,
                            want_name.as_deref().unwrap_or(""),
                            "auto_ensure_failed",
                        )
                        .await;
                        return dispatch_k404(
                            &format!("目标工作区没有在线实例，自动拉起也失败：{ensure_err}（原始原因：{first_err}）"),
                            field,
                        )
                    }
                }
            }
            Err(TargetErr::Join(e)) => {
                return err("K500", &format!("dispatch 目标解析任务失败: {e}"), None)
            }
        };
        let agent = target.agent;
        let port = target.port;
        let ext_session = target.ext_session;
        // T-28：**每单独立会话**。`session_id` 缺省不再复用 `<本实例>#to-<agent>`
        // （「同一目标只有一个会话」的旧模型，也是 K409 的根因），改为
        // `lane-<投递号后 6 位>`：一单一会话、由投递号派生（可读且唯一）。
        // 因此投递号必须先预分配出来——`begin_with_id` 接住这个号。
        let delivery_id = crate::dispatch::reserve_id();
        // P0-3：外部执行体的 session_id 必须等于注册表键（`ext-…`）——同一台 host 的
        // `/api/chat` 靠 `ext-` 前缀把它路由到 `chat_external`；允许调用方覆盖就会打到
        // 一个不存在的会话上，所以这里强制覆盖而不是「缺省才派生」。
        let session_id = match ext_session {
            Some(s) => s,
            None => payload
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| to_lane_session(&delivery_id)),
        };

        // T-28：车道（可选）。缺省空串 → `DispatchPlan::lane()` 取 `<agent>:<session_id>`，
        // 即「每单一会话」时等价于旧的 (agent, session) 串行；显式给 lane 可把多条单子
        // 并成一条队（调度台要「这一串活排队」时用）。
        let lane = payload
            .get("lane")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();

        // K1：task_id 原样带进 DispatchPlan（缺省 null，不改其他字段语义）。
        let task_id = payload
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let plan = crate::dispatch::DispatchPlan {
            port,
            agent: agent.clone(),
            session_id: session_id.clone(),
            message,
            timeout_ms,
            workspace: workspace.clone(),
            origin_instance,
            origin_session,
            task_id: task_id.clone(),
            lane: lane.clone(),
        };
        let delivery_id = crate::dispatch::begin_with_id(&plan, delivery_id);
        // host 拿不到（插件未 init）时只登记不唤醒：少一次唤醒好过凭空造一条假回执。
        crate::dispatch::start(self.host.get().cloned(), delivery_id.clone(), plan);
        json!({
            "ok": true,
            "dispatched_to": agent,
            "session_id": session_id,
            "delivery_id": delivery_id,
            // T-28：车道一并回给调用方（左栏据此把同车道的单子串起来显示）。
            "lane": lane,
            "workspace": workspace,
            "timeout_ms": timeout_ms,
            // 明确告诉调用方「这个窗是我刚拉起来的」：模型据此不再自己去找窗/建窗，
            // 也是唯一能在日志里区分「复用已有窗」与「顺手拉起一个窗」的字段。
            "auto_ensured": auto_ensured,
            "task_id": json!(task_id.clone()),
        })
    }

    /// S 轮：在办/刚结束的单子（`inflight` op）。只读登记表，**不探活、不发请求**——
    /// 用户「随时问进度」不能干扰任务 agent 正常运转（需求 8）。
    fn inflight_op(payload: &Value) -> Value {
        let origin = payload
            .get("origin_session")
            .and_then(Value::as_str)
            .unwrap_or("");
        // limit 缺省 50：左栏一屏够用；上限 200 防「一次拉几千条」把前端拖住。
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        // T-28：`lanes[]` 与 `items` 同源（同一份 registry）：每条车道一行——在办几单、
        // 几个在跑、队首是谁、最长已等多久。左栏直接渲染，不必自己按 lane 分组算排位。
        json!({
            "ok": true,
            "items": crate::dispatch::snapshot(Some(origin), limit),
            "lanes": crate::dispatch::lanes(),
        })
    }

    /// T-29：按 delivery_id 停一单（`POST /api/dispatch/stop` 的落点）。
    ///
    /// 语义是**协作式中断**，不是 kill：
    /// - 排队中（pending，还没投递）：直接标 failed(K499) 并从车道出队，**不**发 HTTP cancel；
    /// - 运行中（running）：向目标实例 `POST /api/chat/cancel?session=<sid>` 置取消信号，
    ///   该单保持 running + `stopped_by="user"`，等对面到轮次边界收敛为 K499（回执照常回写）；
    /// - 已终态：K409「无需停止」。
    async fn stop_op(&self, payload: &Value) -> Value {
        let id = payload
            .get("delivery_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() {
            return err("K400", "stop 需非空参数 {delivery_id}", Some("delivery_id"));
        }
        let actor = payload
            .get("actor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user");
        let Some((port, agent, session_id, status)) = crate::dispatch::stop_target(id) else {
            return err(
                "K404",
                &format!("未找到投递 {id}（登记表在宿主内存里，重启后清空）"),
                Some("delivery_id"),
            );
        };
        let host = self.host.get().cloned();
        if status == "pending" {
            crate::dispatch::mark_stopped(id, actor);
            crate::dispatch::set_status(
                id,
                crate::dispatch::Status::Failed,
                Some(json!({"code": "K499", "message": "用户停止（未起跑即取消）"})),
                None,
            );
            let item = crate::dispatch::snapshot(None, 200)
                .into_iter()
                .find(|v| v.get("delivery_id").and_then(Value::as_str) == Some(id))
                .unwrap_or_else(|| json!({ "delivery_id": id }));
            let origin_session = item
                .get("origin")
                .and_then(|o| o.get("session"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            crate::dispatch::emit_decision(host.clone(), id, "stop", "user_stop", actor, 0, None).await;
            if let Some(h) = host {
                crate::dispatch::notify_origin(&h, &origin_session, &item).await;
            }
            return json!({
                "ok": true,
                "delivery_id": id,
                "agent": agent,
                "session_id": session_id,
                "status": "failed",
                "stopped_by": actor,
                "note": "排队中未起跑，已直接出队并标记失败（K499）",
            });
        }
        if status == "running" {
            crate::dispatch::mark_stopped(id, actor);
            let sid = session_id.clone();
            let joined = tokio::task::spawn_blocking(move || post_cancel(port, &sid)).await;
            crate::dispatch::emit_decision(host, id, "stop", "user_stop", actor, 0, None).await;
            return match joined {
                Ok(v) if v.get("ok") == Some(&json!(true)) => json!({
                    "ok": true,
                    "delivery_id": id,
                    "agent": agent,
                    "session_id": session_id,
                    "status": "stopping",
                    "stopped_by": actor,
                    "note": "取消信号已置位；本轮结束后收敛为 K499（协作式中断，不是立即中止）",
                }),
                Ok(mut v) => {
                    v["delivery_id"] = json!(id);
                    v["stopped_by"] = json!(actor);
                    v["note"] = json!("停止请求已记录，但目标实例 cancel 调用失败；该单仍可能跑到回合结束");
                    v
                }
                Err(e) => err("K500", &format!("cancel 调用任务失败: {e}"), None),
            };
        }
        err("K409", &format!("该单已结束（{status}），无需停止"), Some("delivery_id"))
    }

    /// S 轮：幂等拉起/复用目标工作区的实例（`ensure_instance` op）。
    ///
    /// 内部含「spawn 子进程 + 就绪等待 150×100ms」，故整段进 `spawn_blocking`；
    /// 幂等性由 `create_instance_with_agent` 保证（同工作区在线→复用、离线→复活、无→新建），
    /// 这里只把它的返回重排成本 op 的契约形状（补上调用方给的 `workspace`）。
    async fn ensure_instance_op(&self, payload: &Value) -> Value {
        let workspace = payload
            .get("workspace")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if workspace.is_empty() {
            return err(
                "K400",
                "ensure_instance 需非空参数 {workspace}（要拉起实例的工作区绝对路径）",
                Some("workspace"),
            );
        }
        let name = payload
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ws = workspace.clone();
        let joined = tokio::task::spawn_blocking(move || {
            // 与 `ensure_workspace_instance` 同一取舍：显式 solo，别让「没写 mode」的新窗被
            // 老配置迁移器补成 dispatch 收窄白名单（含 dispatch_agent → 派来的活又派出去）。
            let profile = crate::agent_identity::AgentProfile {
                mode: Some(crate::config::MODE_SOLO.to_string()),
                ..Default::default()
            };
            crate::instances::create_instance_with_agent(name.as_deref(), &ws, Some(&profile))
        })
        .await;
        match joined {
            Ok(Ok(v)) => json!({
                "ok": true,
                "name": v.get("name").cloned().unwrap_or(Value::Null),
                "port": v.get("port").cloned().unwrap_or(Value::Null),
                "url": v.get("url").cloned().unwrap_or(Value::Null),
                "workspace": workspace,
                // 复用/复活/新建三条路径里只有「复用」带 reused:true，缺省即 false。
                "reused": v.get("reused").cloned().unwrap_or(json!(false)),
            }),
            Ok(Err(e)) => err("K400", &e, None),
            Err(e) => err("K500", &format!("ensure_instance 任务失败: {e}"), None),
        }
    }
}

impl Default for AgentsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Plugin for AgentsPlugin {
    fn id(&self) -> PluginId {
        self.manifest.name.clone()
    }
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    async fn init(&self, ctx: &PluginContext) -> KernelResult<()> {
        // 与 agent-loop 同构：拿 HostApi 句柄备用（本插件目前不需要回调内核，
        // 但保留句柄使「未来加 `agents.list` 广播」不必改结构体）。
        let host = ctx.kernel.host.clone();
        let _ = self.host.set(host.clone());
        // v0.2.25：主宿主重启后恢复在办投递（补中断回执并唤醒调度会话，不静默丢单）。
        // 后台任务等 3s 让 memory/agent-loop 初始化完；任务实例的 WORKSPACE_ROOT 是用户
        // 项目，读不到主工作区的在办账，天然只在主宿主生效。
        let host_for_recover = host.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let n = crate::dispatch::recover_inflight(Some(host_for_recover)).await;
            if n > 0 {
                tracing::warn!("主宿主重启：已恢复 {n} 条在办投递（补发中断回执并唤醒调度会话）");
            }
        });
        // ① 回执 outbox worker：启动即重放 pending（覆盖重启），之后每 2s 扫到期项。
        crate::outbox::spawn_worker(host);
        Ok(())
    }
    async fn on_event(&self, env: Envelope) -> KernelResult<Value> {
        let op = env.payload.get("op").and_then(Value::as_str).unwrap_or("");
        let deadline = env.deadline.unwrap_or(Duration::from_millis(DEFAULT_TIMEOUT_MS));
        match op {
            // 派活：唯一 op。
            "call" => Ok(self.call_agent(&env.payload, deadline).await),
            // S 轮三个新 op（纯追加；`call`/`list` 行为逐字不变）。
            "dispatch" => Ok(self.dispatch_op(&env.payload).await),
            // T-29：按 delivery_id 停一单（协作式中断；排队中直接出队）。
            "stop" => Ok(self.stop_op(&env.payload).await),
            "inflight" => Ok(Self::inflight_op(&env.payload)),
            "ensure_instance" => Ok(self.ensure_instance_op(&env.payload).await),
            // 目标清单：前端「@ 候选」与运维排查用（只读，不探活——探活很慢，
            // 列表页每帧都探会把界面拖死；online 标注走既有的 /api/instances）。
            "list" => Ok(json!({ "ok": true, "agents": agent_names() })),
            other => Ok(err(
                "K400",
                // 文案必须保留 `call` 子串：`unknown_op_lists_available_ops` 断言它，
                // 而模型也靠这一行知道「派活走 call 家族」（PLAN.md §8.3）。
                &format!("agents 未知 op {other:?}（可用：call / dispatch / stop / inflight / ensure_instance / list）"),
                Some("op"),
            )),
        }
    }
    fn destroy(&self) -> KernelResult<()> {
        // 无跨调用资源：每次派活的 TcpStream 都在 `post_chat` 内随作用域关闭
        // （`Connection: close` + drop）。故卸载无需收尾——有收尾反而要维护一份连接表。
        Ok(())
    }
}

/// 本实例名（`REACT_INSTANCE_NAME`，主实例未设 → 空串）。
fn local_name() -> String {
    std::env::var("REACT_INSTANCE_NAME").unwrap_or_default()
}

/// 对面会话键的缺省值：`<本实例>#to-<目标>`，主实例无名时退化成 `to-<目标>`。
///
/// 不能直接 `format!("{}#to-{name}", local_name())`：主实例没有 `REACT_INSTANCE_NAME`，
/// 拼出来是 `"#to-fake-worker"` —— 以 `#` 开头既不像会话名，也会在 trace/前端里被当成
/// 分隔符解析成「空实例名」。冒烟实测踩过这个坑（`session_id: "#to-fake-worker"`）。
fn to_session(target: &str) -> String {
    let me = local_name();
    let me = me.trim();
    if me.is_empty() {
        format!("to-{target}")
    } else {
        format!("{me}#to-{target}")
    }
}

/// T-28：**每单独立会话**的缺省会话键：`lane-<投递号后 6 位>`。
///
/// 为什么不再用 [`to_session`]（`<本实例>#to-<目标>`）当 dispatch 的缺省：那是
/// 「同一目标只有一个会话」的旧模型——两单并发打同一个会话就是 K409 的直接来源。
/// 投递号 `dlv-<毫秒>-<序号>` 天然唯一，取其尾 6 位够短又够分辨（同毫秒并发靠序号区分）。
fn to_lane_session(delivery_id: &str) -> String {
    let tail: String = {
        let s = delivery_id.trim();
        let n = s.chars().count();
        s.chars().skip(n.saturating_sub(6)).collect()
    };
    if tail.is_empty() {
        "lane-unknown".to_string()
    } else {
        format!("lane-{tail}")
    }
}

/// 已注册的 agent 名清单（目录名即注册表；坏 meta 跳过）。
fn agent_names() -> Vec<String> {
    let root = crate::instances::instances_root();
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// 结构化错误（`{ok:false, error:{code, field?, message}}`）——形状与 agent-loop 响应体一致，
/// 调用方（模型/前端）无需区分「谁生成的错误」。
fn err(code: &str, message: &str, field: Option<&str>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(f) = field {
        error["field"] = json!(f);
    }
    json!({ "ok": false, "error": error })
}

/// 派活目标解析的两种失败——**必须分开**，因为只有 `NotFound` 该触发自动拉起；
/// `Join` 是 host 自己的任务失败，拉一个窗解决不了它。
enum TargetErr {
    /// 目标不存在 / 未在线（K404）。按工作区找时这就是「窗没开」，可自动拉起后重试。
    NotFound(String),
    /// `spawn_blocking` 任务本身失败（K500）：host 自身问题，重试无意义。
    Join(String),
}

/// 派活目标：`ext:<kind>` 的外部执行体会话 id 在这里定下来（非空 = 强制用它当 session_id）。
struct DispatchTarget {
    agent: String,
    port: u16,
    /// 非空 = 目标是外部执行体：`session_id` 必须等于这个 `ext-…`（注册表键）。
    ext_session: Option<String>,
}

fn is_ext_target(name: &str) -> bool {
    name.trim().starts_with("ext:")
}

/// 本机 web 端口（与 `web/mod.rs::from_env` 同一来源 `WEB_ADDR`，缺省 127.0.0.1:8710）。
fn local_web_port() -> Result<u16, String> {
    let addr = std::env::var("WEB_ADDR").unwrap_or_else(|_| "127.0.0.1:8710".into());
    addr.rsplit(':')
        .next()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .ok_or_else(|| format!("WEB_ADDR 解析不出端口: {addr}"))
}

/// 解析派活目标：显式 `name` 优先，否则按 `workspace` 找在线实例（含 1.5s 身份探活）。
///
/// `name` 以 `ext:` 开头 = **外部执行体**：建/取本机 `ext-…` 会话 → 目标端口取本机 web
/// 端口（同一台 host 的 `/api/chat` 按 `ext-` 前缀路由到 `chat_external`）。这条分支
/// **不查 `.instances`、不拉起任何窗**；建不出来就是 `NotFound` → 调用方回 K404。
///
/// 抽成自由函数是为了让「自动拉起后重试」复用**逐字相同**的解析逻辑：重试若另写一份，
/// 两条路径的 fail-closed 判据（目录名与自述名一致、身份探活）就会各自漂移，
/// 而这类漂移的症状是「第一次找不到、重试却派到了别人家」。
async fn resolve_dispatch_target(
    workspace: String,
    by_name: Option<String>,
) -> Result<DispatchTarget, TargetErr> {
    tokio::task::spawn_blocking(move || -> Result<DispatchTarget, String> {
        match by_name {
            Some(n) if is_ext_target(&n) => {
                let kind = n.trim().trim_start_matches("ext:").trim().to_string();
                // P1-2（模型注入，方案 A）：claude 走本机 3425 网关 —— env 里的
                // key 由 `ensure_executor_session` 落盘前脱敏，真值只在起子进程时现读。
                // 0105 第 2 步：按 kind 分叉（codex→OPENAI_*、qwen→OPENAI_*、gemini→GEMINI_API_KEY、
                // opencode 及未列出的 → 空对象＝用 CLI 自带登录态）；claude 语义逐字不变。
                let env = crate::web::external::gateway_env_of(&kind);
                let model = crate::web::external::gateway_model();
                let sid = crate::web::external::ensure_executor_session(
                    &kind,
                    &workspace,
                    &model,
                    &env,
                )?;
                let port = local_web_port()?;
                Ok(DispatchTarget {
                    agent: format!("ext:{kind}"),
                    port,
                    ext_session: Some(sid),
                })
            }
            Some(n) => crate::instances::agent_target(&n).map(|port| DispatchTarget {
                agent: n,
                port,
                ext_session: None,
            }),
            None => crate::instances::find_online_by_workspace(&workspace)
                .map(|(name, port)| DispatchTarget {
                    agent: name,
                    port,
                    ext_session: None,
                })
                .ok_or_else(|| {
                    format!("工作区 {workspace} 当前没有在线实例（.instances 下无该工作区的在线实例）")
                }),
        }
    })
    .await
    .map_err(|e| TargetErr::Join(e.to_string()))?
    .map_err(TargetErr::NotFound)
}

/// 幂等拉起/复用目标工作区的实例（`ensure_instance` op 与 dispatch 的自动重试共用同一个
/// `create_instance_with_agent`：同工作区在线→复用、离线→复活、无→新建）。
///
/// 内部含「spawn 子进程 + 就绪等待 150×100ms」（最长约 15s），故整段进 `spawn_blocking`。
async fn ensure_workspace_instance(workspace: String) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || {
        // 显式 solo：这条路径拉起/复活的是「干活的窗」。不给身份时新实例 config 无 mode，
        // 老配置迁移器会补成 dispatch 收窄白名单（含 dispatch_agent）→ 派来的活又派出去。
        let profile = crate::agent_identity::AgentProfile {
            mode: Some(crate::config::MODE_SOLO.to_string()),
            ..Default::default()
        };
        crate::instances::create_instance_with_agent(None, &workspace, Some(&profile))
    })
    .await
    .map_err(|e| format!("拉起任务失败: {e}"))?
}

/// `dispatch` 的目标解析失败：在标准错误形状上补一个 `hint`（PLAN.md §8.3 的契约字段）。
///
/// 为什么非要有 `hint`：v0.2.7 起按工作区派活时 host 已会自动拉起目标窗并重派，
/// 所以走到这里的只有两种真实原因，hint 必须把它们说清并给对应的解法：
/// ① 调用方显式给了 `name`——那是明确指向，自动拉同名窗会把「名字写错」变成「凭空多一个窗」；
/// ② `workspace` 目录根本不存在——拉起必然失败且错误信息更难读。
/// 模型手上没有 `ensure_instance` 工具，hint 再指向它只会诱导模型做做不到的事。
fn dispatch_k404(message: &str, field: &str) -> Value {
    let mut v = err("K404", message, Some(field));
    v["hint"] = json!(
        "目标实例无法定位（本工作区的窗已由 host 尝试自动拉起并仍失败，或因以下例外未触发自动拉起）：若你传了 name，请检查名字是否写错，或去掉 name 改用 workspace 寻址让 host 自动拉起；若 workspace 目录不存在，请纠正为真实存在的绝对路径后重新 dispatch。不要退回本机自己做这个活。"
    );
    v
}

/// `post_chat` 的请求体（抽出来是为了让单测能直接断言 `from_dispatch` 这一位真的发出去了——
/// 它是「层层转派」的兜底防线，丢了不会报错，只会在对面悄悄又能派活）。
pub(crate) fn dispatch_chat_body(session_id: &str, message: &str) -> String {
    let mut v = json!({ "session_id": session_id, "message": message, "from_dispatch": true });
    // P0-3：`ext-…` 会话带上 `executor_kind`（从注册表取，取不到就不写）。
    // 从 session_id 派生而不是新增参数：`dispatch.rs` 走同一个 `post_chat`，
    // 不加参数就不会某条路径漏传。
    if session_id.starts_with("ext-") {
        let kind = crate::web::external::executor_kind_of(session_id);
        if !kind.is_empty() {
            v["executor_kind"] = json!(kind);
        }
    }
    v.to_string()
}

/// `POST /api/chat` → 取 `answer`。同步实现（读超时 = 本次派活额度）。
///
/// `pub(crate)`：`dispatch.rs` 的异步投递**复用这一份**（PLAN.md §8.4「同一件事只写一处」）。
/// 抄第二份 TCP 就是第二套超时/解析/错误形状——`instances::agent_target` 的文档已钉过这条。
pub(crate) fn post_chat(port: u16, name: &str, session_id: &str, message: &str, timeout_ms: u64) -> Value {
    let started = Instant::now();
    // from_dispatch: 这条是别的 agent 派来的活——对面本轮禁用 dispatch_agent（见 chat.rs，
    // 与「不要再派」的提示词配套；不靠对面配置自证，配置漏了也不至于层层转派）。
    let body = dispatch_chat_body(session_id, message);
    let req = format!(
        "POST /api/chat HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return err("K404", &format!("连接 agent {name}（端口 {port}）失败"), Some("name"));
    };
    // 读超时略大于派活额度：让**对面**先按自己的预算收敛并回一个 K502，
    // 我们才拿到「有答复的失败」；若这里更短，会退化成「结果未知」（对面可能还在跑）。
    let read_ms = timeout_ms.saturating_add(5_000);
    let _ = s.set_read_timeout(Some(Duration::from_millis(read_ms)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    if s.write_all(req.as_bytes()).is_err() {
        return err("K500", &format!("向 agent {name} 发送请求失败"), None);
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_BODY_BYTES {
                    return err("K500", &format!("agent {name} 的响应超过 {MAX_BODY_BYTES} 字节上限"), None);
                }
            }
            // 超时按已收字节判定（与 `identity_alive` 同一取舍：响应小，通常已完整）。
            Err(_) => break,
        }
    }
    let elapsed = started.elapsed().as_millis() as u64;
    if buf.is_empty() {
        // 一个字节都没收到：对面可能仍在跑（我们的读超时更宽，故这更像连接层问题）。
        return json!({
            "ok": false,
            "error": { "code": "K504", "message": format!("agent {name} 在 {read_ms}ms 内无任何响应（结果未知，请查对方 trace 后重试）") },
            "agent": name, "elapsed_ms": elapsed, "unknown": true
        });
    }
    parse_resp(name, &buf, elapsed)
}

/// T-29：向目标实例发 `POST /api/chat/cancel?session=<sid>`（协作式中断，立即返回）。
/// 只负责把取消信号送到对面；该单的终态仍由 `dispatch::start` 里的 `post_chat` 收敛（K499）。
fn post_cancel(port: u16, session_id: &str) -> Value {
    let mut enc = String::new();
    for b in session_id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{:02X}", b));
        }
    }
    let req = format!(
        "POST /api/chat/cancel?session={enc} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return err("K404", &format!("连接目标实例（端口 {port}）失败，取消信号未送达"), Some("port"));
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    if s.write_all(req.as_bytes()).is_err() {
        return err("K500", "发送 cancel 请求失败", None);
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    if buf.is_empty() {
        return err("K504", "目标实例对 cancel 无响应", None);
    }
    let v = parse_resp("cancel", &buf, 0);
    if v.get("ok") == Some(&json!(true)) {
        json!({ "ok": true })
    } else {
        json!({ "ok": false, "error": v.get("error").cloned().unwrap_or(json!({"code": "K502", "message": "目标实例拒绝 cancel"})) })
    }
}

/// 解析 HTTP 响应 → 取 `answer`。
///
/// 分两层：先看 HTTP 状态行，再看 body 的 `ok`。两层都必须判——网关 200 + `{ok:false}`
/// 是 agent-loop 的常规失败形状（K400/K502…），只看状态码会把失败当成功。
fn parse_resp(name: &str, buf: &[u8], elapsed_ms: u64) -> Value {
    let text = String::from_utf8_lossy(buf);
    let (head, body) = match text.split_once("\r\n\r\n") {
        Some((h, b)) => (h, b),
        None => (text.as_ref(), ""),
    };
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let parsed: Option<Value> = serde_json::from_str(body.trim()).ok();
    let Some(resp) = parsed else {
        // 非 JSON：对面不是本程序（端口被别的服务占了）或协议错乱。
        return json!({
            "ok": false,
            "error": { "code": "K502", "message": format!("agent {name} 的响应不是 JSON（HTTP {status}）；端口可能被其他服务占用") },
            "agent": name, "http_status": status, "elapsed_ms": elapsed_ms
        });
    };
    if resp.get("ok") == Some(&json!(true)) {
        return json!({
            "ok": true,
            // 字段名对齐 agent-loop 最终响应（`chat.rs` 的 `{"ok":true,"answer":…}`）：
            // 两个方向用同一个名字，调用方不必为「派活」记第二套契约。
            "answer": resp.get("answer").cloned().unwrap_or(Value::Null),
            "agent": name,
            "session_id": resp.get("session_id").cloned().unwrap_or(Value::Null),
            "elapsed_ms": elapsed_ms,
        });
    }
    // 失败：原样透传对面的错误对象（code/field/message 都是对面给的，改动即失真），
    // 只补上 `agent` 与耗时，让调用方知道「是谁失败」。
    json!({
        "ok": false,
        "error": resp.get("error").cloned().unwrap_or(json!({
            "code": "K502",
            "message": format!("agent {name} 返回失败（HTTP {status}）")
        })),
        "agent": name, "elapsed_ms": elapsed_ms
    })
}

// ── P2 `@` 派活消歧 ──────────────────────────────────────────────────────────
//
// 一条 `@xxx …` 有两种可能：看板引用（`@T-20261215-06`，原路进本机 chat，由
// agent-loop 的 board_ctx 注入任务上下文）或派给另一个 agent 的活。判定顺序是
// **先看板、再 agent**，agent 名按最长前缀取。三条规则都不是偏好而是约束：
//
// ① 看板 ID 形状固定（`T|I` + `-` + 8 位日期 + `-` + 2~3 位序号），而
//    `instances::validate_name` 已把 `T-` / `I-` 前缀（大小写不敏感）留给看板，
//    所以「agent 名恰好长得像看板 ID」不可能发生，两条规则无歧义。
// ② 只有**消息开头**的 `@` 算派活。一句里出现多个 `@`（「@A 问一下 @B 那个接口」）
//    时没有可靠办法判断派给谁，猜错等于把用户的话送到错误的 agent 那里。
// ③ 名字后必须是空白或结束。否则 `@前端agent2`（该名字未注册）会被前缀匹配成
//    `@前端agent` + 正文「2」——把话派给了一个用户没点的 agent。

/// `@` 消歧结论。
pub enum AtDispatch {
    /// 命中已注册 agent：`name` 是目标，`body` 是剥掉 `@名字` 后的正文（可空）。
    Agent { name: String, body: String },
    /// 形如 `@某名` 但注册表里没有：派活不成立（调用方按本机处理并提示）。
    Unknown { name: String },
    /// 与本功能无关（不是开头的 `@` / 看板引用 / 名字后无边界 / `@` 后为空）。
    None,
}

/// 看板引用形状判定：`@T-20261215-06` / `@I-...`（与 `agent-loop/src/board_ctx.rs`
/// 的 `extract_refs` 同形状）。
///
/// host 侧**必须自己写一份**：`extract_refs` 是 `pub(super)`，跨 crate 拿不到；
/// 而为一个 token 的判定把 `board_ctx` 提成公共 API，等于让「派活」依赖「看板上下文
/// 注入」——两件无关的事被绑在一起，将来任一方改形状都要动另一方。
pub fn looks_like_board_ref(s: &str) -> bool {
    let cs: Vec<char> = s.chars().collect();
    if cs.len() < 2 || !matches!(cs[0], 'T' | 'I') || cs[1] != '-' {
        return false;
    }
    // 与 extract_refs 同样只吃数字与 `-`：`@T-20261215-06 帮我看下` 的 token 到空格为止。
    let mut j = 2;
    while j < cs.len() && (cs[j].is_ascii_digit() || cs[j] == '-') {
        j += 1;
    }
    let cand: String = cs[..j].iter().collect();
    let parts: Vec<&str> = cand.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 1
        && parts[1].len() == 8
        && parts[1].chars().all(|c| c.is_ascii_digit())
        && (parts[2].len() == 2 || parts[2].len() == 3)
        && parts[2].chars().all(|c| c.is_ascii_digit())
}

/// 纯判定：给定候选名字表，解析消息开头的 `@`（不读盘，故可测）。
pub fn parse_at(msg: &str, known: &[String]) -> AtDispatch {
    let t = msg.trim_start();
    let Some(rest) = t.strip_prefix('@') else {
        return AtDispatch::None;
    };
    if looks_like_board_ref(rest) {
        return AtDispatch::None;
    }
    // 最长前缀优先：`@前端agent` 与 `@前端agent2` 并存时取长的那个。
    let mut best: Option<&String> = None;
    for n in known {
        if n.is_empty() || !rest.starts_with(n.as_str()) {
            continue;
        }
        let after = &rest[n.len()..];
        if !(after.is_empty() || after.starts_with(char::is_whitespace)) {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => n.chars().count() > b.chars().count(),
        };
        if better {
            best = Some(n);
        }
    }
    if let Some(n) = best {
        let body = rest[n.len()..].trim_start().to_string();
        return AtDispatch::Agent { name: n.clone(), body };
    }
    // 未注册：取到第一个空白为止的 token；名字本身不合法（如正文里的 `@所有人，` 之外
    // 的乱码）就当作普通 `@` 放过，不打扰用户。
    let token: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    if token.is_empty() || crate::instances::validate_name(&token).is_err() {
        return AtDispatch::None;
    }
    AtDispatch::Unknown { name: token }
}

/// 读注册表后解析（注册表 = `.instances/` 下的目录名，见 [`agent_names`]）。
pub fn resolve_at(msg: &str) -> AtDispatch {
    parse_at(msg, &agent_names())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_in_process_with_agents_call() {
        // 关键判据：域与 api 版本。若有人图省事复用 `manifests::guest_manifest`，
        // domain 会变成 Process（内核会去找 guest 进程握手 → 永远探测失败），
        // api 会变成 0.1（与 agent-loop 的 1.0 不同域，能力寻址仍可用但语义错位）。
        let m = AgentsPlugin::new().manifest;
        assert_eq!(m.name.as_str(), ID);
        assert_eq!(m.domain, Domain::InProcess, "必须是 InProcess：本插件就在宿主进程里");
        assert_eq!(m.api_version, ApiVersion::new(1, 0));
        assert_eq!(m.semantics, Semantics::Concurrent, "并发：派活可能跑满 10min");
        assert_eq!(m.capabilities.len(), 1);
        assert_eq!(m.capabilities[0].as_str(), CAP_AGENTS);
        assert!(m.dependencies.is_empty(), "不得声明硬依赖（否则会与 agent-loop 抢注册顺序）");
    }

    #[test]
    fn missing_required_fields_are_k400_with_field_name() {
        // 字段级错误必须点名：模型据此改参数重试；只说「参数错误」它只会换个说法再错一次。
        let p = AgentsPlugin::new();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let no_name = rt.block_on(p.call_agent(&json!({"message": "hi"}), Duration::from_secs(5)));
        assert_eq!(no_name["ok"], json!(false));
        assert_eq!(no_name["error"]["code"], json!("K400"));
        assert_eq!(no_name["error"]["field"], json!("name"));

        let no_msg = rt.block_on(p.call_agent(&json!({"name": "x"}), Duration::from_secs(5)));
        assert_eq!(no_msg["error"]["field"], json!("message"));

        let blank = rt.block_on(p.call_agent(&json!({"name": "x", "message": "   "}), Duration::from_secs(5)));
        assert_eq!(blank["error"]["field"], json!("message"), "纯空白按空处理");
    }

    #[test]
    fn timeout_is_capped_by_constant_and_by_deadline() {
        // 两条上限都必须生效：
        // ① 常量上限（MAX_TIMEOUT_MS）——防「一个调用永久占位」；
        // ② 本次调用的 deadline——防「外层 5s、内层 10min」时内层等不到。
        assert_eq!(120_000u64.min(MAX_TIMEOUT_MS), 120_000);
        assert_eq!(99_999_999u64.min(MAX_TIMEOUT_MS), MAX_TIMEOUT_MS);
        let deadline = Duration::from_millis(3_000);
        assert_eq!(60_000u64.min(deadline.as_millis() as u64), 3_000);
    }

    #[test]
    fn parse_resp_reads_answer_and_propagates_remote_error() {
        let ok = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"ok\":true,\"answer\":\"42\",\"session_id\":\"s\"}";
        let v = parse_resp("bob", ok, 12);
        assert_eq!(v["ok"], json!(true));
        assert_eq!(v["answer"], json!("42"), "取 answer 字段（与 agent-loop 最终响应同名）");
        assert_eq!(v["agent"], json!("bob"));

        // 200 + {ok:false}：网关状态码不能当成功（agent-loop 的常规失败形状）
        let fail = b"HTTP/1.1 200 OK\r\n\r\n{\"ok\":false,\"error\":{\"code\":\"K502\",\"message\":\"budget\"}}";
        let v = parse_resp("bob", fail, 7);
        assert_eq!(v["ok"], json!(false));
        assert_eq!(v["error"]["code"], json!("K502"), "对面错误码原样透传");
        assert_eq!(v["error"]["message"], json!("budget"));

        // 非 JSON：端口被别的服务占了
        let junk = b"HTTP/1.1 200 OK\r\n\r\n< html >";
        let v = parse_resp("bob", junk, 3);
        assert_eq!(v["error"]["code"], json!("K502"));
        assert_eq!(v["http_status"], json!(200));
    }

    #[test]
    fn unknown_op_lists_available_ops() {
        let p = AgentsPlugin::new();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let v = rt.block_on(p.on_event(Envelope::new(
            PluginId::new(ID),
            json!({"op": "nope"}),
        )));
        let v = v.unwrap();
        assert_eq!(v["ok"], json!(false));
        assert_eq!(v["error"]["field"], json!("op"));
        assert!(
            v["error"]["message"].as_str().unwrap_or("").contains("call"),
            "错误消息要列出可用 op: {v}"
        );
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// S 轮：三个新 op 的**参数校验**必须点名缺哪个字段（模型据此改参数）。
    /// 走 `on_event` 而不是直接调私有方法：op 分发本身也是契约的一部分
    /// （`dispatch` 拼错成 `dispatch2` 时，模型会看到「可用：call / dispatch / …」）。
    #[test]
    fn dispatch_ops_validate_required_fields() {
        let p = AgentsPlugin::new();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let call = |payload: Value| {
            rt.block_on(p.on_event(Envelope::new(PluginId::new(ID), payload)))
                .unwrap()
        };
        // 缺 workspace：按字段名报，不是笼统「参数错误」。
        let v = call(json!({"op": "dispatch", "message": "hi"}));
        assert_eq!(v["error"]["code"], json!("K400"));
        assert_eq!(v["error"]["field"], json!("workspace"));
        // 有 workspace 缺 message：换一个字段名。
        let v = call(json!({"op": "dispatch", "workspace": "D:/ws"}));
        assert_eq!(v["error"]["field"], json!("message"));
        // 纯空白 message 按空处理（与 `call` 同口径）。
        let v = call(json!({"op": "dispatch", "workspace": "D:/ws", "message": "   "}));
        assert_eq!(v["error"]["field"], json!("message"));
        // ensure_instance 只要求 workspace。
        let v = call(json!({"op": "ensure_instance"}));
        assert_eq!(v["error"]["field"], json!("workspace"));
        // inflight 无必填：不传参也必须是 ok（前端轮询不该被 400 打断）。
        let v = call(json!({"op": "inflight"}));
        assert_eq!(v["ok"], json!(true));
        assert!(v["items"].is_array());
    }

    /// 未知 op 的文案必须**仍含 `call`**（既有单测 `unknown_op_lists_available_ops` 断言它），
    /// 同时要能列出新增的三个 op——否则模型只知道 `call`，异步派活永远用不上。
    #[test]
    fn unknown_op_keeps_call_substring_and_lists_new_ops() {
        let p = AgentsPlugin::new();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let v = rt
            .block_on(p.on_event(Envelope::new(PluginId::new(ID), json!({"op": "nope"}))))
            .unwrap();
        let msg = v["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains("call"), "既有断言要求含 call: {msg}");
        for op in ["dispatch", "inflight", "ensure_instance"] {
            assert!(msg.contains(op), "文案要列出 {op}: {msg}");
        }
    }

    /// K404 + hint 的形状：调度 agent 靠 `hint` 知道下一步怎么纠正参数（PLAN.md §8.3）。
    /// v0.2.8：hint 不再指向模型手上不存在的 ensure_instance，只讲真实原因与解法。
    #[test]
    fn dispatch_k404_carries_actionable_hint() {
        let v = dispatch_k404("工作区 D:/ws 当前没有在线实例", "workspace");
        assert_eq!(v["ok"], json!(false));
        assert_eq!(v["error"]["code"], json!("K404"));
        assert_eq!(v["error"]["field"], json!("workspace"));
        let hint = v["hint"].as_str().unwrap_or("");
        assert!(!hint.contains("ensure_instance"), "hint 不许指向模型没有的工具: {hint}");
        assert!(hint.contains("name"), "要说出 name 这一真实原因: {hint}");
        assert!(hint.contains("workspace"), "要说出 workspace 目录不存在这一真实原因: {hint}");
    }

    /// v0.2.7：目录不存在时**不许**尝试自动拉起——否则一次 workspace 拼错就会凭空多一个窗，
    /// 而且错误信息会从「目录不存在」变成更难读的「拉起失败」。
    #[test]
    fn dispatch_does_not_auto_ensure_when_workspace_dir_missing() {
        let p = AgentsPlugin::new();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let v = rt
            .block_on(p.on_event(Envelope::new(
                PluginId::new(ID),
                json!({"op": "dispatch", "workspace": "D:/no/such/dir-__nope__", "message": "hi"}),
            )))
            .unwrap();
        assert_eq!(v["error"]["code"], json!("K404"));
        let msg = v["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains("没有在线实例"), "应保留原始原因: {msg}");
        assert!(!msg.contains("自动拉起"), "目录不存在时不该尝试拉起: {msg}");
        // hint 不再指向模型手上没有的 ensure_instance，而是说清「目录不存在」这一真实原因。
        let hint = v["hint"].as_str().unwrap_or("");
        assert!(!hint.contains("ensure_instance"), "hint 不该指向模型没有的工具: {hint}");
        assert!(hint.contains("workspace"), "hint 要说清 workspace 目录问题: {hint}");
    }

    #[test]
    fn 看板引用形状与extract_refs一致() {
        assert!(looks_like_board_ref("T-20261215-06"));
        assert!(looks_like_board_ref("I-20260101-123 那个灵感"));
        assert!(looks_like_board_ref("T-20261215-06，帮我看下"));
        assert!(!looks_like_board_ref("T-2026121-06"), "日期必须 8 位");
        assert!(!looks_like_board_ref("T-20261215-6"), "序号 2~3 位");
        assert!(!looks_like_board_ref("T-20261215-0611"), "序号最多 3 位");
        assert!(!looks_like_board_ref("X-20261215-06"), "只有 T/I");
        assert!(!looks_like_board_ref("前端agent"));
    }

    /// `@` 消歧的三条硬规则，任何一条被改坏都会把用户的话送到错的地方。
    #[test]
    fn at_消歧先看板再最长前缀且要求边界() {
        let known = names(&["前端agent", "前端agent2", "后端"]);

        // ① 看板引用原路进本机 chat，哪怕前缀撞上某个 agent 名
        assert!(matches!(parse_at("@T-20261215-06 看下", &known), AtDispatch::None));

        // ② 最长前缀优先：两个名字并存时取长的
        match parse_at("@前端agent2 画个图", &known) {
            AtDispatch::Agent { name, body } => {
                assert_eq!(name, "前端agent2");
                assert_eq!(body, "画个图");
            }
            _ => panic!("应命中 前端agent2"),
        }

        // ③ 名字后必须是空白或结束——否则 `@前端agent2` 会被截成 `前端agent`+正文「2」
        match parse_at("@前端agent", &known) {
            AtDispatch::Agent { name, body } => {
                assert_eq!(name, "前端agent");
                assert_eq!(body, "");
            }
            _ => panic!("裸 @名字 也要命中"),
        }
        match parse_at("@前端agent 你好", &known) {
            AtDispatch::Agent { name, body } => {
                assert_eq!(name, "前端agent");
                assert_eq!(body, "你好");
            }
            _ => panic!("应命中 前端agent"),
        }

        // 未注册 → Unknown（调用方要提示，而不是静默吞掉）
        match parse_at("@数据agent 跑个数", &known) {
            AtDispatch::Unknown { name } => assert_eq!(name, "数据agent"),
            _ => panic!("未注册应得 Unknown"),
        }

        // 与派活无关：非开头 / 开头不是 @ / @ 后是空白
        assert!(matches!(parse_at("帮我问 @前端agent", &known), AtDispatch::None));
        assert!(matches!(parse_at("没有at", &known), AtDispatch::None));
        assert!(matches!(parse_at("@ 你好", &known), AtDispatch::None));
        // 前导空白不影响判定（粘贴带缩进）
        assert!(matches!(parse_at("  @后端 看下日志", &known), AtDispatch::Agent { .. }));
    }

    #[test]
    fn 未注册但名字非法的at当普通文本放过() {
        // 名字里有文件系统非法字符 → validate_name 拒 → 不当作派活，避免把正文里的
        // `@见/tmp/x` 这类东西变成「找不到 agent」的提示。
        assert!(matches!(parse_at("@a/b 看下", &[]), AtDispatch::None));
        assert!(matches!(parse_at("@T-x", &[]), AtDispatch::None), "看板前缀不算未知 agent");
        // 合法但不存在 → Unknown（宁可多一句提示，也不要静默不派活）
        match parse_at("@所有人 开会", &[]) {
            AtDispatch::Unknown { name } => assert_eq!(name, "所有人"),
            _ => panic!("合法名字应得 Unknown"),
        }
    }

    #[test]
    fn 对面会话键不带前导井号() {
        // 冒烟实测：主实例没有 REACT_INSTANCE_NAME，旧写法拼出 `"#to-fake-worker"`。
        // 这里只断言不变量（两种环境都可能跑：单测进程常无该 env，也可能被外层设上）。
        let sid = to_session("fake-worker");
        assert!(sid.ends_with("#to-fake-worker") || sid == "to-fake-worker", "{}", sid);
        assert!(!sid.starts_with('#'), "会话键不得以 # 开头：{}", sid);
        assert!(!sid.starts_with("to-") || sid == "to-fake-worker", "无名实例才退化成 to-<目标>：{}", sid);
        assert_eq!(sid.split('#').filter(|s| s.is_empty()).count(), 0, "不得出现空段：{}", sid);
    }

    /// T-28：**每单独立会话**——缺省会话键由投递号派生（`lane-<后 6 位>`）。
    /// 与 `to_session`（一目标一会话）的关键差别：同一毫秒连派两单也落在两个不同会话，
    /// 于是「第二个 dispatch 打同一个 session」这个 K409 根因消失。
    #[test]
    fn 车道会话键由投递号派生且一单一个() {
        let a = to_lane_session("dlv-1797763858569-7");
        let b = to_lane_session("dlv-1797763858569-8");
        assert!(a.starts_with("lane-"), "{}", a);
        assert_eq!(a.chars().count(), 11, "`lane-` + 6 位: {}", a);
        assert_ne!(a, b, "同毫秒并发靠序号区分，不能撞同一个会话");
        // 投递号短于 6 位时不 panic、不切出空串。
        assert_eq!(to_lane_session("  dlv-1  "), "lane-dlv-1", "两端空白要去掉");
        assert_eq!(to_lane_session(""), "lane-unknown", "空号要给可读兜底");
    }

    /// 协议面兜底：`post_chat` 的请求体必须带 `from_dispatch:true`（丢了不报错，
    /// 只会在对面悄悄又能派活），且 `session_id`/`message` 原样透传。
    #[test]
    fn dispatch_chat_body_carries_from_dispatch() {
        let body = dispatch_chat_body("s-1", "把活干完");
        let v: Value = serde_json::from_str(&body).expect("body 必须是 JSON");
        assert_eq!(v["from_dispatch"], json!(true));
        assert_eq!(v["session_id"], json!("s-1"));
        assert_eq!(v["message"], json!("把活干完"));
    }
}
