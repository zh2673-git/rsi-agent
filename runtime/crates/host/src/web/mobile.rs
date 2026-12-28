//! 手机远程控制：桌面控制路由（`/api/mobile/server/*` 等）+ 窄路由独立监听器。
//! 窄监听器只服务手机白名单静态资源与鉴权后的 `/api/mobile/*` 业务接口，
//! 绝不暴露桌面配置/模型/实例接口，也不暴露 token 查询与开关机接口。

use super::{approvals, chat_core, ext_util, topics};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const DEFAULT_PORT: u16 = 8725;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
struct MobileConfig {
    enabled: bool,
    port: u16,
    bind_host: String,
    token: String,
    auto_start: bool,
}

struct RunningServer {
    port: u16,
    bind_host: String,
    stop_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

struct Shared {
    config: RwLock<MobileConfig>,
    server: Mutex<Option<RunningServer>>,
    last_bind_err: Mutex<Option<String>>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let cfg = load_config_from_disk();
        Shared {
            config: RwLock::new(cfg),
            server: Mutex::new(None),
            last_bind_err: Mutex::new(None),
        }
    })
}

fn config_path() -> std::path::PathBuf {
    ext_util::data_root().join("mobile-config.json")
}

fn persist_config(cfg: &MobileConfig) -> Result<(), String> {
    ext_util::write_json(
        &config_path(),
        &json!({
            "enabled": cfg.enabled,
            "port": cfg.port,
            "bind_host": cfg.bind_host,
            "token": cfg.token,
            "auto_start": cfg.auto_start,
        }),
    )
}

fn load_config_from_disk() -> MobileConfig {
    let v = ext_util::read_json(&config_path());
    let enabled = v.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let port = v
        .get("port")
        .and_then(Value::as_u64)
        .filter(|p| *p <= u16::MAX as u64)
        .map(|p| p as u16)
        .unwrap_or(DEFAULT_PORT);
    let bind_host = v
        .get("bind_host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0.0.0.0")
        .to_string();
    let token = v
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| s.len() >= 24)
        .map(str::to_string)
        .unwrap_or_else(|| ext_util::rand_hex(24));
    let auto_start = v.get("auto_start").and_then(Value::as_bool).unwrap_or(enabled);
    let cfg = MobileConfig { enabled, port, bind_host, token, auto_start };
    if v.is_null() || v.get("token").and_then(Value::as_str).map(|s| s.len() < 24).unwrap_or(true) {
        if let Err(e) = persist_config(&cfg) {
            tracing::warn!("mobile-config 初始化落盘失败: {e}");
        }
    }
    cfg
}

fn current_config() -> MobileConfig {
    shared().config.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn update_config(f: impl FnOnce(&mut MobileConfig)) -> MobileConfig {
    let mut guard = shared().config.write().unwrap_or_else(|e| e.into_inner());
    f(&mut guard);
    let cfg = guard.clone();
    drop(guard);
    if let Err(e) = persist_config(&cfg) {
        tracing::warn!("mobile-config 保存失败: {e}");
    }
    cfg
}

fn running_snapshot() -> Option<(u16, String)> {
    shared()
        .server
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|r| (r.port, r.bind_host.clone()))
}

