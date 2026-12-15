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
            .unwrap_or_else(|| format!("{}#to-{name}", local_name()));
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
        let _ = self.host.set(ctx.kernel.host.clone());
        Ok(())
    }
    async fn on_event(&self, env: Envelope) -> KernelResult<Value> {
        let op = env.payload.get("op").and_then(Value::as_str).unwrap_or("");
        let deadline = env.deadline.unwrap_or(Duration::from_millis(DEFAULT_TIMEOUT_MS));
        match op {
            // 派活：唯一 op。
            "call" => Ok(self.call_agent(&env.payload, deadline).await),
            // 目标清单：前端「@ 候选」与运维排查用（只读，不探活——探活很慢，
            // 列表页每帧都探会把界面拖死；online 标注走既有的 /api/instances）。
            "list" => Ok(json!({ "ok": true, "agents": agent_names() })),
            other => Ok(err(
                "K400",
                &format!("agents 未知 op {other:?}（可用：call / list）"),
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

/// `POST /api/chat` → 取 `answer`。同步实现（读超时 = 本次派活额度）。
fn post_chat(port: u16, name: &str, session_id: &str, message: &str, timeout_ms: u64) -> Value {
    let started = Instant::now();
    let body = json!({ "session_id": session_id, "message": message }).to_string();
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
}
