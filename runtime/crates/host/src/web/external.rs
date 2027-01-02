//! 外部 IDE / CLI 接入：Claude Code（stream-json）、Codex（exec --json）、
//! ACP stdio JSON-RPC 2.0（Gemini / OpenCode / Qwen / 自定义 ACP）与自定义命令包装。
//! 会话落在 rsi-agent 原生聊天界面（trace + SSE），权限请求进入统一审批中心。

use super::ext_util::{
    command_path, data_root, dispatch, err, kill_pid_tree, now_ms, rand_hex, read_json, trace_append,
    valid_session_id, write_json,
};
use super::rpc_stdio::RpcClient;
use super::{approvals, ext_util, topics};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;

const DEFAULT_TIMEOUT_SECS: u64 = 900;
const PRESET_CACHE_MS: u64 = 30_000;

// ── 全局运行状态 ─────────────────────────────────────────────────────────────

fn active_set() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ActiveGuard(String);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut s) = active_set().lock() {
            s.remove(&self.0);
        }
        topics::mark_running(&self.0, false);
    }
}

fn running_pids() -> &'static Mutex<HashMap<String, u32>> {
    static M: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

struct PidGuard(String);
impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Ok(mut m) = running_pids().lock() {
            m.remove(&self.0);
        }
    }
}

fn cancel_flags() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static M: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

struct AcpSession {
    client: RpcClient,
    acp_session_id: String,
    bin: String,
    args: Vec<String>,
    cwd: String,
}

fn acp_pool() -> &'static tokio::sync::Mutex<HashMap<String, Arc<AcpSession>>> {
    static P: OnceLock<tokio::sync::Mutex<HashMap<String, Arc<AcpSession>>>> = OnceLock::new();
    P.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

async fn drop_pool_client(sid: &str, kill: bool) {
    let old = { acp_pool().lock().await.remove(sid) };
    if let Some(entry) = old {
        if kill {
            entry.client.kill().await;
        }
    }
}

// ── 注册表持久化（同步文件读写 + std Mutex，锁内无 await）────────────────────

fn reg_mutex() -> &'static Mutex<()> {
    static M: OnceLock<Mutex<()>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(()))
}

fn registry_path() -> PathBuf {
    data_root().join("external-sessions.json")
}

fn reg_all_inner() -> Map<String, Value> {
    let v = read_json(&registry_path());
    v.get("sessions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn reg_write_inner(map: &Map<String, Value>) -> Result<(), String> {
    write_json(&registry_path(), &json!({"sessions": map}))
}

fn reg_get(sid: &str) -> Option<Value> {
    let _g = reg_mutex().lock().unwrap_or_else(|e| e.into_inner());
    reg_all_inner().get(sid).cloned()
}

fn reg_list() -> Vec<Value> {
    let _g = reg_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<Value> = reg_all_inner().into_values().collect();
    out.sort_by_key(|v| std::cmp::Reverse(v.get("updated_at").and_then(Value::as_u64).unwrap_or(0)));
    out
}

fn reg_insert(rec: Value) -> Result<(), String> {
    let _g = reg_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = reg_all_inner();
    let sid = rec.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
    if sid.is_empty() {
        return Err("session_id 为空".into());
    }
    map.insert(sid, rec);
    reg_write_inner(&map)
}

fn reg_patch(sid: &str, patch: &Value) -> Result<Option<Value>, String> {
    let _g = reg_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = reg_all_inner();
    let Some(entry) = map.get_mut(sid) else { return Ok(None) };
    if let (Some(em), Some(pm)) = (entry.as_object_mut(), patch.as_object()) {
        for (k, v) in pm {
            em.insert(k.clone(), v.clone());
        }
        em.insert("updated_at".into(), json!(now_ms()));
    }
    let updated = entry.clone();
    reg_write_inner(&map)?;
    Ok(Some(updated))
}

fn reg_remove(sid: &str) -> Option<Value> {
    let _g = reg_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = reg_all_inner();
    let removed = map.remove(sid);
    if removed.is_some() {
        let _ = reg_write_inner(&map);
    }
    removed
}

// ── 预设与二进制探测 ─────────────────────────────────────────────────────────

struct PresetSpec {
    id: &'static str,
    name: &'static str,
    mode: &'static str,
    bin: &'static str,
    default_args: &'static [&'static str],
    proto: &'static str,
    description: &'static str,
    install_hint: &'static str,
}

fn preset_specs() -> Vec<PresetSpec> {
    vec![
        PresetSpec {
            id: "claude",
            name: "Claude Code",
            mode: "claude",
            bin: "claude",
            default_args: &[],
            proto: "stream-json",
            description: "Claude Code headless stream-json（-p --output-format stream-json --verbose），支持 --resume 多轮。",
            install_hint: "npm i -g @anthropic-ai/claude-code",
        },
        PresetSpec {
            id: "codex",
            name: "Codex CLI",
            mode: "codex",
            bin: "codex",
            default_args: &[],
            proto: "exec --json",
            description: "OpenAI Codex CLI：codex exec --json，后续轮使用 codex exec resume。",
            install_hint: "npm i -g @openai/codex",
        },
        PresetSpec {
            id: "gemini",
            name: "Gemini CLI",
            mode: "acp",
            bin: "gemini",
            default_args: &["--acp"],
            proto: "ACP",
            description: "Gemini CLI 标准 ACP（--acp，兼容旧版 --experimental-acp）；工具权限弹窗统一进入审批中心。",
            install_hint: "npm i -g @google/gemini-cli",
        },
        PresetSpec {
            id: "opencode",
            name: "OpenCode",
            mode: "acp",
            bin: "opencode",
            default_args: &["acp"],
            proto: "ACP",
            description: "OpenCode ACP 模式（opencode acp）；长驻 stdio 进程，权限请求逐项确认。",
            install_hint: "npm i -g opencode-ai",
        },
        PresetSpec {
            id: "qwen",
            name: "Qwen Code",
            mode: "acp",
            bin: "qwen",
            default_args: &["--acp"],
            proto: "ACP",
            description: "Qwen Code ACP 模式（qwen --acp）；标准 ACP 会话与权限审批。",
            install_hint: "npm i -g @qwen-code/qwen-code",
        },
        PresetSpec {
            id: "acp-custom",
            name: "自定义 ACP",
            mode: "acp",
            bin: "",
            default_args: &[],
            proto: "ACP",
            description: "任意支持 ACP（JSON-RPC 2.0 stdio）的自定义 CLI：填可执行文件与启动参数。",
            install_hint: "填写本机 ACP CLI 路径（绝对路径或 PATH 中的命令名）",
        },
        PresetSpec {
            id: "plain-custom",
            name: "自定义命令包装",
            mode: "plain",
            bin: "",
            default_args: &[],
            proto: "自定义",
            description: "包装任意一次性命令：prompt 追加为最后参数或写入 stdin，stdout 作为回答。",
            install_hint: "填写任意可执行命令路径或脚本",
        },
    ]
}

fn find_spec(preset_id: &str) -> Option<PresetSpec> {
    preset_specs().into_iter().find(|s| s.id == preset_id)
}

async fn find_bin_quick(bin: &str) -> Option<String> {
    if bin.is_empty() {
        return None;
    }
    if bin.contains('/') || bin.contains('\\') {
        let p = Path::new(bin);
        return if p.is_file() {
            Some(bin.to_string())
        } else {
            None
        };
    }
    match tokio::time::timeout(Duration::from_secs(4), command_path(bin)).await {
        Ok(Some(v)) => Some(v),
        // PATH 里没有 → 问组件中心（装的 CLI 落 %LOCALAPPDATA%/rsi-agent/components，
        // 不进 PATH，否则要考虑用户环境变量与卸载残留两笔账）。
        _ => crate::web::components::resolve_binary(bin),
    }
}

async fn detect_presets(force: bool) -> Vec<Value> {
    static CACHE: OnceLock<tokio::sync::Mutex<Option<(u64, Vec<Value>)>>> = OnceLock::new();
    let cell = CACHE.get_or_init(|| tokio::sync::Mutex::new(None));
    {
        let guard = cell.lock().await;
        if !force {
            if let Some((ts, list)) = guard.as_ref() {
                if now_ms().saturating_sub(*ts) < PRESET_CACHE_MS {
                    return list.clone();
                }
            }
        }
    }
    let specs = preset_specs();
    let bins: Vec<String> = specs
        .iter()
        .map(|s| if s.bin.is_empty() { String::new() } else { s.bin.to_string() })
        .collect();
    // 并发检测所有非空默认 bin，单个 4s 超时，总体最多几秒。
    let lookups: Vec<_> = bins
        .iter()
        .map(|b| async move {
            if b.is_empty() {
                None
            } else {
                find_bin_quick(b).await
            }
        })
        .collect();
    let paths = futures::future::join_all(lookups).await;
    let mut out = Vec::with_capacity(specs.len());
    for (s, bp) in specs.iter().zip(paths.into_iter()) {
        let available = bp.is_some();
        let perm_modes: Vec<&str> = if s.mode == "claude" {
            vec!["default", "acceptEdits", "plan", "bypassPermissions"]
        } else {
            vec![]
        };
        out.push(json!({
            "id": s.id,
            "name": s.name,
            "mode": s.mode,
            "bin": s.bin,
            "default_args": s.default_args,
            "proto": s.proto,
            "available": available,
            "bin_path": bp,
            "description": s.description,
            "install_hint": s.install_hint,
            "permission_modes": perm_modes,
        }));
    }
    *cell.lock().await = Some((now_ms(), out.clone()));
    out
}

async fn resolve_program(bin: &str) -> String {
    if bin.contains('/') || bin.contains('\\') {
        return bin.to_string();
    }
    find_bin_quick(bin).await.unwrap_or_else(|| bin.to_string())
}

// ── 通用小工具 ───────────────────────────────────────────────────────────────

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.clone()),
                other if !other.is_null() => Some(other.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => vec![],
    }
}

fn env_pairs(v: &Value) -> Vec<(String, String)> {
    v.get("env")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, val)| match val {
                    Value::String(s) => Some((k.clone(), s.clone())),
                    other if !other.is_null() => Some((k.clone(), other.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn trunc_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

fn tail_chars(s: &str, max: usize) -> String {
    let cnt = s.chars().count();
    if cnt <= max {
        s.to_string()
    } else {
        s.chars().skip(cnt - max).collect()
    }
}

/// 把任意 content（字符串 / text block 数组 / 其他 JSON）转成可读字符串并截断。
fn stringify_content(v: &Value, max_chars: usize) -> String {
    let raw = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for item in arr {
                match item {
                    Value::String(s) => parts.push(s.clone()),
                    Value::Object(_) => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            parts.push(t.to_string());
                        } else if let Some(inner) = item.get("content") {
                            parts.push(stringify_content(inner, max_chars));
                        } else {
                            parts.push(item.to_string());
                        }
                    }
                    other => parts.push(other.to_string()),
                }
            }
            parts.join("\n")
        }
        Value::Object(_) => {
            if let Some(t) = v.get("text").and_then(Value::as_str) {
                t.to_string()
            } else if let Some(inner) = v.get("content") {
                stringify_content(inner, max_chars)
            } else {
                v.to_string()
            }
        }
        other => other.to_string(),
    };
    trunc_chars(&raw, max_chars)
}

fn normalize_cwd(raw: Option<&str>) -> Result<String, String> {
    let base = ext_util::workspace();
    let p = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let pb = PathBuf::from(s);
            if pb.is_absolute() { pb } else { base.join(pb) }
        }
        None => base,
    };
    if !p.is_dir() {
        return Err(format!("工作目录不存在或不是目录: {}", p.display()));
    }
    Ok(p.to_string_lossy().into_owned())
}

fn id_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn rpc_error_text(v: &Value) -> String {
    if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
        let code = v.pointer("/error/code").map(|c| c.to_string()).unwrap_or_default();
        let data = v.pointer("/error/data").map(|d| {
            let s = d.to_string();
            if s.len() > 300 { s.chars().take(300).collect() } else { s }
        });
        return format!(
            "{msg}{}{}",
            if code.is_empty() { String::new() } else { format!(" (code {code})") },
            data.map(|d| format!(" {d}")).unwrap_or_default()
        );
    }
    v.to_string().chars().take(500).collect()
}