fn status_json() -> Value {
    let cfg = current_config();
    let running = running_snapshot();
    let is_running = running.is_some();
    let port = running.as_ref().map(|r| r.0).unwrap_or(cfg.port);
    let bind_host = running.as_ref().map(|r| r.1.clone()).unwrap_or_else(|| cfg.bind_host.clone());
    let lan_ip = ext_util::lan_ipv4();
    let local_url = format!("http://127.0.0.1:{port}/m#token={}", cfg.token);
    let lan_url = format!("http://{lan_ip}:{port}/m#token={}", cfg.token);
    let mobile_url = if bind_host == "127.0.0.1" || bind_host == "localhost" {
        local_url.clone()
    } else {
        lan_url.clone()
    };
    let mut urls = Vec::new();
    if bind_host != "127.0.0.1" {
        urls.push(json!(lan_url));
    }
    if bind_host != "0.0.0.0" && bind_host != "127.0.0.1" && bind_host != "::" {
        let specific = format!("http://{bind_host}:{port}/m#token={}", cfg.token);
        if !urls.iter().any(|u| u.as_str() == Some(&specific)) {
            urls.push(json!(specific));
        }
    }
    let local_entry = json!(local_url);
    if !urls.iter().any(|u| u == &local_entry) {
        urls.push(local_entry);
    }
    let last_err = shared()
        .last_bind_err
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    json!({
        "ok": true,
        "enabled": cfg.enabled,
        "running": is_running,
        "port": port,
        "bind_host": bind_host,
        "lan_ip": lan_ip,
        "token": cfg.token,
        "urls": urls,
        "mobile_url": mobile_url,
        "local_url": local_url,
        "needs_you": approvals::needs_you_count(),
        "last_bind_error": last_err,
    })
}

async fn op_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

async fn stop_server_locked() {
    let old = shared().server.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(srv) = old {
        let _ = srv.stop_tx.send(true);
        let mut task = srv.task;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), &mut task).await;
    }
}

async fn start_server(kernel: &Arc<Kernel>, port: u16, bind_host: &str) -> Result<(), String> {
    let bind_host = bind_host.trim();
    if bind_host.parse::<IpAddr>().is_err() {
        return Err(format!("绑定地址非法: {bind_host}"));
    }
    let _guard = op_lock().await;
    let already_same = {
        let srv = shared().server.lock().unwrap_or_else(|e| e.into_inner());
        srv.as_ref().map(|r| r.port == port && r.bind_host == bind_host && port != 0).unwrap_or(false)
    };
    if already_same {
        update_config(|c| {
            c.enabled = true;
            c.auto_start = true;
            c.bind_host = bind_host.to_string();
            c.port = port;
        });
        return Ok(());
    }
    // 先尝试绑定新地址端口，失败不改动配置与旧监听器。
    let listener = TcpListener::bind((bind_host, port)).await.map_err(|e| {
        *shared().last_bind_err.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
        e.to_string()
    })?;
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    stop_server_locked().await;
    let (stop_tx, stop_rx) = watch::channel(false);
    let k = kernel.clone();
    let task = tokio::spawn(async move {
        narrow_server_loop(listener, k, stop_rx).await;
    });
    {
        let mut slot = shared().server.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(RunningServer {
            port: actual_port,
            bind_host: bind_host.to_string(),
            stop_tx,
            task,
        });
    }
    *shared().last_bind_err.lock().unwrap_or_else(|e| e.into_inner()) = None;
    update_config(|c| {
        c.enabled = true;
        c.auto_start = true;
        c.port = actual_port;
        c.bind_host = bind_host.to_string();
    });
    Ok(())
}

async fn stop_server() {
    let _guard = op_lock().await;
    stop_server_locked().await;
    update_config(|c| {
        c.enabled = false;
        c.auto_start = false;
    });
}

/// 桌面 Web 主监听器启动时调用：若上次保持开启则自动恢复窄监听器。
pub fn init_on_boot(kernel: Arc<Kernel>) {
    let cfg = load_config_from_disk();
    {
        let mut guard = shared().config.write().unwrap_or_else(|e| e.into_inner());
        *guard = cfg.clone();
    }
    if cfg.enabled && cfg.auto_start {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = start_server(&kernel, cfg.port, &cfg.bind_host).await {
                    tracing::warn!("手机窄监听器自动启动失败: {e}");
                }
            });
        }
    }
}