// ── Claude stream-json NDJSON 解析（纯函数，便于单测）────────────────────────

#[derive(Default)]
struct ClaudeState {
    cli_session_id: Option<String>,
    texts: Vec<String>,
    seen_text: HashSet<String>,
    seen_tools: HashSet<String>,
    tool_names: HashMap<String, String>,
    tool_starts: HashMap<String, u64>,
    final_result: Option<String>,
    is_error: bool,
    round: u64,
}

impl ClaudeState {
    fn new() -> Self {
        Self { round: 1, ..Default::default() }
    }

    fn answer(&self) -> String {
        if let Some(r) = self.final_result.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            return r.to_string();
        }
        self.texts.join("\n\n").trim().to_string()
    }
}

fn parse_claude_line(line: &str, st: &mut ClaudeState) -> Vec<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else { return vec![] };
    match v.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => {
            if let Some(sid) = v.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                st.cli_session_id = Some(sid.to_string());
            }
            vec![]
        }
        "assistant" => {
            st.round += 1;
            let msg_id = v.pointer("/message/id").and_then(Value::as_str).unwrap_or("");
            let mut out = Vec::new();
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                                let key = format!("{msg_id}|{t}");
                                if st.seen_text.insert(key) {
                                    st.texts.push(t.to_string());
                                }
                            }
                        }
                        "tool_use" => {
                            let id = b
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("cl-{}", rand_hex(5)));
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                            if st.seen_tools.insert(id.clone()) {
                                let args = match b.get("input") {
                                    Some(inp) if inp.is_object() => inp.clone(),
                                    Some(other) if !other.is_null() => json!({"input": other}),
                                    _ => json!({}),
                                };
                                st.tool_names.insert(id.clone(), name.clone());
                                st.tool_starts.insert(id.clone(), now_ms());
                                out.push(json!({
                                    "type": "tool_call", "id": id, "round": st.round, "name": name, "args": args,
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
            out
        }
        "user" => {
            let mut out = Vec::new();
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let tid = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
                    if tid.is_empty() {
                        continue;
                    }
                    let is_err = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    let content_str = b.get("content").map(|c| stringify_content(c, 4000)).unwrap_or_default();
                    let ms = st
                        .tool_starts
                        .get(&tid)
                        .map(|t0| now_ms().saturating_sub(*t0))
                        .unwrap_or(0);
                    let name = st.tool_names.get(&tid).cloned().unwrap_or_default();
                    out.push(json!({
                        "type": "tool_result",
                        "id": tid,
                        "round": st.round.max(1),
                        "name": name,
                        "ok": !is_err,
                        "result_truncated": content_str,
                        "ms": ms,
                    }));
                }
            }
            out
        }
        "result" => {
            if let Some(sid) = v.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                st.cli_session_id = Some(sid.to_string());
            }
            if let Some(r) = v.get("result").and_then(Value::as_str) {
                st.final_result = Some(r.to_string());
            }
            st.is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            vec![]
        }
        _ => vec![],
    }
}

// ── Codex exec --json 事件映射（纯函数，便于单测）───────────────────────────

#[derive(Default)]
struct CodexState {
    cli_session_id: Option<String>,
    texts: Vec<String>,
    seen_msg_items: HashSet<String>,
    reasoning: String,
    seen_calls: HashSet<String>,
    seen_results: HashSet<String>,
    tool_names: HashMap<String, String>,
    tool_starts: HashMap<String, u64>,
    seq: u64,
    round: u64,
}

impl CodexState {
    fn new() -> Self {
        Self { round: 1, ..Default::default() }
    }

    fn answer(&self) -> String {
        self.texts.join("\n\n").trim().to_string()
    }
}

fn parse_codex_line(line: &str, st: &mut CodexState) -> Vec<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return vec![];
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else { return vec![] };
    match v.get("type").and_then(Value::as_str).unwrap_or("") {
        "thread.started" => {
            if let Some(tid) = v.get("thread_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                st.cli_session_id = Some(tid.to_string());
            }
            vec![]
        }
        "item.started" | "item.completed" => {
            let is_start = v.get("type").and_then(Value::as_str) == Some("item.started");
            let Some(item) = v.get("item") else { return vec![] };
            let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
            st.seq += 1;
            let item_id = item
                .get("id")
                .map(id_to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("cx-item-{}", st.seq));
            let mut out = Vec::new();
            match itype {
                "agent_message" => {
                    if !is_start {
                        if let Some(t) = item.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                            if st.seen_msg_items.insert(item_id) {
                                st.texts.push(t.to_string());
                            }
                        }
                    }
                }
                "reasoning" => {
                    if !is_start {
                        if let Some(t) = item.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            if !st.reasoning.is_empty() {
                                st.reasoning.push('\n');
                            }
                            st.reasoning.push_str(t);
                        }
                    }
                }
                "command_execution" => {
                    let cmd = item.get("command").map(|c| stringify_content(c, 2000)).unwrap_or_default();
                    if is_start {
                        if st.seen_calls.insert(item_id.clone()) {
                            st.tool_names.insert(item_id.clone(), "shell".into());
                            st.tool_starts.insert(item_id.clone(), now_ms());
                            out.push(json!({
                                "type": "tool_call", "id": item_id, "round": st.round,
                                "name": "shell", "args": {"command": cmd},
                            }));
                        }
                    } else {
                        if st.seen_calls.insert(item_id.clone()) {
                            st.tool_starts.entry(item_id.clone()).or_insert_with(now_ms);
                            out.push(json!({
                                "type": "tool_call", "id": item_id, "round": st.round,
                                "name": "shell", "args": {"command": cmd},
                            }));
                        }
                        if st.seen_results.insert(item_id.clone()) {
                            let exit_code = item.get("exit_code").and_then(Value::as_i64);
                            let ok = exit_code.map(|c| c == 0).unwrap_or_else(|| {
                                item.get("status").and_then(Value::as_str) != Some("failed")
                            });
                            let result = stringify_content(item.get("aggregated_output").unwrap_or(&Value::Null), 4000);
                            let ms = st.tool_starts.get(&item_id).map(|t| now_ms().saturating_sub(*t)).unwrap_or(0);
                            out.push(json!({
                                "type": "tool_result", "id": item_id, "round": st.round,
                                "name": "shell", "ok": ok, "result_truncated": result, "ms": ms,
                            }));
                        }
                    }
                }
                _ => {
                    let name = item
                        .get("tool")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("name").and_then(Value::as_str))
                        .unwrap_or(itype);
                    if is_start {
                        if st.seen_calls.insert(item_id.clone()) {
                            st.tool_names.insert(item_id.clone(), name.to_string());
                            st.tool_starts.insert(item_id.clone(), now_ms());
                            out.push(json!({
                                "type": "tool_call", "id": item_id, "round": st.round,
                                "name": name, "args": item,
                            }));
                        }
                    } else {
                        if st.seen_calls.insert(item_id.clone()) {
                            st.tool_starts.entry(item_id.clone()).or_insert_with(now_ms);
                            out.push(json!({
                                "type": "tool_call", "id": item_id, "round": st.round,
                                "name": name, "args": item,
                            }));
                        }
                        if st.seen_results.insert(item_id.clone()) {
                            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                            let ok = status != "failed" && item.get("exit_code").and_then(Value::as_i64).map(|c| c != 0).unwrap_or(false) == false;
                            let summary = item
                                .get("aggregated_output")
                                .or_else(|| item.get("rawOutput"))
                                .or_else(|| item.get("text"))
                                .map(|c| stringify_content(c, 4000))
                                .unwrap_or_else(|| trunc_chars(&item.to_string(), 1500));
                            let ms = st.tool_starts.get(&item_id).map(|t| now_ms().saturating_sub(*t)).unwrap_or(0);
                            out.push(json!({
                                "type": "tool_result", "id": item_id, "round": st.round,
                                "name": name, "ok": ok, "result_truncated": summary, "ms": ms,
                            }));
                        }
                    }
                }
            }
            out
        }
        "turn.failed" | "error" => {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.get("message"))
                .map(|m| stringify_content(m, 1000))
                .unwrap_or_else(|| trunc_chars(&v.to_string(), 500));
            vec![json!({"type": "error", "where": "external", "message": format!("Codex 事件错误: {msg}")})]
        }
        _ => vec![],
    }
}

// ── ACP session/update 与权限映射（纯函数，便于单测）────────────────────────

#[derive(Default)]
struct AcpTraceState {
    seen_calls: HashSet<String>,
    finished: HashSet<String>,
    tool_starts: HashMap<String, u64>,
}

fn acp_update_to_trace(update: &Value, round: u64, st: &mut AcpTraceState) -> (String, String, Vec<Value>) {
    let mut text_delta = String::new();
    let mut thought_delta = String::new();
    let mut events = Vec::new();
    let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
    match kind {
        "agent_message_chunk" => {
            if let Some(t) = update.pointer("/content/text").and_then(Value::as_str) {
                text_delta.push_str(t);
            }
        }
        "agent_thought_chunk" => {
            if let Some(t) = update.pointer("/content/text").and_then(Value::as_str) {
                thought_delta.push_str(t);
            }
        }
        "tool_call" => {
            let id = update.get("toolCallId").map(id_to_string).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("acp-{}", rand_hex(4)));
            if st.seen_calls.insert(id.clone()) {
                let name = update
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| update.get("kind").and_then(Value::as_str).filter(|s| !s.is_empty()))
                    .unwrap_or("tool")
                    .to_string();
                let args = match update.get("rawInput") {
                    Some(raw) if raw.is_object() => raw.clone(),
                    _ => json!({}),
                };
                st.tool_starts.insert(id.clone(), now_ms());
                events.push(json!({
                    "type": "tool_call", "id": id, "round": round.max(1), "name": name, "args": args,
                }));
            }
        }
        "tool_call_update" => {
            let id = update.get("toolCallId").map(id_to_string).filter(|s| !s.is_empty()).unwrap_or_default();
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            let terminal = matches!(status, "completed" | "failed" | "cancelled");
            if !id.is_empty() && terminal && st.finished.insert(id.clone()) {
                let content_text = update
                    .get("content")
                    .filter(|c| c.is_array() && !c.as_array().map(|a| a.is_empty()).unwrap_or(true))
                    .map(|c| stringify_content(c, 4000));
                let raw_text = update
                    .get("rawOutput")
                    .filter(|r| !r.is_null())
                    .map(|r| stringify_content(r, 4000));
                let result = content_text
                    .or(raw_text)
                    .unwrap_or_else(|| if status.is_empty() { "done".into() } else { status.to_string() });
                let ms = st.tool_starts.get(&id).map(|t0| now_ms().saturating_sub(*t0)).unwrap_or(0);
                events.push(json!({
                    "type": "tool_result",
                    "id": id,
                    "round": round.max(1),
                    "name": update.get("title").and_then(Value::as_str).unwrap_or(""),
                    "ok": status != "failed",
                    "result_truncated": result,
                    "ms": ms,
                }));
            }
        }
        _ => {}
    }
    (text_delta, thought_delta, events)
}

/// 返回 (权限摘要标题片段, 映射后的 options 数组)。
fn acp_permission_view(params: &Value) -> (String, Value) {
    let tool_title = params
        .pointer("/toolCall/title")
        .or_else(|| params.pointer("/toolCall/kind"))
        .or_else(|| params.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("工具操作");
    let mut opts = Vec::new();
    if let Some(arr) = params.get("options").and_then(Value::as_array) {
        for o in arr {
            let Some(idv) = o.get("optionId").or_else(|| o.get("id")) else { continue };
            let id = id_to_string(idv);
            if id.is_empty() {
                continue;
            }
            let label = o
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| o.get("kind").and_then(Value::as_str).filter(|s| !s.is_empty()))
                .unwrap_or(&id)
                .to_string();
            let mut item = json!({"id": id, "label": label});
            if let Some(kind) = o.get("kind").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                item["kind"] = json!(kind);
            }
            opts.push(item);
        }
    }
    (tool_title.to_string(), Value::Array(opts))
}