/// 桌面主监听器 `/api/mobile/*` 入口（extbridge 转发）。
pub async fn route(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    if route != "/api/mobile" && !route.starts_with("/api/mobile/") {
        return None;
    }
    match (method, route) {
        ("GET", "/api/mobile/status") => Some((200, status_json())),
        ("POST", "/api/mobile/server/start") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let cur = current_config();
            let port = req
                .get("port")
                .and_then(Value::as_u64)
                .filter(|p| *p <= u16::MAX as u64)
                .map(|p| p as u16)
                .unwrap_or(cur.port);
            let bind_host = req
                .get("bind_host")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&cur.bind_host)
                .to_string();
            match start_server(kernel, port, &bind_host).await {
                Ok(()) => Some((200, status_json())),
                Err(e) => Some((400, err_k400(format!("端口绑定失败: {e}")))),
            }
        }
        ("POST", "/api/mobile/server/stop") => {
            stop_server().await;
            Some((200, json!({"ok": true, "enabled": false, "running": false})))
        }
        ("POST", "/api/mobile/token/reset") => {
            update_config(|c| c.token = ext_util::rand_hex(24));
            Some((200, status_json()))
        }
        _ => Some(handle_mobile_api(kernel, method, route, query, body).await),
    }
}

fn err_k400(msg: impl Into<String>) -> Value {
    ext_util::err("K400", msg)
}

/// 窄监听器与桌面调试共用的业务端点（不含 token 读取、开关服务、重置 token）。
pub(crate) async fn handle_mobile_api(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> (u16, Value) {
    match (method, route) {
        ("GET", "/api/mobile/bootstrap") => bootstrap(kernel).await,
        ("GET", "/api/mobile/trace") => trace(kernel, query).await,
        ("POST", "/api/mobile/chat") => chat(kernel, body),
        ("POST", "/api/mobile/cancel") => cancel(kernel, body).await,
        ("POST", "/api/mobile/approve") => approve(kernel, body),
        _ => (404, ext_util::err("K404", "接口不存在")),
    }
}

fn approval_counts_by_session() -> HashMap<String, usize> {
    let mut m: HashMap<String, usize> = HashMap::new();
    for a in approvals::list(None) {
        if let Some(sid) = a.get("session_id").and_then(Value::as_str) {
            *m.entry(sid.to_string()).or_insert(0) += 1;
        }
    }
    m
}

async fn bootstrap(kernel: &Arc<Kernel>) -> (u16, Value) {
    let idx = ext_util::dispatch(kernel, "memory", json!({"op": "session.index"})).await;
    let meta_raw = ext_util::read_json(&ext_util::data_root().join("session-meta.json"));
    let meta_map = meta_raw.get("sessions").and_then(Value::as_object).cloned().unwrap_or_default();
    let all_ap = approvals::list(None);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for a in &all_ap {
        if let Some(s) = a.get("session_id").and_then(Value::as_str) {
            *counts.entry(s.to_string()).or_insert(0) += 1;
        }
    }
    let mut merged: HashMap<String, Value> = HashMap::new();
    if let Some(arr) = idx.get("sessions").and_then(Value::as_array) {
        for s in arr {
            let sid = match s.get("id").and_then(Value::as_str) {
                Some(v) if !v.is_empty() => v.to_string(),
                _ => continue,
            };
            let meta = meta_map.get(&sid).cloned().unwrap_or(Value::Null);
            let updated = s.get("updated_at").and_then(Value::as_u64).unwrap_or(0);
            let meta_updated = meta.get("updated_at").and_then(Value::as_u64).unwrap_or(0);
            merged.insert(sid.clone(), make_session_view(&sid, &s, &meta, updated.max(meta_updated), &counts));
        }
    }
    for (sid, meta) in &meta_map {
        if merged.contains_key(sid) || !ext_util::valid_session_id(sid) {
            continue;
        }
        let updated = meta.get("updated_at").or_else(|| meta.get("created_at")).and_then(Value::as_u64).unwrap_or(0);
        merged.insert(sid.clone(), make_session_view(sid, &Value::Null, meta, updated, &counts));
    }
    let mut sessions: Vec<Value> = merged.into_values().collect();
    sessions.sort_by(|a, b| {
        b.get("updated_at")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .cmp(&a.get("updated_at").and_then(Value::as_u64).unwrap_or(0))
    });

    let mut bots: Vec<Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(ext_util::data_root().join("bots")) {
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let b = ext_util::read_json(&dir.join("bot.json"));
            if !b.is_object() {
                continue;
            }
            let id = b
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| entry.file_name().to_str().map(str::to_string))
                .unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let name = b.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&id).to_string();
            let avatar = b.get("avatar").and_then(Value::as_str).unwrap_or("").to_string();
            let home_session = b.get("home_session").and_then(Value::as_str).unwrap_or("").to_string();
            let running = !home_session.is_empty() && topics::is_running(&home_session);
            let needs_you = counts.get(&home_session).copied().unwrap_or(0);
            bots.push(json!({
                "id": id, "name": name, "avatar": avatar, "home_session": home_session,
                "running": running, "needs_you": needs_you,
            }));
        }
    }
    bots.sort_by(|a, b| a.get("name").and_then(Value::as_str).unwrap_or("").cmp(b.get("name").and_then(Value::as_str).unwrap_or("")));
    let needs_you = approvals::needs_you_count();
    (
        200,
        json!({
            "ok": true,
            "workspace": ext_util::workspace().to_string_lossy(),
            "sessions": sessions,
            "bots": bots,
            "approvals": all_ap,
            "needs_you": needs_you,
        }),
    )
}

fn make_session_view(
    sid: &str,
    idx: &Value,
    meta: &Value,
    updated_at: u64,
    counts: &HashMap<String, usize>,
) -> Value {
    let bot_id = meta
        .get("bot_id")
        .and_then(Value::as_str)
        .or_else(|| idx.get("bot_id").and_then(Value::as_str))
        .unwrap_or("");
    let kind = meta
        .get("kind")
        .and_then(Value::as_str)
        .or_else(|| idx.get("kind").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| if bot_id.is_empty() { "chat".into() } else { "bot".into() });
    let title = meta
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| idx.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()))
        .unwrap_or(sid);
    let parent = meta.get("parent").cloned().unwrap_or(Value::Null);
    json!({
        "session_id": sid,
        "title": title,
        "updated_at": updated_at,
        "kind": kind,
        "bot_id": bot_id,
        "parent": parent,
        "running": topics::is_running(sid),
        "needs_you": counts.get(sid).copied().unwrap_or(0),
    })
}

async fn trace(kernel: &Arc<Kernel>, query: &str) -> (u16, Value) {
    let q = ext_util::parse_query(query);
    let sid = q.get("session").or_else(|| q.get("session_id")).map(String::as_str).unwrap_or("");
    if !ext_util::valid_session_id(sid) {
        return (400, err_k400("session_id 非法或缺失"));
    }
    let mut cursor = q.get("after").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let mut events: Vec<Value> = Vec::new();
    let mut next_cursor = cursor;
    for _ in 0..3 {
        if events.len() >= 1200 {
            break;
        }
        let resp = ext_util::dispatch(
            kernel,
            "memory",
            json!({"op": "trace.read", "session_id": sid, "after": cursor}),
        )
        .await;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let msg = resp
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("trace.read 失败");
            return (500, ext_util::err("K500", msg));
        }
        let batch = resp.get("events").and_then(Value::as_array).cloned().unwrap_or_default();
        let plugin_next = resp.get("next").and_then(Value::as_u64).unwrap_or(cursor + batch.len() as u64);
        if batch.is_empty() {
            next_cursor = plugin_next.max(cursor);
            cursor = next_cursor;
            break;
        }
        let base = cursor;
        let batch_len = batch.len();
        let mut took = 0usize;
        for (i, mut ev) in batch.into_iter().enumerate() {
            if events.len() >= 1200 {
                break;
            }
            if let Some(obj) = ev.as_object_mut() {
                obj.insert("cursor".to_string(), json!(base + i as u64 + 1));
            }
            events.push(ev);
            took += 1;
        }
        next_cursor = if took < batch_len {
            base + took as u64
        } else {
            plugin_next.max(base + took as u64)
        };
        if next_cursor <= cursor {
            break;
        }
        cursor = next_cursor;
    }
    (
        200,
        json!({
            "ok": true,
            "events": events,
            "next": next_cursor,
            "end_cursor": next_cursor,
            "running": topics::is_running(sid),
            "approvals": approvals::list(Some(sid)),
            "session": sid,
        }),
    )
}