fn is_auth_error_text(msg: &str) -> bool {
    let l = msg.to_ascii_lowercase();
    l.contains("auth") || l.contains("unauthorized") || l.contains("401") || l.contains("login")
}

fn auth_guidance(bin: &str, raw_err: &str) -> String {
    format!(
        "外部 ACP CLI 需要认证：{raw_err}\n请先在本机终端运行 `{bin}` 完成交互登录（或设置对应 API Key / 环境变量，可在会话 env 中配置）；若 CLI 支持 ACP 认证方法且返回了 authMethods，也可在会话配置中指定 auth_method_id 后重试。"
    )
}

// ── 子进程 headless 通用读取循环 ─────────────────────────────────────────────

struct HeadlessRunResult {
    exit_code: Option<i32>,
    success: bool,
    cancelled: bool,
    timed_out: bool,
    stderr_tail: String,
    spawn_error: Option<String>,
}

struct StderrLinesGuard;

fn spawn_stderr_reader(stderr: tokio::process::ChildStderr, buf: Arc<Mutex<Vec<String>>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
            if g.len() >= 200 {
                g.remove(0);
            }
            g.push(line.chars().take(2000).collect());
        }
    })
}

async fn run_headless<F>(
    kernel: &Kernel,
    sid: &str,
    program: &str,
    args: &[String],
    cwd: &str,
    envs: &[(String, String)],
    write_stdin: bool,
    stdin_data: &str,
    timeout_secs: u64,
    cancel: &Arc<AtomicBool>,
    mut on_line: F,
) -> HeadlessRunResult
where
    F: FnMut(&str) -> Vec<Value>,
{
    let _ = &StderrLinesGuard;
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(if write_stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    if !cwd.is_empty() {
        cmd.current_dir(cwd);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HeadlessRunResult {
                exit_code: None,
                success: false,
                cancelled: false,
                timed_out: false,
                stderr_tail: String::new(),
                spawn_error: Some(format!("无法启动外部进程 {program}: {e}（请确认 bin 路径正确或已在 PATH 中）")),
            };
        }
    };
    let pid = child.id();
    if let Some(p) = pid {
        running_pids().lock().unwrap_or_else(|e| e.into_inner()).insert(sid.to_string(), p);
    }
    let _pid_guard = PidGuard(sid.to_string());

    let stderr_buf: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut err_task = child.stderr.take().map(|s| spawn_stderr_reader(s, stderr_buf.clone()));

    if write_stdin {
        if let Some(mut sin) = child.stdin.take() {
            let data = stdin_data.as_bytes().to_vec();
            let _ = sin.write_all(&data).await;
            let _ = sin.flush().await;
            drop(sin);
        }
    }

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(5));
    let mut cancelled = false;
    let mut timed_out = false;
    let mut reader = child.stdout.take().map(|o| BufReader::new(o).lines());

    loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            if let Some(p) = pid {
                kill_pid_tree(p).await;
            }
            let _ = child.start_kill();
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            if let Some(p) = pid {
                kill_pid_tree(p).await;
            }
            let _ = child.start_kill();
            break;
        }
        let Some(lines) = reader.as_mut() else { break };
        match tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if line.trim().is_empty() {
                    continue;
                }
                let events = on_line(&line);
                if !events.is_empty() {
                    if let Err(e) = trace_append(kernel, sid, Value::Array(events)).await {
                        tracing::warn!(session = %sid, "external trace_append 失败: {e}");
                    }
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) => break,
            Err(_) => continue, // 3s 节拍：回到循环顶部检查取消与 deadline
        }
    }

    let status = match tokio::time::timeout(Duration::from_secs(8), child.wait()).await {
        Ok(Ok(st)) => Some(st),
        _ => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            None
        }
    };

    if let Some(mut h) = err_task.take() {
        if tokio::time::timeout(Duration::from_millis(800), &mut h).await.is_err() {
            h.abort();
        }
    }
    let stderr_all = stderr_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .join("\n");
    let exit_code = status.and_then(|s| s.code());
    let success = !cancelled && !timed_out && status.map(|s| s.success()).unwrap_or(false);

    HeadlessRunResult {
        exit_code,
        success,
        cancelled,
        timed_out,
        stderr_tail: tail_chars(&stderr_all, 2000),
        spawn_error: None,
    }
}

// ── 每轮结果与统一收口 ───────────────────────────────────────────────────────

struct TurnOutcome {
    ok: bool,
    answer: String,
    reasoning: String,
    code: &'static str,
    message: String,
    turn_status: Option<&'static str>, // "cancelled" | "unknown"
}

impl TurnOutcome {
    fn ok(answer: String, reasoning: String) -> Self {
        Self { ok: true, answer, reasoning, code: "", message: String::new(), turn_status: None }
    }
    fn fail(code: &'static str, msg: impl Into<String>, partial: String) -> Self {
        Self { ok: false, answer: partial, reasoning: String::new(), code, message: msg.into(), turn_status: None }
    }
    fn cancelled(partial: String) -> Self {
        Self {
            ok: false,
            answer: partial,
            reasoning: String::new(),
            code: "K499",
            message: "已取消".into(),
            turn_status: Some("cancelled"),
        }
    }
    fn timeout_unknown(partial: String) -> Self {
        let msg = "已超时并终止外部进程，外部任务最终状态未知，未自动重发 prompt";
        Self {
            ok: false,
            answer: partial,
            reasoning: String::new(),
            code: "K504",
            message: msg.into(),
            turn_status: Some("unknown"),
        }
    }
}

/// 组 `claude -p` 的 argv（**不含 prompt** —— prompt 走 stdin）。
///
/// 2027-01-02 的 K500 根因：`claude.cmd` 是 npm 的批处理 shim，Rust std 在 Windows 上
/// spawn `.cmd/.bat` 时会检查每个参数，含 `\r`/`\n` 直接 `InvalidInput`
/// ("batch file arguments are invalid")。最小复现（.scratch/repro.rs）：
/// ascii 过、`line1\nline2` / `line1\r\nline2` 报错、中文/引号/&/%/空格 都过。
/// 所以把 prompt 从 argv 里拿掉，交给 `run_headless(..., write_stdin=true, prompt)` 的 stdin。
fn claude_argv(cli_sid: &str, model: &str, permission_mode: &str, extra_args: Vec<String>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
    ];
    if !cli_sid.trim().is_empty() {
        args.push("--resume".into());
        args.push(cli_sid.trim().to_string());
    }
    let model = model.trim();
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.to_string());
    }
    let perm = permission_mode.trim();
    if !perm.is_empty() {
        args.push("--permission-mode".into());
        args.push(perm.to_string());
    }
    args.extend(extra_args);
    args
}

async fn run_claude_turn(
    kernel: &Arc<Kernel>,
    sid: &str,
    rec: &Value,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
    timeout_secs: u64,
) -> TurnOutcome {
    let cli_sid = str_of(rec, "cli_session_id").to_string();
    // 2027-01-02 修：prompt 必须走 stdin，不能进 argv。
    // 原因：Windows 上 resolve_program("claude") 解析到 npm shim `claude.cmd`（批处理），
    // Rust std 对 `.cmd/.bat` 的 argv 做安全检查：任一参数含 \r 或 \n 就直接
    // Err(InvalidInput) 报 "batch file arguments are invalid"，进程根本没起来（K500）。
    // 而派单 message 经调度台拼接（原 message + 回执要求模板）后必带换行。
    // `claude -p`（--print）在没有位置参数时从 stdin 读 prompt，故把 prompt 放 stdin。
    let args: Vec<String> = claude_argv(&cli_sid, str_of(rec, "model"), str_of(rec, "permission_mode"), str_list(rec.get("extra_args")));

    let bin_cfg = str_of(rec, "bin");
    let program = resolve_program(if bin_cfg.is_empty() { "claude" } else { bin_cfg }).await;
    // P1-2：注册表里 env 的密钥是 `****`+尾 4 位的掩码；起子进程前从 config.json
    // 现读真值补回（落盘始终是掩码，源码里也没有 key 常量）。
    let envs = hydrate_secrets(env_pairs(rec), gateway_live_key().as_str());
    let cwd = str_of(rec, "cwd");
    let mut st = ClaudeState::new();
    let mut saved_cli = cli_sid;
    let mut emitted_err: Vec<String> = Vec::new();

    let res = run_headless(
        kernel,
        sid,
        &program,
        &args,
        cwd,
        &envs,
        true,
        prompt,
        timeout_secs,
        cancel,
        |line| {
            // 非 JSON 行作为诊断保留，避免直接丢弃 CLI 的报错说明。
            if serde_json::from_str::<Value>(line.trim()).is_err() {
                emitted_err.push(line.trim().to_string());
            }
            let evs = parse_claude_line(line, &mut st);
            if let Some(ref cs) = st.cli_session_id {
                if cs != &saved_cli {
                    saved_cli = cs.clone();
                    let _ = reg_patch(sid, &json!({"cli_session_id": cs}));
                }
            }
            evs
        },
    )
    .await;

    let answer = st.answer();
    if res.cancelled {
        return TurnOutcome::cancelled(answer);
    }
    if res.timed_out {
        let _ = reg_patch(sid, &json!({"needs_resume": true}));
        return TurnOutcome::timeout_unknown(answer);
    }
    if let Some(se) = res.spawn_error {
        return TurnOutcome::fail("K500", se, answer);
    }
    let stderr_extra = if res.stderr_tail.is_empty() { emitted_err.join("\n") } else { format!("{}\n{}", res.stderr_tail, emitted_err.join("\n")) };
    if st.is_error {
        let msg = if !answer.is_empty() {
            format!("Claude 返回错误（is_error=true）:\n{}", trunc_chars(&answer, 1500))
        } else {
            format!("Claude 执行报错:\n{}", tail_chars(&stderr_extra, 2000))
        };
        return TurnOutcome::fail("K500", msg, answer);
    }
    if !res.success {
        let detail = tail_chars(&stderr_extra, 2000);
        let msg = format!(
            "Claude Code 退出码非 0（code={:?}）{}{}",
            res.exit_code,
            if detail.trim().is_empty() { String::new() } else { format!("\n{detail}") },
            ""
        );
        return TurnOutcome::fail("K500", msg, answer);
    }
    if answer.is_empty() {
        return TurnOutcome::fail("K500", format!("Claude 未返回文本结果。stderr: {}", tail_chars(&stderr_extra, 800)), String::new());
    }
    TurnOutcome::ok(answer, String::new())
}