fn chat(kernel: &Arc<Kernel>, body: &[u8]) -> (u16, Value) {
    let mut req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if !req.is_object() {
        req = json!({});
    }
    let message = req.get("message").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if message.is_empty() {
        return (400, err_k400("消息不能为空"));
    }
    let sid = req
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("m-{}", ext_util::rand_hex(4)));
    if !ext_util::valid_session_id(&sid) {
        return (400, err_k400("session_id 含非法字符"));
    }
    if topics::is_running(&sid) {
        return (409, ext_util::err("K409", "该会话正在回复中，可稍后再发或先停止"));
    }
    req["session_id"] = json!(sid);
    req["message"] = json!(message);
    let k = kernel.clone();
    tokio::spawn(async move {
        let _ = chat_core::execute_chat(&k, &req).await;
    });
    (202, json!({"ok": true, "accepted": true, "session_id": sid}))
}

async fn cancel(kernel: &Arc<Kernel>, body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim();
    if !ext_util::valid_session_id(sid) {
        return (400, err_k400("session_id 非法或缺失"));
    }
    let r = chat_core::cancel_session(kernel, sid).await;
    (200, json!({"ok": true, "session_id": sid, "result": r}))
}

fn approve(kernel: &Arc<Kernel>, body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let id = req.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if id.is_empty() {
        return (400, err_k400("缺少审批 id"));
    }
    let exists = approvals::list(None)
        .iter()
        .any(|a| a.get("id").and_then(Value::as_str) == Some(id.as_str()));
    if !exists {
        return (404, ext_util::err("K404", "审批项不存在或已处理"));
    }
    let pick_str = |k: &str| -> Option<String> {
        req.get(k).and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
    };
    let ans = pick_str("answer").or_else(|| pick_str("option")).or_else(|| pick_str("choice")).unwrap_or_default();
    let dismiss = req.get("dismiss").and_then(Value::as_bool) == Some(true);
    if ans.trim().is_empty() && !dismiss {
        return (400, err_k400("回复内容不能为空"));
    }
    let k = kernel.clone();
    tokio::spawn(async move {
        let _ = approvals::answer(&k, &id, &ans, dismiss).await;
    });
    (202, json!({"ok": true, "accepted": true}))
}

// ── 窄监听器：静态白名单与最小 HTTP/1.1 解析 ────────────────────────────────

/// 窄监听器静态资源纯函数白名单（绝不含桌面 HTML / 其他 vendor 脚本）。
fn mobile_static_name(path: &str) -> Option<&'static str> {
    match path {
        "/" | "/m" | "/mobile" | "/mobile.html" => Some("mobile.html"),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HttpHead {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    content_length: usize,
}

fn parse_http_head(raw: &[u8]) -> Result<HttpHead, (u16, String)> {
    let text = std::str::from_utf8(raw).map_err(|_| (400, "请求头不是合法 UTF-8".to_string()))?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("");
    let proto = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() || !proto.starts_with("HTTP/1.") || parts.next().is_some() {
        return Err((400, "非法请求行".to_string()));
    }
    if !target.starts_with('/') {
        return Err((400, "仅支持 origin-form 路径".to_string()));
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err((400, "不支持折叠请求头".to_string()));
        }
        let (k, v) = line.split_once(':').ok_or_else(|| (400, "非法请求头".to_string()))?;
        let kl = k.trim().to_ascii_lowercase();
        let val = v.trim().to_string();
        if kl == "content-length" {
            let n = val.parse::<usize>().map_err(|_| (400, "非法 content-length".to_string()))?;
            if let Some(prev) = content_length {
                if prev != n {
                    return Err((400, "content-length 冲突".to_string()));
                }
            }
            content_length = Some(n);
        }
        headers.push((kl, val));
    }
    Ok(HttpHead {
        method,
        path,
        query,
        headers,
        content_length: content_length.unwrap_or(0),
    })
}