async fn run_codex_turn(
    kernel: &Arc<Kernel>,
    sid: &str,
    rec: &Value,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
    timeout_secs: u64,
) -> TurnOutcome {
    let cli_sid = str_of(rec, "cli_session_id").trim().to_string();
    let model = str_of(rec, "model").trim().to_string();
    let cwd = str_of(rec, "cwd").to_string();
    let mut args: Vec<String>;
    if cli_sid.is_empty() {
        args = vec![
            "exec".into(),
            "--json".into(),
            "--skip-git-repo-check".into(),
            "-C".into(),
            cwd.clone(),
        ];
        if !model.is_empty() {
            args.push("-m".into());
            args.push(model);
        }
        args.extend(str_list(rec.get("extra_args")));
        args.push(prompt.to_string());
    } else {
        args = vec!["exec".into(), "resume".into(), cli_sid.clone(), "--json".into()];
        if !model.is_empty() {
            args.push("-m".into());
            args.push(model);
        }
        args.extend(str_list(rec.get("extra_args")));
        args.push(prompt.to_string());
    }

    let bin_cfg = str_of(rec, "bin");
    let program = resolve_program(if bin_cfg.is_empty() { "codex" } else { bin_cfg }).await;
    let envs = env_pairs(rec);
    let mut st = CodexState::new();
    let mut saved_cli = cli_sid;

    let res = run_headless(
        kernel,
        sid,
        &program,
        &args,
        &cwd,
        &envs,
        false,
        "",
        timeout_secs,
        cancel,
        |line| {
            let mut evs = parse_codex_line(line, &mut st);
            // error 事件已直接写 trace，避免重复。
            evs.retain(|e| e.get("type").and_then(Value::as_str) != Some("error"));
            if let Some(ref cs) = st.cli_session_id {
                if cs != &saved_cli {
                    saved_cli = cs.clone();
                    let _ = reg_patch(sid, &json!({"cli_session_id": cs}));
                }
            }
            evs
        },
    )
    .await;

    let answer = st.answer();
    let reasoning = st.reasoning.clone();
    if res.cancelled {
        return TurnOutcome::cancelled(answer);
    }
    if res.timed_out {
        let _ = reg_patch(sid, &json!({"needs_resume": true}));
        return TurnOutcome::timeout_unknown(answer);
    }
    if let Some(se) = res.spawn_error {
        return TurnOutcome::fail("K500", se, answer);
    }
    if !res.success {
        let tail = tail_chars(&res.stderr_tail, 2000);
        let msg = format!(
            "Codex CLI 退出码非 0（code={:?}）{}{}",
            res.exit_code,
            if tail.trim().is_empty() { String::new() } else { format!("\n{tail}") },
            if answer.is_empty() { "" } else { "\n（已保留部分输出）" }
        );
        return TurnOutcome { reasoning, ..TurnOutcome::fail("K500", msg, answer) };
    }
    let final_answer = if answer.is_empty() { "(Codex 已完成，未输出文本)".to_string() } else { answer };
    TurnOutcome { ok: true, answer: final_answer, reasoning, code: "", message: String::new(), turn_status: None }
}

async fn run_plain_turn(
    kernel: &Arc<Kernel>,
    sid: &str,
    rec: &Value,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
    timeout_secs: u64,
) -> TurnOutcome {
    let mut args = str_list(rec.get("args"));
    args.extend(str_list(rec.get("extra_args")));
    let stdin_prompt = rec.get("stdin_prompt").and_then(Value::as_bool).unwrap_or(false);
    if !stdin_prompt {
        args.push(prompt.to_string());
    }
    let bin_cfg = str_of(rec, "bin");
    let program = resolve_program(bin_cfg).await;
    let envs = env_pairs(rec);
    let cwd = str_of(rec, "cwd");
    let mut out_lines: Vec<String> = Vec::new();

    let res = run_headless(
        kernel,
        sid,
        &program,
        &args,
        cwd,
        &envs,
        stdin_prompt,
        prompt,
        timeout_secs,
        cancel,
        |line| {
            out_lines.push(line.to_string());
            vec![]
        },
    )
    .await;

    let answer = out_lines.join("\n").trim().to_string();
    if res.cancelled {
        return TurnOutcome::cancelled(answer);
    }
    if res.timed_out {
        let _ = reg_patch(sid, &json!({"needs_resume": true}));
        return TurnOutcome::timeout_unknown(answer);
    }
    if let Some(se) = res.spawn_error {
        return TurnOutcome::fail("K500", se, answer);
    }
    if !res.success {
        let tail = tail_chars(&res.stderr_tail, 2000);
        let msg = format!(
            "命令退出码非 0（code={:?}）{}",
            res.exit_code,
            if tail.trim().is_empty() { String::new() } else { format!("\n{tail}") }
        );
        return TurnOutcome::fail("K500", msg, answer);
    }
    let final_answer = if answer.is_empty() {
        if !res.stderr_tail.trim().is_empty() { res.stderr_tail.clone() } else { "(命令执行完成，无 stdout 输出)".to_string() }
    } else {
        answer
    };
    TurnOutcome::ok(final_answer, String::new())
}

// ── ACP 握手与运行一轮 ───────────────────────────────────────────────────────

fn extract_auth_methods(v: &Value) -> Vec<Value> {
    for cand in [
        v.pointer("/result/authMethods"),
        v.pointer("/error/data/authMethods"),
        v.pointer("/error/authMethods"),
        v.get("authMethods"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(arr) = cand.as_array() {
            return arr.clone();
        }
    }
    vec![]
}

async fn acp_do_initialize(client: &RpcClient) -> Result<Value, String> {
    let v = client
        .request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            }),
            Duration::from_secs(30),
        )
        .await
        .map_err(|e| e.to_string())?;
    if v.get("error").map_or(false, |e| !e.is_null()) {
        Err(rpc_error_text(&v))
    } else {
        Ok(v)
    }
}