fn token_candidates<'a>(headers: &'a [(String, String)]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization") {
            let t = v.trim();
            if t.len() >= 7 && t[..7].eq_ignore_ascii_case("bearer ") {
                let tok = t[7..].trim();
                if !tok.is_empty() {
                    out.push(tok);
                }
            }
        } else if k.eq_ignore_ascii_case("x-mobile-token") {
            let tok = v.trim();
            if !tok.is_empty() {
                out.push(tok);
            }
        }
    }
    out
}

fn token_matches(headers: &[(String, String)], expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let exp = expected.as_bytes();
    token_candidates(headers).into_iter().any(|tok| {
        let b = tok.as_bytes();
        if b.len() != exp.len() {
            return false;
        }
        // 逐字节常量时间累加比较，避免提前退出。
        let mut diff = 0u8;
        for (x, y) in b.iter().zip(exp.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    })
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

async fn write_raw_response(stream: &mut TcpStream, code: u16, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: {content_type}\r\ncache-control: no-store\r\nx-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        code,
        status_reason(code),
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
}

async fn write_json_response(stream: &mut TcpStream, code: u16, v: Value) {
    let bytes = serde_json::to_vec(&v).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    write_raw_response(stream, code, "application/json; charset=utf-8", &bytes).await;
}

fn is_mobile_api_path(route: &str) -> bool {
    route == "/api/mobile" || route.starts_with("/api/mobile/")
}

async fn narrow_server_loop(listener: TcpListener, kernel: Arc<Kernel>, mut stop_rx: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            acc = listener.accept() => {
                match acc {
                    Ok((stream, _)) => {
                        let k = kernel.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_narrow_conn(stream, k).await {
                                tracing::debug!("手机窄监听器连接结束: {e}");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::debug!("手机窄监听器 accept 失败: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_narrow_conn(mut stream: TcpStream, kernel: Arc<Kernel>) -> Result<(), String> {
    use tokio::time::Duration;
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            write_json_response(&mut stream, 431, err_k400("请求头过大")).await;
            return Ok(());
        }
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut tmp))
            .await
            .map_err(|_| "读请求头超时".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = match parse_http_head(&buf[..head_end]) {
        Ok(h) => h,
        Err((code, msg)) => {
            write_json_response(&mut stream, code, err_k400(msg)).await;
            return Ok(());
        }
    };
    if head.content_length > MAX_BODY_BYTES {
        write_json_response(&mut stream, 413, ext_util::err("K413", "请求体超过 2MB 上限")).await;
        return Ok(());
    }
    let mut body: Vec<u8> = buf[head_end + 4..].to_vec();
    if body.len() > head.content_length {
        body.truncate(head.content_length);
    }
    while body.len() < head.content_length {
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut tmp))
            .await
            .map_err(|_| "读请求体超时".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }

    // 1) 无鉴权白名单静态外壳（仅 GET）。
    if head.method == "GET" {
        if head.path == "/favicon.ico" {
            write_raw_response(&mut stream, 204, "image/x-icon", &[]).await;
            return Ok(());
        }
        if let Some(name) = mobile_static_name(&head.path) {
            match super::read_static_bytes(name) {
                Some((ct, bytes)) => write_raw_response(&mut stream, 200, ct, &bytes).await,
                None => write_json_response(&mut stream, 404, ext_util::err("K404", "静态资源不存在")).await,
            }
            return Ok(());
        }
    }

    // 2) 仅放行 `/api/mobile/*` 且必须 token 匹配；其他路径（含 `/api/config` 等）一律 404。
    if is_mobile_api_path(&head.path) {
        let cfg = current_config();
        if !token_matches(&head.headers, &cfg.token) {
            write_json_response(
                &mut stream,
                401,
                ext_util::err("K401", "token 无效或已重置，请重新扫码配对"),
            )
            .await;
            return Ok(());
        }
        let (code, v) = handle_mobile_api(&kernel, &head.method, &head.path, &head.query, &body).await;
        write_json_response(&mut stream, code, v).await;
        return Ok(());
    }
    write_json_response(&mut stream, 404, ext_util::err("K404", "路径不存在")).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_static_allowlist_is_strict() {
        assert_eq!(mobile_static_name("/"), Some("mobile.html"));
        assert_eq!(mobile_static_name("/m"), Some("mobile.html"));
        assert_eq!(mobile_static_name("/mobile"), Some("mobile.html"));
        assert_eq!(mobile_static_name("/mobile.html"), Some("mobile.html"));
        for bad in [
            "/vendor/app-mobile.js",
            "/vendor/app-mobile.css",
            "/index.html",
            "/style.css",
            "/app.js",
            "/api/config",
            "/api/models",
            "/api/instances",
            "/api/mobile",
            "/api/mobile/status",
            "/vendor/app-core.js",
            "/vendor/app-settings.js",
            "/vendor/app-mobile-hub.js",
            "/vendor/app-mobile-hub.css",
            "/vendor/../mobile.html",
        ] {
            assert_eq!(mobile_static_name(bad), None, "{bad} 不应在窄静态白名单");
        }
    }

    #[test]
    fn head_parse_and_token_extraction() {
        let raw = b"POST /api/mobile/chat?session=m%2D123 HTTP/1.1\r\nHost: 192.168.1.2:8725\r\nAuthorization: Bearer abcdef012345\r\nContent-Length: 2\r\n\r\n{}";
        let h = parse_http_head(raw).expect("合法请求头");
        assert_eq!(h.method, "POST");
        assert_eq!(h.path, "/api/mobile/chat");
        assert_eq!(h.content_length, 2);
        assert_eq!(ext_util::parse_query(&h.query).get("session").map(String::as_str), Some("m-123"));
        assert!(token_matches(&h.headers, "abcdef012345"));
        assert!(!token_matches(&h.headers, "wrong-token"));

        let raw2 = b"GET /api/mobile/bootstrap HTTP/1.1\r\nX-Mobile-Token: tok999\r\n\r\n";
        let h2 = parse_http_head(raw2).unwrap();
        assert!(token_matches(&h2.headers, "tok999"));
        // 两个 token 头只要任一匹配即可。
        let multi = vec![
            ("authorization".to_string(), "Bearer bad".to_string()),
            ("x-mobile-token".to_string(), "good".to_string()),
        ];
        assert!(token_matches(&multi, "good"));
        assert!(!token_matches(&multi, ""));
    }

    #[test]
    fn rejects_bad_request_line_and_conflicting_length() {
        assert!(parse_http_head(b"GET http://evil/x HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_http_head(b"GET /m HTTP/1.1\r\nContent-Length: abc\r\n\r\n").is_err());
        assert!(parse_http_head(b"POST /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n").is_err());
        assert!(is_mobile_api_path("/api/mobile/chat"));
        assert!(!is_mobile_api_path("/api/mobilex"));
        assert!(!is_mobile_api_path("/api/config"));
    }

    #[test]
    fn percent_decode_and_session_id_guard() {
        let q = ext_util::parse_query("session=m-abc&after=42&msg=%E4%BD%A0%E5%A5%BD");
        assert_eq!(q.get("msg").map(String::as_str), Some("你好"));
        assert!(ext_util::valid_session_id("m-1234abcd"));
        assert!(!ext_util::valid_session_id("../evil"));
        assert!(!ext_util::valid_session_id("a/b"));
    }
}