async fn try_acp_authenticate(client: &RpcClient, rec: &Value, auth_methods: &[Value], raw_err: &str) -> Result<(), String> {
    let method_id = str_of(rec, "auth_method_id").trim();
    if method_id.is_empty() {
        return Err(auth_guidance(str_of(rec, "bin"), raw_err));
    }
    if !auth_methods.is_empty() {
        let exists = auth_methods.iter().any(|m| m.get("id").and_then(Value::as_str) == Some(method_id));
        if !exists {
            return Err(format!(
                "会话指定的 auth_method_id={method_id} 不在 CLI 返回的 authMethods 列表中（{}）",
                auth_methods.iter().filter_map(|m| m.get("id").and_then(Value::as_str)).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    let v = client
        .request("session/authenticate", json!({"methodId": method_id}), Duration::from_secs(60))
        .await
        .map_err(|e| format!("session/authenticate 调用失败: {e}"))?;
    if v.get("error").map_or(false, |e| !e.is_null()) {
        return Err(format!("session/authenticate 认证失败: {}", rpc_error_text(&v)));
    }
    Ok(())
}

async fn ensure_acp_client(sid: &str, rec: &Value) -> Result<Arc<AcpSession>, String> {
    let bin_cfg = {
        let b = str_of(rec, "bin");
        if b.is_empty() { "gemini" } else { b }
    };
    let cwd = str_of(rec, "cwd").to_string();
    let base_args = str_list(rec.get("args"));
    let extra = str_list(rec.get("extra_args"));
    let envs = env_pairs(rec);

    let mut want_args = base_args.clone();
    if want_args.is_empty() {
        if let Some(spec) = find_spec(str_of(rec, "preset_id")) {
            want_args = spec.default_args.iter().map(|s| s.to_string()).collect();
        }
    }
    let mut spawn_args = want_args.clone();
    spawn_args.extend(extra.clone());

    // 复用池内长驻进程（参数与工作目录未变且进程仍存活时）。
    let existing = { acp_pool().lock().await.get(sid).cloned() };
    if let Some(entry) = existing {
        if !entry.client.is_dead() && entry.bin == bin_cfg && entry.args == want_args && entry.cwd == cwd {
            return Ok(entry);
        }
        drop_pool_client(sid, true).await;
    }

    let program = resolve_program(bin_cfg).await;
    let cwd_path = PathBuf::from(&cwd);
    let mut used_fallback = false;
    let mut current_args = spawn_args.clone();

    let mut client = RpcClient::spawn(&program, &current_args, Some(&cwd_path), &envs)
        .await
        .map_err(|e| format!("启动 ACP 进程失败: {e}。bin={program} args={current_args:?}"))?;

    let init_outcome = match acp_do_initialize(&client).await {
        Ok(v) => Ok(v),
        Err(e1) => {
            // Gemini 兼容重试：仅 initialize 握手阶段尝试 --experimental-acp，绝不重发 prompt。
            if current_args.iter().any(|a| a == "--acp")
                && (e1.to_ascii_lowercase().contains("unknown") || e1.to_ascii_lowercase().contains("flag") || e1.contains("参数") || e1.contains("启动"))
            {
                client.kill().await;
                let alt_args: Vec<String> = current_args
                    .iter()
                    .map(|a| if a == "--acp" { "--experimental-acp".to_string() } else { a.clone() })
                    .collect();
                match RpcClient::spawn(&program, &alt_args, Some(&cwd_path), &envs).await {
                    Ok(c2) => {
                        client = c2;
                        current_args = alt_args;
                        used_fallback = true;
                        acp_do_initialize(&client).await.map_err(|e2| format!("{e1}；兼容参数 --experimental-acp 重试仍失败: {e2}"))
                    }
                    Err(se) => Err(format!("{e1}；重试启动 --experimental-acp 失败: {se}")),
                }
            } else {
                Err(e1)
            }
        }
    };

    let init_v = match init_outcome {
        Ok(v) => v,
        Err(e) => {
            client.kill().await;
            if is_auth_error_text(&e) {
                return Err(auth_guidance(bin_cfg, &e));
            }
            return Err(format!("ACP initialize 失败: {e}"));
        }
    };
    let _ = (used_fallback, current_args);
    let auth_methods = extract_auth_methods(&init_v);
    let _ = auth_methods.len();

    // 建立 ACP 会话：优先尝试 session/resume（若已有 acp_session_id），失败回落 session/new（均在发 prompt 前）。
    let mut acp_sid = str_of(rec, "acp_session_id").to_string();
    let mut resumed = false;
    if !acp_sid.is_empty() {
        let rv = client
            .request(
                "session/resume",
                json!({"sessionId": acp_sid, "cwd": cwd, "mcpServers": []}),
                Duration::from_secs(30),
            )
            .await;
        match rv {
            Ok(v) if v.get("error").map_or(true, Value::is_null) => {
                if let Some(rs) = v.pointer("/result/sessionId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    acp_sid = rs.to_string();
                }
                resumed = true;
            }
            _ => {}
        }
    }

    if !resumed {
        let do_new = || async {
            client
                .request("session/new", json!({"cwd": cwd, "mcpServers": []}), Duration::from_secs(60))
                .await
        };
        let mut new_res = do_new().await;
        let mut need_auth_err: Option<String> = None;
        match &new_res {
            Ok(v) if v.get("error").map_or(false, |e| !e.is_null()) => {
                let msg = rpc_error_text(v);
                let am = extract_auth_methods(v);
                let am_all = if am.is_empty() { auth_methods.clone() } else { am };
                if is_auth_error_text(&msg) {
                    match try_acp_authenticate(&client, rec, &am_all, &msg).await {
                        Ok(()) => {
                            new_res = do_new().await;
                        }
                        Err(ae) => {
                            need_auth_err = Some(ae);
                        }
                    }
                } else {
                    need_auth_err = Some(format!("ACP session/new 失败: {msg}"));
                }
            }
            Ok(_) => {}
            Err(e) => {
                need_auth_err = Some(format!("ACP session/new 调用失败: {e}"));
            }
        }
        if let Some(msg) = need_auth_err {
            client.kill().await;
            return Err(msg);
        }
        match &new_res {
            Ok(v) if !v.get("error").map_or(false, |e| !e.is_null()) => {
                acp_sid = v.pointer("/result/sessionId").and_then(Value::as_str).unwrap_or("").to_string();
            }
            _ => {
                client.kill().await;
                return Err("ACP session/new 未返回 sessionId".into());
            }
        }
    }

    if acp_sid.is_empty() {
        client.kill().await;
        return Err("ACP 会话未获得 sessionId".into());
    }
    let _ = reg_patch(sid, &json!({"acp_session_id": acp_sid}));

    let entry = Arc::new(AcpSession { client, acp_session_id: acp_sid, bin: bin_cfg.to_string(), args: want_args, cwd });
    acp_pool().lock().await.insert(sid.to_string(), entry.clone());
    Ok(entry)
}

async fn run_acp_turn(
    kernel: &Arc<Kernel>,
    sid: &str,
    rec: &Value,
    prompt: &str,
    cancel: &Arc<AtomicBool>,
    timeout_secs: u64,
) -> TurnOutcome {
    // 首次建立（initialize/session/new）也受取消标志监督。
    let acp_res = tokio::select! {
        r = ensure_acp_client(sid, rec) => r,
        _ = async {
            while !cancel.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        } => {
            drop_pool_client(sid, true).await;
            return TurnOutcome::cancelled(String::new());
        }
    };
    let acp = match acp_res {
        Ok(a) => a,
        Err(e) => {
            let _ = reg_patch(sid, &json!({"needs_resume": true}));
            return TurnOutcome::fail("K500", e, String::new());
        }
    };

    let mut rx = acp.client.subscribe();
    let prompt_params = json!({
        "sessionId": acp.acp_session_id,
        "prompt": [{"type": "text", "text": prompt}],
    });
    let prompt_fut = acp.client.request(
        "session/prompt",
        prompt_params,
        Duration::from_secs(timeout_secs.saturating_add(30).max(60)),
    );
    tokio::pin!(prompt_fut);
    let deadline_fut = tokio::time::sleep(Duration::from_secs(timeout_secs.max(5)));
    tokio::pin!(deadline_fut);
    let mut cancel_iv = tokio::time::interval(Duration::from_millis(300));
    cancel_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let display_name = find_spec(str_of(rec, "preset_id")).map(|s| s.name.to_string()).unwrap_or_else(|| str_of(rec, "bin").to_string());
    let mut answer = String::new();
    let mut reasoning = String::new();
    let mut stderr_buf = String::new();
    let mut tstate = AcpTraceState::default();
    let mut perm_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    enum LoopEnd {
        Response(Value),
        RpcErr(String),
        Timeout,
        Cancelled,
        Exited,
    }

    let end = loop {
        tokio::select! {
            res = &mut prompt_fut => {
                break match res {
                    Ok(v) => LoopEnd::Response(v),
                    Err(e) => LoopEnd::RpcErr(e),
                };
            }
            _ = &mut deadline_fut => break LoopEnd::Timeout,
            _ = cancel_iv.tick() => {
                if cancel.load(Ordering::SeqCst) {
                    let _ = acp.client.notify("session/cancel", json!({"sessionId": acp.acp_session_id})).await;
                    // 给对端最多 3s 优雅结束当前 prompt，随后强制终止并标记 needs_resume。
                    let _ = tokio::time::timeout(Duration::from_secs(3), &mut prompt_fut).await;
                    break LoopEnd::Cancelled;
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(frame) => {
                        match frame.get("_rpc").and_then(Value::as_str).unwrap_or("") {
                            "notify" => {
                                if frame.get("method").and_then(Value::as_str) == Some("session/update") {
                                    let update = frame.pointer("/params/update").cloned().unwrap_or(Value::Null);
                                    let (td, thd, events) = acp_update_to_trace(&update, 1, &mut tstate);
                                    answer.push_str(&td);
                                    reasoning.push_str(&thd);
                                    if !events.is_empty() {
                                        let _ = trace_append(kernel, sid, Value::Array(events)).await;
                                    }
                                }
                            }
                            "server_request" => {
                                let req_id = frame.get("id").cloned().unwrap_or(Value::Null);
                                let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
                                let params = frame.get("params").cloned().unwrap_or(json!({}));
                                if method == "session/request_permission" {
                                    let (tool_title, opts_json) = acp_permission_view(&params);
                                    let title = format!("{display_name} 请求执行权限：{tool_title}");
                                    let (tx1, rx1) = tokio::sync::oneshot::channel::<String>();
                                    approvals::create_interactive(sid, "permission", &title, params.clone(), opts_json, tx1);
                                    let c = acp.client.clone();
                                    let task = tokio::spawn(async move {
                                        let ans = tokio::time::timeout(Duration::from_secs(300), rx1).await;
                                        match ans {
                                            Ok(Ok(opt)) if opt != "__cancel__" => {
                                                let _ = c.respond(&req_id, json!({"outcome": {"outcome": "selected", "optionId": opt}})).await;
                                            }
                                            _ => {
                                                let _ = c.respond(&req_id, json!({"outcome": {"outcome": "cancelled"}})).await;
                                            }
                                        }
                                    });
                                    perm_tasks.push(task);
                                } else {
                                    let _ = acp.client.respond_error(&req_id, -32601, "method not supported by rsi-agent client").await;
                                }
                            }
                            "stderr" => {
                                if let Some(t) = frame.get("text").and_then(Value::as_str) {
                                    stderr_buf.push_str(t);
                                    stderr_buf.push('\n');
                                    if stderr_buf.len() > 8000 {
                                        stderr_buf = tail_chars(&stderr_buf, 6000);
                                    }
                                }
                            }
                            "exit" => break LoopEnd::Exited,
                            _ => {}
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break LoopEnd::Exited,
                }
            }
        }
    };

    for t in perm_tasks {
        t.abort();
    }
    approvals::cancel_for_session(sid);

    match end {
        LoopEnd::Timeout => {
            acp.client.kill().await;
            drop_pool_client(sid, false).await;
            let _ = reg_patch(sid, &json!({"needs_resume": true}));
            TurnOutcome::timeout_unknown(answer)
        }
        LoopEnd::Cancelled => {
            acp.client.kill().await;
            drop_pool_client(sid, false).await;
            let _ = reg_patch(sid, &json!({"needs_resume": true}));
            TurnOutcome::cancelled(answer)
        }
        LoopEnd::Exited => {
            drop_pool_client(sid, true).await;
            let _ = reg_patch(sid, &json!({"needs_resume": true}));
            let tail = tail_chars(&stderr_buf, 1500);
            let msg = format!("ACP 子进程意外退出或管道关闭。{}", if tail.is_empty() { String::new() } else { format!("\nstderr:\n{tail}") });
            TurnOutcome { reasoning, ..TurnOutcome::fail("K500", msg, answer) }
        }
        LoopEnd::RpcErr(e) => {
            let dead = acp.client.is_dead();
            if dead {
                drop_pool_client(sid, false).await;
            }
            let _ = reg_patch(sid, &json!({"needs_resume": true}));
            TurnOutcome { reasoning, ..TurnOutcome::fail("K500", format!("ACP session/prompt 调用失败: {e}"), answer) }
        }
        LoopEnd::Response(v) => {
            if acp.client.is_dead() {
                drop_pool_client(sid, false).await;
            }
            if v.get("error").map_or(false, |e| !e.is_null()) {
                let msg = rpc_error_text(&v);
                let msg = if is_auth_error_text(&msg) { auth_guidance(str_of(rec, "bin"), &msg) } else { msg };
                return TurnOutcome { reasoning, ..TurnOutcome::fail("K500", format!("ACP prompt 返回错误: {msg}"), answer) };
            }
            let stop_reason = v.pointer("/result/stopReason").and_then(Value::as_str).unwrap_or("");
            if stop_reason == "cancelled" {
                return TurnOutcome::cancelled(answer);
            }
            let _ = stop_reason;
            if answer.trim().is_empty() && reasoning.trim().is_empty() {
                TurnOutcome {
                    reasoning,
                    ..TurnOutcome::ok("(外部 CLI 已完成本轮，未返回文本内容)".to_string(), String::new())
                }
            } else {
                TurnOutcome::ok(answer, reasoning)
            }
        }
    }
}

// ── P0-5：轮次前后文件快照（消黑箱最小版）──────────────────────────────────

const SNAP_MAX_ENTRIES: usize = 8000;
const SNAP_MAX_DEPTH: usize = 6;

fn snap_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | "target" | ".rsi" | "dist" | "build" | "__pycache__" | ".venv" | "venv"
    )
}

fn snap_walk(root: &Path, dir: &Path, depth: usize, out: &mut HashMap<String, (u64, u64)>) {
    if depth > SNAP_MAX_DEPTH || out.len() >= SNAP_MAX_ENTRIES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if out.len() >= SNAP_MAX_ENTRIES {
            return;
        }
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(md) = e.metadata() else { continue };
        if md.is_dir() {
            if snap_skip_dir(&name) {
                continue;
            }
            snap_walk(root, &p, depth + 1, out);
        } else if md.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            out.insert(rel, (mtime, md.len()));
        }
    }
}

/// 目录文件清单快照：相对路径 → (mtime_ms, size)。读不到目录 → 空表。
fn snapshot_dir(root: &Path) -> HashMap<String, (u64, u64)> {
    let mut out = HashMap::new();
    if root.is_dir() {
        snap_walk(root, root, 0, &mut out);
    }
    out
}

/// 差异 → `(path, op)`：新增 = `write`，其余变化 = `edit`。
/// 同一文件只出一条（幂等的落点：一轮一文件一条 `file_change`），按路径排序稳定输出。
fn diff_snapshots(
    before: &HashMap<String, (u64, u64)>,
    after: &HashMap<String, (u64, u64)>,
) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for (p, meta) in after {
        match before.get(p) {
            None => out.push((p.clone(), "write")),
            Some(old) if old != meta => out.push((p.clone(), "edit")),
            _ => {}
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 把轮次前后的快照差异写成 `file_change` 事件（一轮一文件一条，幂等的落点）。
fn file_change_events(before: &HashMap<String, (u64, u64)>, root: &Path) -> Vec<Value> {
    diff_snapshots(before, &snapshot_dir(root))
        .into_iter()
        .map(|(p, op)| json!({"type": "file_change", "path": p, "op": op}))
        .collect()
}

// ── chat_external / cancel_external ─────────────────────────────────────────

pub async fn chat_external(kernel: &Arc<Kernel>, req: &Value) -> Value {
    let sid = req
        .get("session_id")
        .and_then(Value::as_str)
        .or_else(|| req.get("session").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    if !valid_session_id(&sid) || !sid.starts_with("ext-") {
        return err("K400", "session_id 缺失或不是合法的外部会话 ID（ext- 前缀）");
    }

    // 同 session 并发闸：ACTIVE 判断必须在写 user trace 之前。
    {
        let mut act = active_set().lock().unwrap_or_else(|e| e.into_inner());
        if !act.insert(sid.clone()) {
            return err("K409", "该外部会话正在执行中");
        }
    }
    let _active_guard = ActiveGuard(sid.clone());
    topics::mark_running(&sid, true);

    let mut rec = match reg_get(&sid) {
        Some(r) => r,
        None => {
            if req.get("preset_id").and_then(Value::as_str).map_or(false, |s| !s.trim().is_empty()) {
                match build_session_record(req, Some(&sid)) {
                    Ok(r) => {
                        if let Err(e) = reg_insert(r.clone()) {
                            return err("K500", format!("写入外部会话注册表失败: {e}"));
                        }
                        let _ = topics::record_session(
                            &sid,
                            &json!({"title": str_of(&r, "title"), "kind": "ext", "origin": str_of(&r, "preset_id")}),
                        );
                        r
                    }
                    Err(msg) => return err("K400", msg),
                }
            } else {
                return err("K404", format!("外部会话不存在: {sid}"));
            }
        }
    };

    let user_text = req
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| req.get("user_text").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    if user_text.trim().is_empty() {
        return err("K400", "message 不能为空");
    }

    let timeout_secs = rec.get("timeout_secs").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_SECS).max(5);

    // 新取消标志（清掉上一轮残留的 cancel 状态与陈旧权限项）。
    let cancel_flag = Arc::new(AtomicBool::new(false));
    cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(sid.clone(), cancel_flag.clone());
    approvals::cancel_for_session(&sid);

    // 1) user trace + memory 工作集 append
    if let Err(e) = trace_append(kernel, &sid, json!([{"type": "user", "text": user_text}])).await {
        tracing::warn!(session = %sid, "external user trace 写入失败: {e}");
    }
    let _ = dispatch(
        kernel,
        "memory",
        json!({"op": "append", "session_id": sid, "messages": [{"role": "user", "content": user_text}]}),
    )
    .await;

    rec = reg_patch(&sid, &json!({"status": "running", "last_error": ""}))
        .ok()
        .flatten()
        .unwrap_or(rec);

    // P0-5（消黑箱最小版）：轮次前对 `rec.cwd` 做文件清单快照，轮次后做差。
    let snap_root = PathBuf::from(str_of(&rec, "cwd"));
    let snap_before = snapshot_dir(&snap_root);

    let started = Instant::now();
    let mode = str_of(&rec, "mode").to_string();
    let mut outcome = match mode.as_str() {
        "claude" => run_claude_turn(kernel, &sid, &rec, &user_text, &cancel_flag, timeout_secs).await,
        "codex" => run_codex_turn(kernel, &sid, &rec, &user_text, &cancel_flag, timeout_secs).await,
        "acp" => run_acp_turn(kernel, &sid, &rec, &user_text, &cancel_flag, timeout_secs).await,
        "plain" => run_plain_turn(kernel, &sid, &rec, &user_text, &cancel_flag, timeout_secs).await,
        other => TurnOutcome::fail("K400", format!("未知的外部会话执行模式: {other}"), String::new()),
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;

    // 若外部子进程结束时取消标志也被置位（竞态），优先视为取消。
    if outcome.ok && cancel_flag.load(Ordering::SeqCst) {
        outcome = TurnOutcome::cancelled(outcome.answer);
    }

    let mut resp = Map::new();
    resp.insert("session_id".into(), json!(sid));
    resp.insert("external".into(), json!(true));

    if outcome.ok {
        let answer = if outcome.answer.trim().is_empty() {
            "(外部 CLI 已完成本轮，未返回文本内容)".to_string()
        } else {
            outcome.answer.clone()
        };
        let mut ev = json!({"type": "assistant", "answer": answer, "elapsed_ms": elapsed_ms});
        if !outcome.reasoning.trim().is_empty() {
            ev["reasoning"] = json!(outcome.reasoning);
        }
        // P0-5：assistant 事件之后紧跟本轮的 `file_change` 事件（同一批写入）。
        let mut batch: Vec<Value> = vec![ev];
        batch.extend(file_change_events(&snap_before, &snap_root));
        let _ = trace_append(kernel, &sid, Value::Array(batch)).await;
        let _ = dispatch(
            kernel,
            "memory",
            json!({"op": "append", "session_id": sid, "messages": [{"role": "assistant", "content": answer}]}),
        )
        .await;
        let _ = reg_patch(&sid, &json!({"status": "ok", "last_error": "", "needs_resume": false}));
        resp.insert("ok".into(), json!(true));
        resp.insert("answer".into(), json!(answer));
        if !str_of(&rec, "cli_session_id").is_empty() {
            resp.insert("cli_session_id".into(), json!(str_of(&rec, "cli_session_id")));
        }
        return Value::Object(resp);
    }

    // 失败 / 取消 / 超时：保证 trace 里有 error 或部分结果 assistant，并补齐工作集。
    let msg = outcome.message.clone();
    let mut trace_events: Vec<Value> = Vec::new();
    if !outcome.answer.trim().is_empty() {
        trace_events.push(json!({"type": "assistant", "answer": outcome.answer, "elapsed_ms": elapsed_ms}));
    }
    trace_events.extend(file_change_events(&snap_before, &snap_root));
    trace_events.push(json!({"type": "error", "where": "external", "message": msg}));
    let _ = trace_append(kernel, &sid, Value::Array(trace_events)).await;

    let mem_text = if outcome.answer.trim().is_empty() {
        format!("[外部任务未成功] {msg}")
    } else {
        format!("{}\n\n（注：{msg}）", outcome.answer)
    };
    let _ = dispatch(
        kernel,
        "memory",
        json!({"op": "append", "session_id": sid, "messages": [{"role": "assistant", "content": mem_text}]}),
    )
    .await;

    let status_str = outcome.turn_status.unwrap_or("error");
    let _ = reg_patch(&sid, &json!({"status": status_str, "last_error": msg, "needs_resume": outcome.turn_status.is_some() || outcome.code != "K400"}));

    resp.insert("ok".into(), json!(false));
    resp.insert("answer".into(), json!(outcome.answer));
    resp.insert("error".into(), json!({"code": outcome.code, "message": msg}));
    if let Some(ts) = outcome.turn_status {
        resp.insert("turn_status".into(), json!(ts));
    }
    Value::Object(resp)
}

pub async fn cancel_external(session: &str) -> Value {
    let flag = {
        let mut m = cancel_flags().lock().unwrap_or_else(|e| e.into_inner());
        m.get(session).cloned().unwrap_or_else(|| {
            let f = Arc::new(AtomicBool::new(false));
            m.insert(session.to_string(), f.clone());
            f
        })
    };
    flag.store(true, Ordering::SeqCst);

    let pid = running_pids().lock().unwrap_or_else(|e| e.into_inner()).get(session).copied();
    if let Some(p) = pid {
        kill_pid_tree(p).await;
    }

    let acp_entry = { acp_pool().lock().await.remove(session) };
    if let Some(entry) = acp_entry {
        let _ = entry
            .client
            .notify("session/cancel", json!({"sessionId": entry.acp_session_id}))
            .await;
        entry.client.kill().await;
    }

    approvals::cancel_for_session(session);
    if let Ok(Some(cur)) = reg_patch(session, &json!({"status": "cancelled"})) {
        let _ = cur;
    }
    json!({"ok": true, "session_id": session})
}

// ── 会话创建 / 更新辅助 ─────────────────────────────────────────────────────

fn build_session_record(body: &Value, forced_sid: Option<&str>) -> Result<Value, String> {
    let preset_id = str_of(body, "preset_id").trim().to_string();
    let spec = find_spec(&preset_id).ok_or_else(|| {
        format!("未知的 preset_id={preset_id}（支持 claude / codex / gemini / opencode / qwen / acp-custom / plain-custom）")
    })?;

    let cwd = normalize_cwd(body.get("cwd").and_then(Value::as_str))?;

    let mut bin = str_of(body, "bin").trim().to_string();
    if bin.is_empty() {
        bin = spec.bin.to_string();
    }
    if bin.is_empty() {
        return Err("请填写可执行文件 bin（绝对路径或 PATH 中的命令名）".into());
    }

    let mode = match str_of(body, "mode").trim() {
        "claude" | "codex" | "acp" | "plain" => str_of(body, "mode").trim().to_string(),
        _ => spec.mode.to_string(),
    };

    let mut args = match body.get("args") {
        Some(Value::Array(_)) => str_list(body.get("args")),
        Some(Value::String(s)) if !s.trim().is_empty() => str_list(body.get("args")),
        _ => match body.get("custom_args") {
            Some(v) => str_list(Some(v)),
            None => spec.default_args.iter().map(|s| s.to_string()).collect(),
        },
    };
    // plain-custom 默认空 args；若用户传了空数组保持空数组。
    if mode == "plain" {
        args.retain(|_| true);
    }

    let extra_args = str_list(body.get("extra_args"));
    let permission_mode = if spec.mode == "claude" || mode == "claude" {
        let pm = str_of(body, "permission_mode").trim();
        if pm.is_empty() { "default".to_string() } else { pm.to_string() }
    } else {
        str_of(body, "permission_mode").trim().to_string()
    };
    if mode == "claude" && !["default", "acceptEdits", "plan", "bypassPermissions"].contains(&permission_mode.as_str()) {
        return Err(format!("非法的 permission_mode={permission_mode}（仅支持 default / acceptEdits / plan / bypassPermissions）"));
    }

    let timeout_secs = body
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(5, 86400);

    let prompt_text = {
        let p = str_of(body, "prompt");
        if !p.trim().is_empty() { p } else { str_of(body, "first_message") }
    };

    let title = {
        let t = str_of(body, "title").trim();
        if !t.is_empty() {
            trunc_chars(t, 80)
        } else if !prompt_text.trim().is_empty() {
            format!("{} · {}", spec.name, trunc_chars(prompt_text.trim(), 22))
        } else {
            format!("{} 会话", spec.name)
        }
    };

    let now = now_ms();
    Ok(json!({
        "session_id": forced_sid.map(str::to_string).unwrap_or_else(|| format!("ext-{}", rand_hex(4))),
        "preset_id": spec.id,
        "mode": mode,
        "bin": bin,
        "args": args,
        "cwd": cwd,
        "model": str_of(body, "model").trim(),
        "permission_mode": permission_mode,
        "extra_args": extra_args,
        "env": body.get("env").cloned().unwrap_or_else(|| json!({})),
        "stdin_prompt": body.get("stdin_prompt").and_then(Value::as_bool).unwrap_or(false),
        "auth_method_id": str_of(body, "auth_method_id").trim(),
        "timeout_secs": timeout_secs,
        "cli_session_id": "",
        "acp_session_id": "",
        "title": title,
        "status": "idle",
        "needs_resume": false,
        "created_at": now,
        "updated_at": now,
        "last_error": "",
    }))
}

// ── P0-2：调度台派活用的外部执行体会话 ─────────────────────────────────────

/// 注册表里该会话的 `executor_kind`（无则空串；`dispatch_chat_body` 据此带 `executor_kind`）。
pub fn executor_kind_of(sid: &str) -> String {
    reg_get(sid)
        .map(|r| str_of(&r, "executor_kind").to_string())
        .unwrap_or_default()
}

/// P1-2：从 config.json 的 `llm` 段组出「让 claude CLI 走本机网关」的 env。
///
/// 为什么不落盘明文 key：这里返回的内存值只用于当次 spawn；写进
/// `.rsi/external-sessions.json` 前一律过 [`redact_env`]（`****`+尾 4 位），
/// 真正起子进程时再由 [`hydrate_secrets`] 从 config.json 现读补回真 key。
///
/// `base_url` 去尾 `/v1`：claude CLI 会自己拼 `/v1/messages`（实测带 `/v1`
/// 会打成 `/v1/v1/messages`；带前缀 `http://127.0.0.1:3425` 实测 rc=0 出 "ok"）。
pub fn gateway_env_from(llm: &Value) -> Value {
    let s = |k: &str| {
        llm.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let mut base = s("base_url");
    while base.ends_with('/') {
        base.pop();
    }
    if base.ends_with("/v1") {
        base.truncate(base.len() - 3);
    }
    let model = s("model");
    let key = s("api_key");
    let mut env = Map::new();
    if !base.is_empty() {
        env.insert("ANTHROPIC_BASE_URL".into(), json!(base));
    }
    if !key.is_empty() {
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), json!(key));
    }
    if !model.is_empty() {
        env.insert("ANTHROPIC_MODEL".into(), json!(model));
        env.insert("ANTHROPIC_SMALL_FAST_MODEL".into(), json!(model));
    }
    env.insert("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), json!("1"));
    Value::Object(env)
}

/// 读 config.json 的 `llm` 段组网关 env（运行期现读，不缓存；只读文件）。
pub fn gateway_env() -> Value {
    let cfg = crate::config::load_config();
    gateway_env_from(cfg.get("llm").unwrap_or(&Value::Null))
}

/// config.json `llm.model`（空串 = 没配，调用方不设 model 字段）。
pub fn gateway_model() -> String {
    let cfg = crate::config::load_config();
    cfg.get("llm")
        .and_then(|l| l.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// config.json `llm.api_key` 的真值：只用于起子进程前补回掩码，绝不落盘/打印。
fn gateway_live_key() -> String {
    let cfg = crate::config::load_config();
    cfg.get("llm")
        .and_then(|l| l.get("api_key"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 复用已有会话时补齐 env 里缺的键（P0-2 幂等 upsert 的延伸：只补不覆盖）。
fn merge_missing_env(cur: &Value, add: &Value) -> Value {
    let mut out = cur.as_object().cloned().unwrap_or_default();
    if let Some(a) = add.as_object() {
        for (k, v) in a {
            let missing = match out.get(k) {
                None => true,
                Some(Value::Null) => true,
                Some(Value::String(s)) => s.trim().is_empty(),
                _ => false,
            };
            if missing {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// 起子进程前把 `****` 掩码的密钥换回真值（只从内存里的 config.json 读，落盘仍是掩码）。
fn hydrate_secrets(envs: Vec<(String, String)>, live_key: &str) -> Vec<(String, String)> {
    let k = live_key.trim();
    if k.is_empty() {
        return envs;
    }
    envs.into_iter()
        .map(|(name, v)| {
            let up = name.to_ascii_uppercase();
            let is_secret = up.contains("TOKEN") || up.contains("KEY");
            if is_secret && v.starts_with("****") {
                (name, k.to_string())
            } else {
                (name, v)
            }
        })
        .collect()
}

/// 把 `env` 里像密钥的键值在落盘前脱敏（照 `dsh.rs::public_config` 的取舍：
/// 明文 key 绝不进注册表，只留「掩码 + 尾 4 位」以便分辨换没换过）。
fn redact_env(env: &Value) -> Value {
    let Some(o) = env.as_object() else {
        return json!({});
    };
    let mut out = Map::new();
    for (k, v) in o {
        let up = k.to_ascii_uppercase();
        let secret_like = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
            .iter()
            .any(|p| up.contains(p));
        if !secret_like {
            out.insert(k.clone(), v.clone());
            continue;
        }
        let raw = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let chars: Vec<char> = raw.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(4)..].iter().collect();
        out.insert(k.clone(), json!(format!("****{tail}")));
    }
    Value::Object(out)
}

/// P0-2：`ext:<kind>` 派活时建/取外部会话（返回 `ext-…` 会话 id）。
///
/// 三条不变量：
/// - **不新造会话 id 格式**：仍走 `build_session_record`（`ext-<rand_hex(4)>`），与面板新建同源；
/// - **密钥不落盘**：`env` 先过 `redact_env` 再写注册表；
/// - **只做本地登记**：不探活、不打网络、不起子进程——起跑仍由 `chat_external` 负责。
///
/// 幂等：同 `workspace` + 同 `kind` 已有会话则复用，卡片不会每派一单多一行。
/// `kind` 只接受 `claude`（P0 唯一支持值）；其它值 fail-closed 返回 `Err`，不做静默降级。
pub fn ensure_executor_session(
    kind: &str,
    workspace: &str,
    model: &str,
    env: &Value,
) -> Result<String, String> {
    let kind = kind.trim();
    if kind != "claude" {
        return Err(format!(
            "P0 仅支持 executor kind=claude，收到 `{kind}`（不做静默降级）"
        ));
    }
    let ws = workspace.trim();
    if ws.is_empty() {
        return Err("executor workspace 不能为空".into());
    }
    if !Path::new(ws).is_dir() {
        return Err(format!("executor workspace 不存在或不是目录: {ws}"));
    }
    for s in reg_list() {
        if str_of(&s, "kind") == "external"
            && str_of(&s, "executor_kind") == kind
            && str_of(&s, "workspace") == ws
        {
            let sid = str_of(&s, "session_id").to_string();
            if !sid.is_empty() {
                // P1-2（幂等补齐）：老会话 env 里没有网关变量 → 补上（只补缺，不覆盖已有）。
                // 仍然先脱敏再落盘；不新建会话，卡片不会多一行。
                let cur_env = s.get("env").cloned().unwrap_or_else(|| json!({}));
                let merged = merge_missing_env(&cur_env, &redact_env(env));
                let mut patch = Map::new();
                if merged != cur_env {
                    patch.insert("env".into(), merged);
                }
                let cur_model = str_of(&s, "model").trim().to_string();
                if cur_model.is_empty() && !model.trim().is_empty() {
                    patch.insert("model".into(), json!(model.trim()));
                }
                if !patch.is_empty() && reg_patch(&sid, &Value::Object(patch)).is_ok() {
                    // 补齐完成；失败也不阻断（返回已有会话，env 缺就按缺的跑）。
                }
                return Ok(sid);
            }
        }
    }
    let ws_name = Path::new(ws)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(ws);
    let mut body = json!({
        "preset_id": kind,
        "cwd": ws,
        "env": redact_env(env),
        // 拍板 #4：默认只读档（permission_mode=plan），写盘由内部执行体做。
        "permission_mode": "plan",
        "title": format!("ext:{kind} · {ws_name}"),
    });
    if !model.trim().is_empty() {
        body["model"] = json!(model.trim());
    }
    let mut rec = build_session_record(&body, None)?;
    if let Some(o) = rec.as_object_mut() {
        o.insert("kind".into(), json!("external"));
        o.insert("executor_kind".into(), json!(kind));
        o.insert("executor_name".into(), json!(format!("ext:{kind}")));
        o.insert("workspace".into(), json!(ws));
        // 拍板 #1：空 = 只读（仅 WORKSPACE_ROOT 内才谈可写）；可写根由档案显式给（P1-4）。
        o.insert("writable_roots".into(), json!([]));
    }
    let sid = str_of(&rec, "session_id").to_string();
    reg_insert(rec)?;
    Ok(sid)
}

async fn check_bin_for_create(rec: &Value) -> Option<String> {
    let bin = str_of(rec, "bin");
    let mode = str_of(rec, "mode");
    let preset_id = str_of(rec, "preset_id");
    let found = find_bin_quick(bin).await;
    if found.is_some() {
        return None;
    }
    let hint = find_spec(preset_id).map(|s| s.install_hint).unwrap_or("请确认命令在 PATH 中或填写绝对路径");
    let detail = format!("未在 PATH / 指定路径找到可执行文件 `{bin}`（安装参考：`{hint}`，或在 bin 中填写绝对路径）");
    if preset_id == "claude" || preset_id == "codex" {
        Some(detail)
    } else if matches!(preset_id, "gemini" | "opencode" | "qwen") {
        // 内置 ACP 预设未安装时也明确 400，附清晰指引，避免建完必败会话。
        let _ = mode;
        Some(detail)
    } else {
        // 自定义 preset 允许先创建后安装（脚本可能稍后生成），交由运行时报错透传。
        None
    }
}

// ── route ───────────────────────────────────────────────────────────────────

pub async fn route(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    if !route.starts_with("/api/external") {
        return None;
    }
    match (method, route) {
        ("GET", "/api/external/presets") => {
            let q = ext_util::parse_query(query);
            let force = q.get("refresh").map_or(false, |v| v == "1" || v == "true");
            let presets = detect_presets(force).await;
            Some((200, json!({"ok": true, "presets": presets})))
        }
        ("GET", "/api/external/status") => {
            let presets = detect_presets(false).await;
            Some((
                200,
                json!({
                    "ok": true,
                    "presets": presets,
                    "workspace": ext_util::workspace().to_string_lossy(),
                }),
            ))
        }
        ("GET", "/api/external/sessions") => {
            let act = active_set().lock().unwrap_or_else(|e| e.into_inner());
            let sessions: Vec<Value> = reg_list()
                .into_iter()
                .map(|mut s| {
                    let sid = str_of(&s, "session_id").to_string();
                    let running = act.contains(&sid);
                    s["running"] = json!(running);
                    s
                })
                .collect();
            Some((200, json!({"ok": true, "sessions": sessions})))
        }
        ("POST", "/api/external/session/new") => {
            let Ok(req) = serde_json::from_slice::<Value>(body) else {
                return Some((400, err("K400", "请求体不是合法 JSON")));
            };
            let rec = match build_session_record(&req, None) {
                Ok(r) => r,
                Err(msg) => return Some((400, err("K400", msg))),
            };
            if let Some(bin_msg) = check_bin_for_create(&rec).await {
                return Some((400, err("K400", bin_msg)));
            }
            let sid = str_of(&rec, "session_id").to_string();
            if let Err(e) = reg_insert(rec.clone()) {
                return Some((500, err("K500", format!("写入会话注册表失败: {e}"))));
            }
            let title = str_of(&rec, "title").to_string();
            topics::record_session(&sid, &json!({"title": title, "kind": "ext", "origin": str_of(&rec, "preset_id")}));

            let first_prompt = {
                let p = str_of(&req, "prompt");
                if !p.trim().is_empty() { p.to_string() } else { str_of(&req, "first_message").to_string() }
            };
            let has_prompt = !first_prompt.trim().is_empty();
            if has_prompt {
                let k = kernel.clone();
                let payload = json!({"session_id": sid, "message": first_prompt});
                tokio::spawn(async move {
                    let _ = chat_external(&k, &payload).await;
                });
            }
            let mut out_rec = rec.clone();
            out_rec["running"] = json!(false);
            Some((
                200,
                json!({
                    "ok": true,
                    "session_id": sid,
                    "session": out_rec,
                    "background_prompt": has_prompt,
                }),
            ))
        }
        ("POST", "/api/external/session/update") => {
            let Ok(req) = serde_json::from_slice::<Value>(body) else {
                return Some((400, err("K400", "请求体不是合法 JSON")));
            };
            let sid = str_of(&req, "session_id").trim().to_string();
            if !valid_session_id(&sid) {
                return Some((400, err("K400", "session_id 不合法")));
            }
            if reg_get(&sid).is_none() {
                return Some((404, err("K404", format!("外部会话不存在: {sid}"))));
            }

            let mut patch = Map::new();
            if let Some(t) = req.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                patch.insert("title".into(), json!(trunc_chars(t, 80)));
            }
            for key in ["model", "permission_mode", "auth_method_id", "bin"] {
                if let Some(v) = req.get(key).and_then(Value::as_str) {
                    if key == "permission_mode" {
                        let cur = reg_get(&sid).unwrap_or(Value::Null);
                        if str_of(&cur, "mode") == "claude"
                            && !["default", "acceptEdits", "plan", "bypassPermissions"].contains(&v)
                        {
                            return Some((400, err("K400", format!("非法 permission_mode={v}"))));
                        }
                    }
                    patch.insert(key.into(), json!(v));
                }
            }
            if req.get("args").is_some() || req.get("custom_args").is_some() {
                let val = req.get("args").or_else(|| req.get("custom_args"));
                patch.insert("args".into(), json!(str_list(val)));
            }
            if req.get("extra_args").is_some() {
                patch.insert("extra_args".into(), json!(str_list(req.get("extra_args"))));
            }
            if let Some(v) = req.get("timeout_secs").and_then(Value::as_u64) {
                patch.insert("timeout_secs".into(), json!(v.clamp(5, 86400)));
            }
            if let Some(v) = req.get("stdin_prompt").and_then(Value::as_bool) {
                patch.insert("stdin_prompt".into(), json!(v));
            }
            if let Some(env) = req.get("env").filter(|e| e.is_object()) {
                patch.insert("env".into(), env.clone());
            }
            if let Some(cwd_raw) = req.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                match normalize_cwd(Some(cwd_raw)) {
                    Ok(c) => {
                        patch.insert("cwd".into(), json!(c));
                    }
                    Err(e) => return Some((400, err("K400", e))),
                }
            }

            // 改 bin/args/cwd 时清掉旧 ACP 连接以便下轮重连（锁外 kill）。
            let conn_changed = patch.contains_key("bin") || patch.contains_key("args") || patch.contains_key("cwd");
            let patch_v = Value::Object(patch);
            match reg_patch(&sid, &patch_v) {
                Ok(Some(updated)) => {
                    if conn_changed {
                        drop_pool_client(&sid, true).await;
                    }
                    if let Some(t) = updated.get("title").and_then(Value::as_str) {
                        topics::record_session(&sid, &json!({"title": t}));
                    }
                    Some((200, json!({"ok": true, "session": updated})))
                }
                _ => Some((500, err("K500", "更新会话失败"))),
            }
        }
        ("POST", "/api/external/delete") => {
            let Ok(req) = serde_json::from_slice::<Value>(body) else {
                return Some((400, err("K400", "请求体不是合法 JSON")));
            };
            let sid = str_of(&req, "session_id").trim().to_string();
            if sid.is_empty() {
                return Some((400, err("K400", "缺 session_id")));
            }
            cancel_external(&sid).await;
            let archive = req.get("archive_trace").and_then(Value::as_bool).unwrap_or(false);
            if archive {
                let _ = dispatch(kernel, "memory", json!({"op": "archive", "session_id": sid})).await;
                topics::record_session(&sid, &json!({"archived": true, "closed": true}));
            }
            reg_remove(&sid);
            Some((200, json!({"ok": true, "session_id": sid})))
        }
        ("POST", "/api/external/stop") => {
            let Ok(req) = serde_json::from_slice::<Value>(body) else {
                return Some((400, err("K400", "请求体不是合法 JSON")));
            };
            let sid = str_of(&req, "session_id").trim().to_string();
            if sid.is_empty() {
                return Some((400, err("K400", "缺 session_id")));
            }
            let v = cancel_external(&sid).await;
            Some((200, v))
        }
        _ => None,
    }
}

// ── 纯函数单元测试（不连接真实 CLI 或网络）──────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_ndjson_full_flow_and_dedup() {
        let mut st = ClaudeState::new();
        let init = r#"{"type":"system","subtype":"init","session_id":"csess-123","cwd":"D:/proj"}"#;
        assert!(parse_claude_line(init, &mut st).is_empty());
        assert_eq!(st.cli_session_id.as_deref(), Some("csess-123"));

        let asst = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"我先查看文件"},{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"a.rs"}}]}}"#;
        let evs1 = parse_claude_line(asst, &mut st);
        assert_eq!(evs1.len(), 1);
        assert_eq!(evs1[0]["type"], json!("tool_call"));
        assert_eq!(evs1[0]["id"], json!("toolu_1"));
        assert_eq!(evs1[0]["name"], json!("Read"));
        assert_eq!(evs1[0]["args"]["file_path"], json!("a.rs"));
        assert!(evs1[0]["round"].is_u64());

        // 重复行 / 重放同一条 assistant 消息：text 与 tool_call 都不重复。
        let evs_dup = parse_claude_line(asst, &mut st);
        assert!(evs_dup.is_empty());
        assert_eq!(st.texts.len(), 1);

        // 用户侧 tool_result（数组 content + 字符串 content）。
        let user_line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[{"type":"text","text":"fn main(){}"}],"is_error":false}]}}"#;
        let evs2 = parse_claude_line(user_line, &mut st);
        assert_eq!(evs2.len(), 1);
        assert_eq!(evs2[0]["type"], json!("tool_result"));
        assert_eq!(evs2[0]["id"], json!("toolu_1"));
        assert_eq!(evs2[0]["ok"], json!(true));
        assert_eq!(evs2[0]["name"], json!("Read"));
        assert_eq!(evs2[0]["result_truncated"], json!("fn main(){}"));
        assert!(evs2[0]["ms"].is_u64());

        let err_line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"permission denied","is_error":true}]}}"#;
        let evs_err = parse_claude_line(err_line, &mut st);
        assert_eq!(evs_err[0]["ok"], json!(false));
        assert_eq!(evs_err[0]["result_truncated"], json!("permission denied"));

        // result 优先作为最终 answer。
        let result_line = r#"{"type":"result","subtype":"success","is_error":false,"result":"已完成修改","session_id":"csess-123","duration_ms":1234}"#;
        parse_claude_line(result_line, &mut st);
        assert_eq!(st.answer(), "已完成修改");
        assert!(!st.is_error);

        // 无 result 文本时回退累积 text。
        st.final_result = Some("".into());
        assert_eq!(st.answer(), "我先查看文件");
    }

    #[test]
    fn codex_event_mapping() {
        let mut st = CodexState::new();
        parse_codex_line(r#"{"type":"thread.started","thread_id":"th-42"}"#, &mut st);
        assert_eq!(st.cli_session_id.as_deref(), Some("th-42"));

        let started = r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"cargo test"}}"#;
        let ev1 = parse_codex_line(started, &mut st);
        assert_eq!(ev1.len(), 1);
        assert_eq!(ev1[0]["type"], json!("tool_call"));
        assert_eq!(ev1[0]["name"], json!("shell"));
        assert_eq!(ev1[0]["args"]["command"], json!("cargo test"));

        let completed = r#"{"type":"item.completed","item":{"id":"i1","type":"command_execution","command":"cargo test","aggregated_output":"ok\n","exit_code":0,"status":"completed"}}"#;
        let ev2 = parse_codex_line(completed, &mut st);
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0]["type"], json!("tool_result"));
        assert_eq!(ev2[0]["ok"], json!(true));
        assert_eq!(ev2[0]["result_truncated"], json!("ok\n"));

        parse_codex_line(r#"{"type":"item.completed","item":{"id":"i2","type":"reasoning","text":"思考一下"}}"#, &mut st);
        assert_eq!(st.reasoning, "思考一下");

        let am = r#"{"type":"item.completed","item":{"id":"i3","type":"agent_message","text":"完成"}}"#;
        parse_codex_line(am, &mut st);
        parse_codex_line(am, &mut st);
        assert_eq!(st.answer(), "完成");

        // 未收到 item.started 直接 completed 的命令也会补 tool_call 再 tool_result。
        let orphan_done = r#"{"type":"item.completed","item":{"id":"i9","type":"command_execution","command":"ls","aggregated_output":"a.txt","exit_code":1}}"#;
        let ev9 = parse_codex_line(orphan_done, &mut st);
        assert_eq!(ev9.len(), 2);
        assert_eq!(ev9[0]["type"], json!("tool_call"));
        assert_eq!(ev9[1]["type"], json!("tool_result"));
        assert_eq!(ev9[1]["ok"], json!(false));
    }

    #[test]
    fn acp_tool_and_permission_mapping() {
        let mut st = AcpTraceState::default();

        let (t1, _, e1) = acp_update_to_trace(
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "你好"}}),
            1,
            &mut st,
        );
        assert_eq!(t1, "你好");
        assert!(e1.is_empty());

        let (_, th2, _) = acp_update_to_trace(
            &json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "想"}}),
            1,
            &mut st,
        );
        assert_eq!(th2, "想");

        let (_, _, e_call) = acp_update_to_trace(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "运行命令", "kind": "execute", "rawInput": {"cmd": "ls"}}),
            1,
            &mut st,
        );
        assert_eq!(e_call.len(), 1);
        assert_eq!(e_call[0]["type"], json!("tool_call"));
        assert_eq!(e_call[0]["id"], json!("tc-1"));
        assert_eq!(e_call[0]["name"], json!("运行命令"));
        assert_eq!(e_call[0]["args"]["cmd"], json!("ls"));

        // 非终态 tool_call_update 不发 tool_result；completed 发且只发一次。
        let (_, _, e_mid) = acp_update_to_trace(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1", "status": "in_progress"}),
            1,
            &mut st,
        );
        assert!(e_mid.is_empty());

        let done_upd = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "tc-1", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "file1\nfile2"}}]
        });
        let (_, _, e_done) = acp_update_to_trace(&done_upd, 1, &mut st);
        assert_eq!(e_done.len(), 1);
        assert_eq!(e_done[0]["type"], json!("tool_result"));
        assert_eq!(e_done[0]["ok"], json!(true));
        assert_eq!(e_done[0]["result_truncated"], json!("file1\nfile2"));
        assert!(e_done[0]["result_truncated"].is_string());
        let (_, _, e_done2) = acp_update_to_trace(&done_upd, 1, &mut st);
        assert!(e_done2.is_empty());

        // 权限 options 映射：optionId/name/kind，缺 name 时回落 kind。
        let (summary, opts) = acp_permission_view(&json!({
            "toolCall": {"title": "执行 shell: ls"},
            "options": [
                {"optionId": "allow-once", "name": "允许一次", "kind": "allow_once"},
                {"optionId": "reject", "kind": "reject_once"}
            ]
        }));
        assert_eq!(summary, "执行 shell: ls");
        let arr = opts.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"], json!("allow-once"));
        assert_eq!(arr[0]["label"], json!("允许一次"));
        assert_eq!(arr[1]["label"], json!("reject_once"));
    }

    // 2027-01-02：claude -p 的 argv 里不能再出现 prompt（含换行的 argv 在 Windows 上
    // 喂给 npm shim `claude.cmd` 会被 Rust std 的批处理检查直接拒掉，报
    // "batch file arguments are invalid"）。prompt 改走 stdin，argv 只留开关。
    #[test]
    fn claude_argv_keeps_prompt_out_of_argv() {
        let multiline = "请在 .scratch/p12-ext-probe.txt 写入一行 hello-from-ext，然后回复 done。\n\n---\n【回执要求】\n1) 结论\n2) 证据";

        // 1) argv 恒不含 prompt，任何一项都不带 \r/\n（否则 .cmd spawn 会被 std 拒掉）
        let argv = claude_argv("", "auto/deepseek-v4.1-flash", "plan", vec![]);
        assert!(!argv.iter().any(|a| a.contains(multiline)), "prompt 不能进 argv");
        assert!(
            !argv.iter().any(|a| a.contains('\n') || a.contains('\r')),
            "argv 任何一项都不能含换行: {argv:?}"
        );
        assert_eq!(argv[0], "-p", "--print 必在首位，且后面不再跟位置参数（否则 -p 的 prompt 就成 argv 了）");
        assert!(argv.iter().any(|a| a == "--output-format"));
        assert!(argv.iter().any(|a| a == "stream-json"));
        assert!(argv.iter().any(|a| a == "--verbose"));

        // 2) 可选开关按需追加；trim 掉空白，空值不追加
        let full = claude_argv("  csess-1  ", " auto/deepseek-v4.1-flash ", "plan", vec!["--add-dir".into(), "D:/proj".into()]);
        assert_eq!(
            full,
            vec![
                "-p", "--output-format", "stream-json", "--verbose",
                "--resume", "csess-1",
                "--model", "auto/deepseek-v4.1-flash",
                "--permission-mode", "plan",
                "--add-dir", "D:/proj",
            ]
        );
        // 3) 空串（或纯空白）一律不追加、不留空参数
        let bare = claude_argv("   ", "", "  ", vec![]);
        assert_eq!(bare, vec!["-p", "--output-format", "stream-json", "--verbose"]);
        assert!(!bare.iter().any(|a| a.is_empty()), "不能给 argv 留空参数");

        // 4) 即便 cwd / bin 路径带空格和非 ASCII，也不影响 argv 形状（它们不走 argv）
        let spaced = claude_argv("", "", "", vec![]);
        assert_eq!(spaced.len(), 4);
    }

    // P1-2：网关 env 组装 / 脱敏 / 补齐 / 掩码回填 四条契约（不含任何真 key）。
    #[test]
    fn gateway_env_redacted_and_merged() {
        let llm = json!({
            "base_url": "http://127.0.0.1:3425/v1",
            "api_key": "sk-test-abcd1234",
            "model": "auto/deepseek-v4.1-flash"
        });
        let env = gateway_env_from(&llm);
        // base_url 去掉尾 /v1（claude CLI 自己拼 /v1/messages）
        assert_eq!(env["ANTHROPIC_BASE_URL"], json!("http://127.0.0.1:3425"));
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], json!("sk-test-abcd1234"));
        assert_eq!(env["ANTHROPIC_MODEL"], json!("auto/deepseek-v4.1-flash"));
        assert_eq!(env["ANTHROPIC_SMALL_FAST_MODEL"], json!("auto/deepseek-v4.1-flash"));
        assert_eq!(env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], json!("1"));

        // 落盘前脱敏：明文 key 绝不进注册表，只留 ****+尾4
        let red = redact_env(&env);
        assert_eq!(red["ANTHROPIC_AUTH_TOKEN"], json!("****1234"));
        assert_eq!(red["ANTHROPIC_BASE_URL"], json!("http://127.0.0.1:3425"));
        assert!(!red.to_string().contains("sk-test-abcd1234"));

        // 老会话 env 为空 → 补齐（只补缺，不覆盖已有值）
        let merged = merge_missing_env(&json!({"ANTHROPIC_BASE_URL": "http://keep-me"}), &red);
        assert_eq!(merged["ANTHROPIC_BASE_URL"], json!("http://keep-me"));
        assert_eq!(merged["ANTHROPIC_AUTH_TOKEN"], json!("****1234"));
        assert_eq!(merged["ANTHROPIC_MODEL"], json!("auto/deepseek-v4.1-flash"));
        // 再补一次结果不变（幂等）
        assert_eq!(merge_missing_env(&merged, &red), merged);

        // 起子进程前：掩码换回真 key；非密钥值不动
        let pairs = vec![
            ("ANTHROPIC_AUTH_TOKEN".to_string(), "****1234".to_string()),
            ("ANTHROPIC_BASE_URL".to_string(), "http://127.0.0.1:3425".to_string()),
        ];
        let hy = hydrate_secrets(pairs, "sk-test-abcd1234");
        assert_eq!(hy[0].1, "sk-test-abcd1234");
        assert_eq!(hy[1].1, "http://127.0.0.1:3425");
        // 没配 key（空串）时不回填，保持原样
        let none = hydrate_secrets(vec![("ANTHROPIC_AUTH_TOKEN".to_string(), "****1234".to_string())], "");
        assert_eq!(none[0].1, "****1234");
    }
}
