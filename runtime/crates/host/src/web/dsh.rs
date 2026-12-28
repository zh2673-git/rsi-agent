//! DeepSeek Harness (DSH) 多模式集成：headless / acp / sdk / sdk-preset。
//!
//! 安全铁律：协议无 prompt 级 cancel / rollback，超时不等于回滚；除明确未执行 prompt 的
//! `-32602` 参数拒绝（以及初始化握手）外，绝不自动重发同一 prompt。

use super::ext_util::{
    command_path, data_root, dispatch, ensure_dir, err, kill_pid_tree, now_ms, rand_hex, read_json, run_proc,
    trace_append, valid_session_id, write_json,
};
use super::{approvals, rpc_stdio::RpcClient, topics};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant, MissedTickBehavior};

const INSTALL_CMD: &str = "npm install -g @deepseek-ai/dsh@0.4.0-rc.1";
const MIN_NODE: (u64, u64, u64) = (24, 22, 3);
const MAX_TRACE_TEXT: usize = 16000;
const APPROVAL_TIMEOUT_SECS: u64 = 300;

const VALID_MODES: &[&str] = &["headless", "acp", "sdk", "sdk-preset"];
const VALID_PERMISSIONS: &[&str] = &["read-only", "workspace-write", "danger-full-access"];
const VALID_APPROVALS: &[&str] = &["never", "ask"];
const VALID_AGENT_PRESETS: &[&str] = &["standard", "ptc", "minimal", "cordis", "chat"];

// ───────────────────────────── 全局运行状态 ─────────────────────────────

struct PoolEntry {
    client: RpcClient,
    key: String,
    generation: u64,
}

static GEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn active_set() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

fn cancel_flags() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
    static S: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn running_pids() -> &'static Mutex<HashMap<String, u32>> {
    static S: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rpc_pool() -> &'static tokio::sync::Mutex<HashMap<String, PoolEntry>> {
    static S: OnceLock<tokio::sync::Mutex<HashMap<String, PoolEntry>>> = OnceLock::new();
    S.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

/// rsi session_id -> (rpc client generation, 已完成 initialize 的标记)
fn inited_clients() -> &'static Mutex<HashMap<String, u64>> {
    static S: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// rsi session_id -> (generation, ACP sessionId)
fn acp_sessions() -> &'static Mutex<HashMap<String, (u64, String)>> {
    static S: OnceLock<Mutex<HashMap<String, (u64, String)>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_lock() -> &'static Mutex<()> {
    static S: OnceLock<Mutex<()>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(()))
}

struct ActiveGuard {
    sid: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        active_set()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.sid);
        running_pids()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.sid);
        cancel_flags()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.sid);
    }
}

fn try_acquire(sid: &str) -> Result<(ActiveGuard, Arc<AtomicBool>), Value> {
    {
        let mut set = active_set().lock().unwrap_or_else(|e| e.into_inner());
        if set.contains(sid) {
            return Err(err("K409", "该 DSH 会话正在执行中"));
        }
        set.insert(sid.to_string());
    }
    let flag = Arc::new(AtomicBool::new(false));
    cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(sid.to_string(), flag.clone());
    Ok((ActiveGuard { sid: sid.to_string() }, flag))
}

fn is_active(sid: &str) -> bool {
    active_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(sid)
}

// ───────────────────────────── 配置与脱敏 ─────────────────────────────

fn valid_mode(s: &str) -> bool {
    VALID_MODES.contains(&s)
}
fn valid_permission(s: &str) -> bool {
    VALID_PERMISSIONS.contains(&s)
}
fn valid_approval(s: &str) -> bool {
    VALID_APPROVALS.contains(&s)
}
fn valid_agent_preset(s: &str) -> bool {
    VALID_AGENT_PRESETS.contains(&s)
}

fn cfg_str<'a>(cfg: &'a Value, key: &str, default: &'a str) -> &'a str {
    cfg.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

fn str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn config_path() -> PathBuf {
    data_root().join("dsh-config.json")
}

fn default_config() -> Value {
    json!({
        "dsh_bin": "",
        "dsh_entry": "",
        "node_bin": "node",
        "mode": "sdk",
        "permission_mode": "workspace-write",
        "approval_policy": "never",
        "agent_preset": "standard",
        "base_url": "",
        "api_key": "",
        "timeout_secs": 900,
        "extra_args": [],
        "add_dirs": [],
        "preset_args": {},
        "preset_flag": "--agent-preset",
        "isolate_dsh_home": true,
        "prompt_arg": false,
        "auto_approve": false
    })
}

fn load_config() -> Value {
    let stored = read_json(&config_path());
    let mut base = default_config();
    if let Some(obj) = stored.as_object() {
        for (k, v) in obj {
            base[k] = v.clone();
        }
    }
    // 保证枚举与基础类型始终有效，避免脏配置进入命令行。
    for (key, checker) in [
        ("mode", valid_mode as fn(&str) -> bool),
        ("permission_mode", valid_permission),
        ("approval_policy", valid_approval),
        ("agent_preset", valid_agent_preset),
    ] {
        let ok = base.get(key).and_then(Value::as_str).map(checker).unwrap_or(false);
        if !ok {
            base[key] = default_config()[key].clone();
        }
    }
    base
}

fn save_config(cfg: &Value) -> Result<(), String> {
    write_json(&config_path(), cfg)
}

fn non_empty_env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 返回 (真实 key 仅进程内部使用, 来源标识)；绝不把返回值中的 key 写进 HTTP 响应或日志。
fn resolve_api_key(cfg: &Value) -> (String, &'static str) {
    if let Some(k) = cfg.get("api_key").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return (k.to_string(), "config");
    }
    if let Some(k) = non_empty_env("DEEPSEEK_API_KEY") {
        return (k, "env");
    }
    let llm_url = std::env::var("LLM_BASE_URL").unwrap_or_default().to_ascii_lowercase();
    if llm_url.contains("deepseek") {
        if let Some(k) = non_empty_env("LLM_API_KEY") {
            return (k, "llm_fallback");
        }
    }
    (String::new(), "none")
}

fn resolve_base_url(cfg: &Value) -> String {
    if let Some(u) = cfg.get("base_url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    if let Some(u) = non_empty_env("DEEPSEEK_BASE_URL") {
        return u;
    }
    let llm_url = std::env::var("LLM_BASE_URL").unwrap_or_default();
    if llm_url.to_ascii_lowercase().contains("deepseek") {
        return llm_url;
    }
    String::new()
}

fn mask_key(key: &str) -> String {
    let k = key.trim();
    if k.is_empty() {
        return String::new();
    }
    let last4: String = {
        let chars: Vec<char> = k.chars().collect();
        chars[chars.len().saturating_sub(4)..].iter().collect()
    };
    if k.len() >= 7 {
        let prefix: String = k.chars().take(3).collect();
        format!("{prefix}-****{last4}").replacen("sk---", "sk-", 1)
    } else {
        "****".to_string()
    }
}

fn public_config(cfg: &Value) -> Value {
    let (key, source) = resolve_api_key(cfg);
    let mut out = cfg.clone();
    if let Some(o) = out.as_object_mut() {
        // 明确清空原始 key 字段，绝不通过 GET /status 或 /config 回显。
        o.insert("api_key".into(), json!(""));
        o.insert("has_api_key".into(), json!(!key.is_empty()));
        o.insert("masked_key".into(), json!(mask_key(&key)));
        o.insert("key_source".into(), json!(source));
    }
    out
}

fn redact_secret(text: &str, secret: &str) -> String {
    if secret.trim().is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "****")
    }
}

fn build_envs(cfg: &Value, sid: &str) -> Vec<(String, String)> {
    let mut envs = Vec::new();
    let (key, _) = resolve_api_key(cfg);
    if !key.is_empty() {
        envs.push(("DEEPSEEK_API_KEY".into(), key));
    }
    let base = resolve_base_url(cfg);
    if !base.is_empty() {
        envs.push(("DEEPSEEK_BASE_URL".into(), base));
    }
    let isolate = cfg.get("isolate_dsh_home").and_then(Value::as_bool).unwrap_or(true);
    if isolate {
        let dir = data_root().join("dsh-home").join(sid);
        let _ = ensure_dir(&dir);
        envs.push(("DSH_HOME".into(), dir.to_string_lossy().into_owned()));
    }
    envs
}

// ───────────────────────────── 会话存储 ─────────────────────────────

fn sessions_path() -> PathBuf {
    data_root().join("dsh-sessions.json")
}

fn read_sessions_unlocked() -> HashMap<String, Value> {
    let v = read_json(&sessions_path());
    let mut out = HashMap::new();
    if let Some(obj) = v.get("sessions").and_then(Value::as_object) {
        for (k, val) in obj {
            out.insert(k.clone(), val.clone());
        }
    } else if let Some(arr) = v.as_array() {
        for item in arr {
            if let Some(id) = item.get("session_id").and_then(Value::as_str) {
                out.insert(id.to_string(), item.clone());
            }
        }
    }
    out
}

fn write_sessions_unlocked(map: &HashMap<String, Value>) -> Result<(), String> {
    let obj: Map<String, Value> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    write_json(&sessions_path(), &json!({"sessions": obj}))
}

fn load_session(sid: &str) -> Option<Value> {
    let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    read_sessions_unlocked().get(sid).cloned()
}

fn update_session<F>(sid: &str, f: F) -> Option<Value>
where
    F: FnOnce(&mut Value),
{
    let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut map = read_sessions_unlocked();
    let entry = map.get_mut(sid)?;
    f(entry);
    entry["updated_at"] = json!(now_ms());
    let out = entry.clone();
    let _ = write_sessions_unlocked(&map);
    Some(out)
}

fn all_sessions() -> Vec<Value> {
    let map = {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        read_sessions_unlocked()
    };
    let mut list: Vec<Value> = map
        .into_values()
        .map(|mut s| {
            if let Some(id) = s.get("session_id").and_then(Value::as_str) {
                s["running"] = json!(is_active(id));
            }
            s
        })
        .collect();
    list.sort_by(|a, b| {
        b.get("updated_at").and_then(Value::as_u64).unwrap_or(0)
            .cmp(&a.get("updated_at").and_then(Value::as_u64).unwrap_or(0))
    });
    list
}

// ───────────────────────────── 静态能力与自检 ─────────────────────────────

fn modes_catalog() -> Value {
    json!([
        {
            "id": "headless",
            "name": "Headless（一次性 CLI）",
            "summary": "一次性脚本化任务，--json NDJSON 输出，可通过 --session-id 续跑。",
            "scenarios": "最适合 CI、批处理、一次性无人值守 worker：启动成本最低、输出契约简单、无长驻进程。每轮重传 --add-dir 并用 --session-id 续跑；无协议内 prompt 取消，取消/超时只能杀进程树。headless 主要按 profile 默认 preset 运行，agent preset 切换主要用于 sdk-preset。",
            "supports_slash": false,
            "supports_plan_card": false,
            "supports_cancel": false
        },
        {
            "id": "acp",
            "name": "ACP（标准 Agent 协议）",
            "summary": "跨 agent 标准协议，支持 session/cancel 与标准权限请求。",
            "scenarios": "适合需要标准化跨 agent 接入、细粒度工具权限弹窗审批与协议内取消的交互场景。属于 automation-only：不支持原生 /plan 评审卡、不支持 /goal slash 通道，也不支持 additionalDirectories。进程重启后会通过 session/load（或回退 session/new）重建会话。",
            "supports_slash": false,
            "supports_plan_card": false,
            "supports_cancel": true
        },
        {
            "id": "sdk",
            "name": "SDK（长驻子进程）",
            "summary": "原生斜杠命令与 session/query / resume / wait 完整会话生命周期。",
            "scenarios": "适合长驻交互式编码任务：原生支持 /goal、/plan、/permission、/compact 斜杠命令（含中文别名），支持 session/query、session/resume、session/wait。默认使用 sdk profile 的单 agent preset。协议无 prompt cancel / session close，超时绝不自动重发。",
            "supports_slash": true,
            "supports_plan_card": true,
            "supports_cancel": false
        },
        {
            "id": "sdk-preset",
            "name": "SDK Preset（多 Agent 预设）",
            "summary": "完整 SDK 协议，并可选择 standard / ptc / minimal / cordis / chat preset。",
            "scenarios": "适合需要显式切换 agent 行为 preset（standard/ptc/minimal/cordis/chat）的长驻会话，兼具 SDK 全部原生 slash、resume 与审批能力。切换 preset 会在新子进程生效并优先 session/resume；协议无 prompt cancel / close，超时绝不重发同一 prompt。",
            "supports_slash": true,
            "supports_plan_card": true,
            "supports_cancel": false
        }
    ])
}

fn permission_presets_catalog() -> Value {
    json!([
        {"id": "read-only", "name": "read-only（只读）", "danger": false, "description": "只允许读取与分析，不修改文件。"},
        {"id": "workspace-write", "name": "workspace-write（工作区可写）", "danger": false, "description": "默认推荐：允许写入当前工作区，配合 approval_policy=never 适合无人值守。"},
        {"id": "danger-full-access", "name": "danger-full-access（完全访问 · 高危）", "danger": true, "description": "高危：放开文件与系统访问限制，必须二次确认并建议仅在隔离环境使用。"}
    ])
}

fn agent_presets_catalog() -> Value {
    json!([
        {"id": "standard", "name": "standard", "description": "标准编码 agent preset（默认，不传额外 preset 参数）。"},
        {"id": "ptc", "name": "ptc", "description": "PTC preset（仅 sdk-preset 原生生效；可用 preset_args 指定官方参数）。"},
        {"id": "minimal", "name": "minimal", "description": "极简工具面 preset（仅 sdk-preset 原生生效）。"},
        {"id": "cordis", "name": "cordis", "description": "Cordis preset（仅 sdk-preset 原生生效）。"},
        {"id": "chat", "name": "chat", "description": "纯对话 preset（仅 sdk-preset 原生生效）。"}
    ])
}

fn parse_node_version(text: &str) -> Option<(u64, u64, u64)> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| !(c.is_ascii_digit() || c == '.'));
        let mut parts = cleaned.split('.');
        let major = parts.next()?.parse::<u64>().ok();
        let minor = parts.next().and_then(|p| p.parse::<u64>().ok());
        let patch = parts.next().and_then(|p| p.parse::<u64>().ok());
        if let (Some(ma), Some(mi), Some(pa)) = (major, minor, patch) {
            return Some((ma, mi, pa));
        }
        // 继续尝试下一个 token（例如 banner 前缀里有无关单词）
        let _ = cleaned;
    }
    None
}

fn node_version_ok(text: &str) -> bool {
    parse_node_version(text).map(|v| v >= MIN_NODE).unwrap_or(false)
}

async fn launcher_base(cfg: &Value) -> (String, Vec<String>) {
    let dsh_bin = cfg_str(cfg, "dsh_bin", "");
    if !dsh_bin.is_empty() {
        return (dsh_bin.to_string(), Vec::new());
    }
    let dsh_entry = cfg_str(cfg, "dsh_entry", "");
    if !dsh_entry.is_empty() {
        return (cfg_str(cfg, "node_bin", "node").to_string(), vec![dsh_entry.to_string()]);
    }
    if let Some(p) = command_path("dsh").await {
        return (p, Vec::new());
    }
    if let Some(p) = command_path("dsh.cmd").await {
        return (p, Vec::new());
    }
    ("dsh".to_string(), Vec::new())
}

async fn status_value() -> Value {
    let cfg = load_config();
    let node_bin = cfg_str(&cfg, "node_bin", "node").to_string();
    let node_out = run_proc(&node_bin, &["--version".to_string()], None, &[], 8).await;
    let node_raw = node_out.stdout.trim().to_string();
    let node_version = parse_node_version(&node_raw)
        .map(|(a, b, c)| format!("{a}.{b}.{c}"))
        .unwrap_or_else(|| node_raw.clone());
    let node_path = command_path(&node_bin)
        .await
        .unwrap_or_else(|| node_bin.clone());

    let (program, prefix_args) = launcher_base(&cfg).await;
    let mut ver_args = prefix_args.clone();
    ver_args.push("--version".to_string());
    let dsh_out = timeout(Duration::from_secs(6), run_proc(&program, &ver_args, None, &[], 5)).await;
    let dsh = match dsh_out {
        Ok(out) => {
            let spawn_failed = out
                .error
                .as_deref()
                .map(|e| e.contains("无法启动") || e.contains("无法找到"))
                .unwrap_or(false);
            let available = !spawn_failed;
            let version = if out.ok {
                out.stdout
                    .lines()
                    .chain(out.stderr.lines())
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            let stderr_summary: String = out.stderr.trim().chars().take(500).collect();
            let err_msg = if available && !out.ok {
                Some(if out.timed_out {
                    "dsh --version 超过 5 秒未完成（可能是 Node 版本过低或 CLI 启动卡住）".to_string()
                } else {
                    format!("dsh --version 失败（exit {}）: {}", out.code, stderr_summary)
                })
            } else if !available {
                Some(format!("未找到 dsh 可执行文件（尝试启动 {program} 失败）；请安装 @deepseek-ai/dsh@0.4.0-rc.1 或配置 dsh_bin / node_bin + dsh_entry"))
            } else {
                None
            };
            json!({
                "available": available,
                "path": if available { json!(program) } else { Value::Null },
                "version": version,
                "ok": out.ok,
                "stderr": stderr_summary,
                "error": err_msg
            })
        }
        Err(_) => json!({
            "available": false,
            "path": Value::Null,
            "version": Value::Null,
            "ok": false,
            "stderr": "dsh --version 自检超时",
            "error": "dsh --version 自检超过 6 秒未完成"
        }),
    };

    json!({
        "ok": true,
        "config": public_config(&cfg),
        "node": {
            "version": node_version,
            "raw": node_raw,
            "ok": node_out.ok && node_version_ok(&node_raw),
            "min_version": "24.22.3",
            "bin": node_bin,
            "path": node_path,
            "error": node_out.error
        },
        "dsh": dsh,
        "profiles": available_dsh_profiles(),
        "modes": modes_catalog(),
        "permission_presets": permission_presets_catalog(),
        "agent_presets": agent_presets_catalog(),
        "install_command": INSTALL_CMD,
        "workspace": crate::config::workspace_root()
    })
}

// ───────────────────────────── 启动参数与池化 RPC ─────────────────────────────

fn preset_extra_args(cfg: &Value, sess: &Value, preset: &str) -> Vec<String> {
    let custom = sess
        .get("preset_args")
        .filter(|v| v.is_array() || v.is_object())
        .or_else(|| cfg.get("preset_args").filter(|v| v.is_array() || v.is_object()));
    if let Some(val) = custom {
        if let Some(arr) = val.as_array() {
            if preset != "standard" {
                return str_vec(Some(&Value::Array(arr.clone())));
            }
        } else if let Some(obj) = val.as_object() {
            return str_vec(obj.get(preset));
        }
    }
    if preset != "standard" {
        return vec![cfg_str(cfg, "preset_flag", "--agent-preset").to_string(), preset.to_string()];
    }
    Vec::new()
}

fn dsh_profiles_dir() -> Option<PathBuf> {
    let home = std::env::var_os("DSH_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .map(|p| p.join(".dsh"))
        });
    home.map(|p| p.join("profiles"))
}

fn available_dsh_profiles() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(dir) = dsh_profiles_dir() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    if let Some(n) = e.file_name().to_str() {
                        if !n.starts_with('.') && n != "node_modules" {
                            out.push(n.to_string());
                        }
                    }
                }
            }
        }
    }
    out.sort();
    out
}

async fn headless_extended_flags(program: &str, prefix_args: &[String]) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> = OnceLock::new();
    let key = format!("{}\u{0}{}", program, prefix_args.join("\u{0}"));
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(v) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied() {
        return v;
    }
    let mut help_args = prefix_args.to_vec();
    help_args.extend(["headless".to_string(), "--help".to_string()]);
    let out = run_proc(program, &help_args, None, &[], 8).await;
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let supported = out.ok && text.contains("--permission-mode") && text.contains("--add-dir");
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, supported);
    supported
}

fn build_headless_args(cfg: &Value, sess: &Value, prompt_arg_text: Option<&str>, extended: bool) -> Vec<String> {
    let pm = sess
        .get("permission_mode")
        .and_then(Value::as_str)
        .filter(|s| valid_permission(s))
        .unwrap_or("workspace-write");
    let ap = sess
        .get("approval_policy")
        .and_then(Value::as_str)
        .filter(|s| valid_approval(s))
        .unwrap_or("never");
    let cwd = sess.get("cwd").and_then(Value::as_str).unwrap_or("");
    let mut args = vec!["headless".to_string()];
    if extended {
        args.extend([
            "--permission-mode".to_string(),
            pm.to_string(),
            "--approval-policy".to_string(),
            ap.to_string(),
            "--add-dir".to_string(),
            cwd.to_string(),
        ]);
    }
    args.push("--json".to_string());
    if extended {
        for extra in str_vec(sess.get("add_dirs")).into_iter().chain(str_vec(cfg.get("add_dirs"))) {
            args.push("--add-dir".into());
            args.push(extra);
        }
    }
    if let Some(dsid) = sess.get("dsh_session_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--session-id".into());
        args.push(dsid.to_string());
    }
    let preset = sess
        .get("agent_preset")
        .and_then(Value::as_str)
        .unwrap_or("standard");
    if extended {
        args.extend(preset_extra_args(cfg, sess, preset));
    }
    args.extend(str_vec(cfg.get("extra_args")));
    if let Some(text) = prompt_arg_text {
        args.push(text.to_string());
    } else {
        args.push("-".to_string());
    }
    args
}

fn rpc_profile_args(cfg: &Value, sess: &Value, mode: &str) -> Vec<String> {
    let mut args = match mode {
        "acp" => {
            let custom = str_vec(cfg.get("acp_args"));
            if custom.is_empty() {
                vec!["--profile".into(), "acp".into()]
            } else {
                custom
            }
        }
        "sdk-preset" => {
            let preset = sess.get("agent_preset").and_then(Value::as_str).unwrap_or("standard");
            let mut a = vec!["--profile".into(), "sdk-preset".into()];
            a.extend(preset_extra_args(cfg, sess, preset));
            a
        }
        _ => vec!["--profile".into(), "sdk".into()],
    };
    args.extend(str_vec(cfg.get("extra_args")));
    args
}

async fn get_rpc_client(
    sid: &str,
    mode: &str,
    cfg: &Value,
    sess: &Value,
) -> Result<(RpcClient, bool, u64), String> {
    let cwd = sess
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cwd");
    let cwd_owned = if cwd == "cwd" {
        crate::config::workspace_root()
    } else {
        cwd.to_string()
    };
    if mode == "sdk-preset" {
        let dir_exists = dsh_profiles_dir().map(|d| d.is_dir()).unwrap_or(false);
        let profiles = available_dsh_profiles();
        if dir_exists && !profiles.iter().any(|p| p == "sdk-preset") {
            return Err(format!(
                "当前 DSH 安装未提供 sdk-preset profile（本机已有：{}）。请改用 sdk 模式，或升级 DSH 后重试。",
                if profiles.is_empty() { "无".to_string() } else { profiles.join(", ") }
            ));
        }
    }
    let (program, mut args) = launcher_base(cfg).await;
    args.extend(rpc_profile_args(cfg, sess, mode));
    let key = serde_json::to_string(&json!({
        "program": program, "args": args, "cwd": cwd_owned
    }))
    .unwrap_or_default();

    let mut stale: Option<PoolEntry> = None;
    {
        let mut map = rpc_pool().lock().await;
        if let Some(entry) = map.get(sid) {
            if entry.key == key && !entry.client.is_dead() {
                return Ok((entry.client.clone(), false, entry.generation));
            }
        }
        if let Some(old) = map.remove(sid) {
            stale = Some(old);
        }
    }
    if let Some(old) = stale {
        old.client.kill().await;
    }
    inited_clients().lock().unwrap_or_else(|e| e.into_inner()).remove(sid);
    acp_sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(sid);

    let envs = build_envs(cfg, sid);
    let client = RpcClient::spawn(&program, &args, Some(Path::new(&cwd_owned)), &envs).await?;
    let generation = GEN_SEQ.fetch_add(1, Ordering::SeqCst);
    rpc_pool().lock().await.insert(
        sid.to_string(),
        PoolEntry { client: client.clone(), key, generation },
    );
    Ok((client, true, generation))
}

async fn drop_rpc_client(sid: &str, kill: bool) {
    let entry = rpc_pool().lock().await.remove(sid);
    if let Some(entry) = entry {
        if kill {
            entry.client.kill().await;
        }
    }
    inited_clients().lock().unwrap_or_else(|e| e.into_inner()).remove(sid);
    acp_sessions().lock().unwrap_or_else(|e| e.into_inner()).remove(sid);
}

fn response_error(resp: &Value) -> Option<(i64, String)> {
    let err = resp.get("error")?;
    if err.is_null() {
        return None;
    }
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| err.to_string());
    Some((code, msg))
}

fn is_invalid_params(err_opt: Option<&(i64, String)>) -> bool {
    err_opt.map(|(c, _)| *c == -32602).unwrap_or(false)
}

fn extract_session_id(v: &Value) -> Option<String> {
    v.get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| v.get("session").and_then(|s| s.get("sessionId")).and_then(Value::as_str))
        .or_else(|| v.get("session").and_then(|s| s.get("id")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn ensure_sdk_initialized(client: &RpcClient, sid: &str, generation: u64) -> Result<(), String> {
    if inited_clients()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sid)
        .copied()
        == Some(generation)
    {
        return Ok(());
    }
    let p1 = json!({
        "protocolVersion": 1,
        "capabilities": {"userQuestions": true},
        "approvalRequests": true
    });
    let r1 = client
        .request("initialize", p1, Duration::from_secs(20))
        .await
        .map_err(|e| format!("DSH SDK initialize 失败: {e}"))?;
    if let Some(e1) = response_error(&r1) {
        if e1.0 == -32602 {
            // 握手阶段允许调整一次参数形状（去掉可选 protocolVersion），prompt 绝不在此处发送。
            let p2 = json!({
                "capabilities": {"userQuestions": true},
                "approvalRequests": true
            });
            let r2 = client
                .request("initialize", p2, Duration::from_secs(20))
                .await
                .map_err(|e| format!("DSH SDK initialize 兼容重试失败: {e}"))?;
            if let Some(e2) = response_error(&r2) {
                return Err(format!("DSH SDK initialize 被拒绝: {} {}", e2.0, e2.1));
            }
        } else {
            return Err(format!("DSH SDK initialize 被拒绝: {} {}", e1.0, e1.1));
        }
    }
    inited_clients()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(sid.to_string(), generation);
    Ok(())
}

async fn ensure_acp_session(
    sid: &str,
    client: &RpcClient,
    generation: u64,
    sess: &Value,
    cwd: &str,
) -> Result<(String, Option<String>), String> {
    let cached = acp_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sid)
        .filter(|(g, _)| *g == generation)
        .map(|(_, s)| s.clone());
    if let Some(acp_sid) = cached {
        return Ok((acp_sid, None));
    }

    let need_init = inited_clients()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sid)
        .copied()
        != Some(generation);
    if need_init {
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {"readTextFile": false, "writeTextFile": false},
                        "terminal": false
                    }
                }),
                Duration::from_secs(20),
            )
            .await
            .map_err(|e| format!("ACP initialize 失败: {e}"))?;
        if let Some((c, m)) = response_error(&init) {
            return Err(format!("ACP initialize 被拒绝: {c} {m}"));
        }
        inited_clients()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(sid.to_string(), generation);
    }

    let old_sid = sess
        .get("dsh_session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut note = None;
    if let Some(old) = &old_sid {
        if let Ok(Ok(load_resp)) = timeout(
            Duration::from_secs(20),
            client.request(
                "session/load",
                json!({"sessionId": old, "cwd": cwd, "mcpServers": []}),
                Duration::from_secs(18),
            ),
        )
        .await
        {
            if response_error(&load_resp).is_none() {
                let s = extract_session_id(load_resp.get("result").unwrap_or(&Value::Null)).unwrap_or_else(|| old.clone());
                acp_sessions()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(sid.to_string(), (generation, s.clone()));
                return Ok((s, Some("ACP 子进程重连后通过 session/load 恢复了原会话".into())));
            }
        }
        note = Some("原 ACP session 不可直接 load，已回退 session/new 创建新会话".into());
    }

    let created = client
        .request("session/new", json!({"cwd": cwd, "mcpServers": []}), Duration::from_secs(30))
        .await
        .map_err(|e| format!("ACP session/new 失败: {e}"))?;
    if let Some((c, m)) = response_error(&created) {
        return Err(format!("ACP session/new 被拒绝: {c} {m}"));
    }
    let new_sid = extract_session_id(created.get("result").unwrap_or(&created))
        .ok_or_else(|| format!("ACP session/new 响应缺少 sessionId: {}", created.to_string().chars().take(300).collect::<String>()))?;
    acp_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(sid.to_string(), (generation, new_sid.clone()));
    Ok((new_sid, note))
}

// ───────────────────────────── Trace / 纯映射函数 ─────────────────────────────

async fn push_trace(kernel: &Kernel, sid: &str, event: Value) {
    let _ = trace_append(kernel, sid, json!([event])).await;
}

async fn append_memory(kernel: &Kernel, sid: &str, role: &str, content: &str) {
    let _ = dispatch(
        kernel,
        "memory",
        json!({"op": "append", "session_id": sid, "messages": [{"role": role, "content": content}]}),
    )
    .await;
}

fn spawn_trace_writer(kernel: Arc<Kernel>, sid: String) -> (mpsc::UnboundedSender<Value>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let handle = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            push_trace(&kernel, &sid, ev).await;
        }
    });
    (tx, handle)
}

async fn flush_trace_writer(handle: tokio::task::JoinHandle<()>) {
    let mut h = handle;
    if timeout(Duration::from_secs(4), &mut h).await.is_err() {
        h.abort();
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut it = s.chars();
    let taken: String = it.by_ref().take(max).collect();
    if it.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn args_object(v: &Value) -> Value {
    if v.is_null() {
        json!({})
    } else if v.is_object() {
        v.clone()
    } else if let Some(s) = v.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            if parsed.is_object() {
                return parsed;
            }
        }
        json!({"input": s})
    } else {
        json!({"value": v})
    }
}

fn display_value(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else if let Some(s) = v.as_str() {
        s.to_string()
    } else if let Some(arr) = v.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(Value::as_str) {
                parts.push(t.to_string());
            } else if let Some(c) = item.get("content") {
                let inner = display_value(c);
                if !inner.is_empty() {
                    parts.push(inner);
                }
            }
        }
        if parts.is_empty() {
            serde_json::to_string(v).unwrap_or_default()
        } else {
            parts.join("\n")
        }
    } else if let Some(t) = v.get("text").and_then(Value::as_str) {
        t.to_string()
    } else {
        serde_json::to_string(v).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum MappedUpdate {
    Message(String),
    Thought(String),
    ToolCall { id: String, name: String, args: Value },
    ToolResult { id: String, name: String, ok: bool, text: String },
    Plan(Value),
    Other,
}

fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn map_acp_update(u: &Value) -> MappedUpdate {
    let kind = u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
    match kind {
        "agent_message_chunk" => {
            let text = u
                .get("content")
                .and_then(|c| c.get("text").and_then(Value::as_str))
                .or_else(|| u.get("content").and_then(Value::as_str))
                .or_else(|| u.get("text").and_then(Value::as_str))
                .unwrap_or("");
            MappedUpdate::Message(text.to_string())
        }
        "agent_thought_chunk" => {
            let text = u
                .get("content")
                .and_then(|c| c.get("text").and_then(Value::as_str))
                .or_else(|| u.get("text").and_then(Value::as_str))
                .unwrap_or("");
            MappedUpdate::Thought(text.to_string())
        }
        "tool_call" => {
            let id = first_str(u, &["toolCallId", "tool_call_id", "callId", "id"]).unwrap_or("tool").to_string();
            let name = first_str(u, &["title", "name", "toolName"]).unwrap_or("tool").to_string();
            let raw_args = u.get("rawInput").or_else(|| u.get("args")).or_else(|| u.get("input")).unwrap_or(&Value::Null);
            MappedUpdate::ToolCall { id, name, args: args_object(raw_args) }
        }
        "tool_call_update" => {
            let id = first_str(u, &["toolCallId", "tool_call_id", "callId", "id"]).unwrap_or("tool").to_string();
            let name = first_str(u, &["title", "name", "toolName"]).unwrap_or("tool").to_string();
            let status = u.get("status").and_then(Value::as_str).unwrap_or("");
            let raw = u
                .get("rawOutput")
                .or_else(|| u.get("output"))
                .or_else(|| u.get("content"))
                .unwrap_or(&Value::Null);
            let text = display_value(raw);
            if status.is_empty() && text.is_empty() {
                MappedUpdate::Other
            } else {
                let ok = status != "failed" && status != "error" && u.get("isError").and_then(Value::as_bool) != Some(true);
                MappedUpdate::ToolResult { id, name, ok, text }
            }
        }
        "plan" => MappedUpdate::Plan(u.get("entries").cloned().unwrap_or_else(|| u.clone())),
        _ => MappedUpdate::Other,
    }
}

fn map_dsh_session_event(ev: &Value) -> MappedUpdate {
    let ty = ev.get("type").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    if ty.contains("tool") && (ty.contains("result") || ty.contains("end") || ty.contains("output")) {
        let id = first_str(ev, &["toolCallId", "tool_call_id", "callId", "id"]).unwrap_or("tool").to_string();
        let name = first_str(ev, &["toolName", "name"]).unwrap_or("tool").to_string();
        let ok = ev.get("ok").and_then(Value::as_bool).unwrap_or(true)
            && ev.get("is_error").and_then(Value::as_bool) != Some(true)
            && ev.get("error").map_or(true, Value::is_null);
        let text = display_value(
            ev.get("result").or_else(|| ev.get("output")).or_else(|| ev.get("error")).or_else(|| ev.get("content")).unwrap_or(&Value::Null),
        );
        MappedUpdate::ToolResult { id, name, ok, text }
    } else if ty.contains("tool") && (ty.contains("call") || ty.contains("start") || ty.contains("use")) {
        let id = first_str(ev, &["toolCallId", "tool_call_id", "callId", "id"]).unwrap_or("tool").to_string();
        let name = first_str(ev, &["toolName", "name"]).unwrap_or("tool").to_string();
        let args = ev.get("args").or_else(|| ev.get("arguments")).or_else(|| ev.get("input")).unwrap_or(&Value::Null);
        MappedUpdate::ToolCall { id, name, args: args_object(args) }
    } else if ty.contains("thinking") || ty.contains("reasoning") {
        MappedUpdate::Thought(display_value(ev.get("text").or_else(|| ev.get("delta")).or_else(|| ev.get("content")).unwrap_or(&Value::Null)))
    } else if ty.contains("text") || ty.contains("delta") || ty.contains("assistant") || ty.contains("message") {
        MappedUpdate::Message(display_value(ev.get("text").or_else(|| ev.get("delta")).or_else(|| ev.get("content")).unwrap_or(&Value::Null)))
    } else {
        MappedUpdate::Other
    }
}

fn emit_mapped_update(
    mapped: MappedUpdate,
    text_acc: &mut String,
    reasoning: &mut String,
    tool_starts: &mut HashMap<String, u64>,
    result_seen: &mut HashSet<String>,
    tx: &mpsc::UnboundedSender<Value>,
) {
    match mapped {
        MappedUpdate::Message(t) => {
            if !t.is_empty() {
                if text_acc.len() < 400_000 {
                    text_acc.push_str(&t);
                }
            }
        }
        MappedUpdate::Thought(t) => {
            if !t.is_empty() && reasoning.len() < 80_000 {
                reasoning.push_str(&t);
            }
        }
        MappedUpdate::ToolCall { id, name, args } => {
            tool_starts.entry(id.clone()).or_insert_with(now_ms);
            let _ = tx.send(json!({"type": "tool_call", "id": id, "round": 1, "name": name, "args": args}));
        }
        MappedUpdate::ToolResult { id, name, ok, text } => {
            let dedup_key = format!("{id}|{ok}|{:016x}", fnv1a(&text));
            if result_seen.insert(dedup_key) {
                let ms = tool_starts.get(&id).map(|start| now_ms().saturating_sub(*start)).unwrap_or(0);
                let _ = tx.send(json!({
                    "type": "tool_result",
                    "id": id,
                    "round": 1,
                    "name": name,
                    "ok": ok,
                    "result_truncated": truncate_chars(&text, MAX_TRACE_TEXT),
                    "ms": ms
                }));
            }
        }
        MappedUpdate::Plan(v) => {
            let summary = truncate_chars(&display_value(&v), 4000);
            if !summary.is_empty() && reasoning.len() < 80_000 {
                reasoning.push_str(&format!("\n[plan]\n{summary}\n"));
            }
        }
        MappedUpdate::Other => {}
    }
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ───────────────────────────── 反向请求处理（审批中心） ─────────────────────────────

fn permission_options_from_params(params: &Value) -> Value {
    let mut out = Vec::new();
    if let Some(arr) = params.get("options").and_then(Value::as_array) {
        for o in arr {
            let id = o
                .get("optionId")
                .and_then(Value::as_str)
                .or_else(|| o.get("id").and_then(Value::as_str))
                .or_else(|| o.as_str());
            if let Some(id) = id.filter(|s| !s.is_empty()) {
                let label = o
                    .get("label")
                    .and_then(Value::as_str)
                    .or_else(|| o.get("name").and_then(Value::as_str))
                    .or_else(|| o.get("title").and_then(Value::as_str))
                    .or_else(|| o.get("kind").and_then(Value::as_str))
                    .unwrap_or(id);
                out.push(json!({"id": id, "label": label}));
            }
        }
    }
    if out.is_empty() {
        out.push(json!({"id": "allow", "label": "允许"}));
        out.push(json!({"id": "reject", "label": "拒绝"}));
    }
    Value::Array(out)
}

fn question_options_from_params(params: &Value) -> Value {
    let raw_opts = params
        .get("options")
        .and_then(Value::as_array)
        .or_else(|| params.get("questions").and_then(Value::as_array).and_then(|a| a.first()).and_then(|q| q.get("options")).and_then(Value::as_array));
    let mut out = Vec::new();
    if let Some(arr) = raw_opts {
        for o in arr {
            if let Some(s) = o.as_str() {
                if !s.is_empty() {
                    out.push(json!({"id": s, "label": s}));
                }
            } else if o.is_object() {
                let label = first_str(o, &["label", "title", "name", "text", "description", "value", "id"]).unwrap_or("");
                let id = first_str(o, &["id", "value", "optionId", "label"]).unwrap_or(label);
                if !id.is_empty() {
                    out.push(json!({"id": id, "label": if label.is_empty() { id } else { label }}));
                }
            }
        }
    }
    if out.is_empty() {
        out = vec![
            json!({"id": "确认", "label": "确认 / 继续"}),
            json!({"id": "是", "label": "是"}),
            json!({"id": "否", "label": "否"}),
        ];
    }
    out.push(json!({"id": "__cancel__", "label": "取消"}));
    Value::Array(out)
}

#[derive(Clone)]
struct MonitorOpts {
    approval_policy: String,
    permission_mode: String,
    auto_approve: bool,
    secret: String,
}

fn handle_server_request(
    frame: &Value,
    sid: &str,
    client: &RpcClient,
    cancel_flag: &Arc<AtomicBool>,
    opts: &MonitorOpts,
) {
    let method = frame.get("method").and_then(Value::as_str).unwrap_or("").to_string();
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
    let client_c = client.clone();
    let cancel_c = cancel_flag.clone();
    let session_c = sid.to_string();
    let opts_c = opts.clone();

    match method.as_str() {
        "approval/request" => {
            tokio::spawn(async move {
                let auto = opts_c.auto_approve
                    || (opts_c.approval_policy == "never" && opts_c.permission_mode != "danger-full-access");
                let outcome = if auto {
                    "allowed-once".to_string()
                } else {
                    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
                    let tool = params.get("toolName").and_then(Value::as_str).unwrap_or("工具调用");
                    let title = format!("DSH 请求批准：{tool}");
                    approvals::create_interactive(
                        &session_c,
                        "approval",
                        &title,
                        params.clone(),
                        json!([
                            {"id": "allowed-once", "label": "允许一次"},
                            {"id": "rejected", "label": "拒绝"},
                            {"id": "cancelled", "label": "取消"}
                        ]),
                        tx,
                    );
                    match timeout(Duration::from_secs(APPROVAL_TIMEOUT_SECS), rx).await {
                        Ok(Ok(ans)) => match ans.as_str() {
                            "allowed-once" => "allowed-once".into(),
                            "cancelled" | "__cancel__" => "cancelled".into(),
                            _ => "rejected".into(),
                        },
                        _ => "cancelled".into(),
                    }
                };
                if cancel_c.load(Ordering::SeqCst) {
                    let _ = client_c.respond(&id, json!({"outcome": "cancelled"})).await;
                    return;
                }
                let _ = client_c.respond(&id, json!({"outcome": outcome})).await;
            });
        }
        "session/request_permission" => {
            tokio::spawn(async move {
                let opts_val = permission_options_from_params(&params);
                let allow_auto = if opts_c.approval_policy == "never" {
                    opts_val.as_array().and_then(|arr| {
                        arr.iter()
                            .filter_map(|o| o.get("id").and_then(Value::as_str))
                            .find(|id| id.to_ascii_lowercase().contains("allow_once"))
                            .or_else(|| {
                                arr.iter()
                                    .filter_map(|o| o.get("id").and_then(Value::as_str))
                                    .find(|id| id.to_ascii_lowercase().contains("allow"))
                            })
                            .map(str::to_string)
                    })
                } else {
                    None
                };
                let outcome_json = if let Some(opt_id) = allow_auto {
                    json!({"outcome": {"outcome": "selected", "optionId": opt_id}})
                } else {
                    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
                    approvals::create_interactive(
                        &session_c,
                        "permission",
                        "ACP 工具权限请求",
                        params.clone(),
                        opts_val,
                        tx,
                    );
                    let chosen = match timeout(Duration::from_secs(APPROVAL_TIMEOUT_SECS), rx).await {
                        Ok(Ok(ans)) if ans != "__cancel__" => Some(ans),
                        _ => None,
                    };
                    match chosen {
                        Some(opt_id) if !cancel_c.load(Ordering::SeqCst) => {
                            json!({"outcome": {"outcome": "selected", "optionId": opt_id}})
                        }
                        _ => json!({"outcome": {"outcome": "cancelled"}}),
                    }
                };
                let _ = client_c.respond(&id, outcome_json).await;
            });
        }
        "user-question/ask" => {
            tokio::spawn(async move {
                let options = question_options_from_params(&params);
                let qtext = params
                    .get("question")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        params.get("questions").and_then(Value::as_array).and_then(|a| a.first()).and_then(|q| {
                            q.get("question").and_then(Value::as_str).or_else(|| q.get("text").and_then(Value::as_str))
                        })
                    })
                    .unwrap_or("DSH 向你提问，请回答");
                let title = truncate_chars(qtext, 100);
                let (tx, rx) = tokio::sync::oneshot::channel::<String>();
                approvals::create_interactive(
                    &session_c,
                    "user_question",
                    &title,
                    params.clone(),
                    options,
                    tx,
                );
                let result = match timeout(Duration::from_secs(APPROVAL_TIMEOUT_SECS), rx).await {
                    Ok(Ok(ans)) if ans != "__cancel__" && !cancel_c.load(Ordering::SeqCst) => {
                        json!({"answer": ans, "answers": [{"answer": ans}]})
                    }
                    _ => json!({"cancelled": true}),
                };
                let _ = client_c.respond(&id, result).await;
            });
        }
        _ => {
            tokio::spawn(async move {
                let _ = client_c.respond_error(&id, -32601, &format!("unsupported client method: {method}")).await;
            });
        }
    }
}

fn update_session_id_shared(shared: &Arc<Mutex<MonitorShared>>, params: &Value) {
    if let Some(id) = extract_session_id(params) {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.session_id = Some(id);
    }
}

#[derive(Default)]
struct MonitorShared {
    done: bool,
    failed: Option<String>,
    finish_reason: Option<String>,
    final_response: Option<String>,
    text_acc: String,
    reasoning: String,
    session_id: Option<String>,
    stop_reason: Option<String>,
    stderr_tail: Vec<String>,
}

fn handle_notify_frame(
    method: &str,
    params: &Value,
    shared: &Arc<Mutex<MonitorShared>>,
    tx: &mpsc::UnboundedSender<Value>,
    tool_starts: &mut HashMap<String, u64>,
    result_seen: &mut HashSet<String>,
) {
    update_session_id_shared(shared, params);
    match method {
        "session/update" => {
            let update = params.get("update").unwrap_or(params);
            let mapped = map_acp_update(update);
            let mut m_text = String::new();
            let mut m_reason = String::new();
            emit_mapped_update(mapped.clone(), &mut m_text, &mut m_reason, tool_starts, result_seen, tx);
            let mut s2 = shared.lock().unwrap_or_else(|e| e.into_inner());
            if !m_text.is_empty() {
                s2.text_acc.push_str(&m_text);
            }
            if !m_reason.is_empty() {
                s2.reasoning.push_str(&m_reason);
            }
        }
        "session.query.completed" => {
            let final_response = first_str(params, &["finalResponse", "final_response", "answer", "text"]).map(str::to_string);
            let finish_reason = params
                .get("finishReason")
                .and_then(Value::as_str)
                .or_else(|| params.get("finish_reason").and_then(Value::as_str))
                .or_else(|| params.get("reason").and_then(|r| r.get("kind")).and_then(Value::as_str))
                .map(str::to_string);
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(fr) = final_response.filter(|t| !t.is_empty()) {
                s.final_response = Some(fr);
            }
            s.finish_reason = finish_reason;
            if s.finish_reason.as_deref() == Some("error") {
                s.failed = Some(params.to_string());
            }
            s.done = true;
        }
        "session.error" => {
            let msg = params
                .get("error")
                .map(display_value)
                .filter(|s| !s.is_empty())
                .or_else(|| params.get("message").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| params.to_string());
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            s.failed = Some(msg);
            s.done = true;
        }
        "session.event" => {
            let inner = params.get("event").or_else(|| params.get("data")).unwrap_or(params);
            let mapped = map_dsh_session_event(inner);
            let mut m_text = String::new();
            let mut m_reason = String::new();
            emit_mapped_update(mapped, &mut m_text, &mut m_reason, tool_starts, result_seen, tx);
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if !m_text.is_empty() {
                // 若为整段 message 而非增量，仅在尚无增量时作为兜底，避免重复。
                s.text_acc.push_str(&m_text);
            }
            if !m_reason.is_empty() {
                s.reasoning.push_str(&m_reason);
            }
        }
        "user-question.cancelled" | "session.status" => {}
        _ => {}
    }
}

fn spawn_rpc_monitor(
    kernel: Arc<Kernel>,
    sid: &str,
    client: &RpcClient,
    opts: MonitorOpts,
) -> (Arc<Mutex<MonitorShared>>, tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let rx = client.subscribe();
    let shared = Arc::new(Mutex::new(MonitorShared::default()));
    let (tx, writer) = spawn_trace_writer(kernel, sid.to_string());
    let shared_loop = shared.clone();
    let client_c = client.clone();
    let sid_c = sid.to_string();
    let cancel_flag = cancel_flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sid)
        .cloned()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    let monitor_handle = tokio::spawn(async move {
        let mut rx = rx;
        let mut tool_starts: HashMap<String, u64> = HashMap::new();
        let mut result_seen: HashSet<String> = HashSet::new();
        loop {
            let frame = match rx.recv().await {
                Ok(f) => f,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            match frame.get("_rpc").and_then(Value::as_str).unwrap_or("") {
                "stderr" => {
                    if let Some(line) = frame.get("text").and_then(Value::as_str) {
                        let clean = redact_secret(line, &opts.secret);
                        let mut s = shared_loop.lock().unwrap_or_else(|e| e.into_inner());
                        s.stderr_tail.push(clean);
                        if s.stderr_tail.len() > 30 {
                            s.stderr_tail.remove(0);
                        }
                    }
                }
                "exit" => {
                    let mut s = shared_loop.lock().unwrap_or_else(|e| e.into_inner());
                    if !s.done {
                        s.failed = Some("DSH 子进程 stdout 已关闭（进程退出或被终止）".to_string());
                        s.done = true;
                    }
                    break;
                }
                "notify" => {
                    let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
                    let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                    handle_notify_frame(method, &params, &shared_loop, &tx, &mut tool_starts, &mut result_seen);
                }
                "server_request" => {
                    handle_server_request(&frame, &sid_c, &client_c, &cancel_flag, &opts);
                }
                _ => {}
            }
        }
    });
    (shared, monitor_handle, writer)
}

async fn finish_monitor(monitor: tokio::task::JoinHandle<()>, writer: tokio::task::JoinHandle<()>) {
    monitor.abort();
    let _ = monitor.await;
    flush_trace_writer(writer).await;
}

fn redacted_stderr(shared: &Arc<Mutex<MonitorShared>>, secret: &str) -> String {
    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
    redact_secret(&s.stderr_tail.join("\n"), secret).chars().take(1200).collect()
}

fn sdk_finish_to_outcome(shared: &MonitorShared, new_sid: Option<String>, stderr: String, query_shape: &str) -> Option<TurnOutcome> {
    if let Some(msg) = &shared.failed {
        let is_bad = msg.contains("BAD_ANSWER");
        let code = if is_bad { "K502_DSH_BAD_ANSWER" } else { "K502_DSH_SESSION_ERROR" };
        let full = if is_bad {
            format!("DSH 返回 BAD_ANSWER：{msg}。未重发 prompt；请用 /compact 压缩会话或继续对话补充/修正你的回答。")
        } else {
            format!("DSH 会话执行错误：{msg}{}", if stderr.is_empty() { String::new() } else { format!("\nstderr: {stderr}") })
        };
        return Some(TurnOutcome {
            ok: false,
            answer: shared.final_response.clone().unwrap_or_default(),
            reasoning: shared.reasoning.clone(),
            status: "error".into(),
            needs_resume: false,
            turn_status: "error".into(),
            new_dsh_session_id: new_sid,
            error_code: Some(code.into()),
            error_message: Some(full),
            partial: false,
            extra: json!({"query_shape": query_shape}),
        });
    }
    if !shared.done {
        return None;
    }
    let fr = shared.finish_reason.as_deref().unwrap_or("");
    let final_text = shared
        .final_response
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| shared.text_acc.clone());
    if fr == "completed" || (fr.is_empty() && !final_text.is_empty()) {
        return Some(TurnOutcome::success(final_text, shared.reasoning.clone(), new_sid, json!({"query_shape": query_shape})));
    }
    let msg = format!("DSH 本轮未以 completed 结束（finishReason={fr}），未自动重发 prompt");
    Some(TurnOutcome {
        ok: false,
        answer: final_text,
        reasoning: shared.reasoning.clone(),
        status: if fr == "cancelled" { "stopped".into() } else { "error".into() },
        needs_resume: false,
        turn_status: if fr == "cancelled" { "cancelled".into() } else { "error".into() },
        new_dsh_session_id: new_sid,
        error_code: Some(if fr == "cancelled" { "K499_DSH_CANCELLED".into() } else { "K502_DSH_INCOMPLETE".into() }),
        error_message: Some(msg),
        partial: false,
        extra: json!({"query_shape": query_shape}),
    })
}

// ───────────────────────────── 统一轮次结果 ─────────────────────────────

struct TurnOutcome {
    ok: bool,
    answer: String,
    reasoning: String,
    status: String,
    needs_resume: bool,
    turn_status: String,
    new_dsh_session_id: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
    partial: bool,
    extra: Value,
}

impl TurnOutcome {
    fn success(answer: String, reasoning: String, new_dsh_session_id: Option<String>, extra: Value) -> Self {
        Self {
            ok: true,
            answer,
            reasoning,
            status: "done".into(),
            needs_resume: false,
            turn_status: "completed".into(),
            new_dsh_session_id,
            error_code: None,
            error_message: None,
            partial: false,
            extra,
        }
    }

    fn timeout(message: String) -> Self {
        Self {
            ok: false,
            answer: String::new(),
            reasoning: String::new(),
            status: "unknown".into(),
            needs_resume: true,
            turn_status: "unknown".into(),
            new_dsh_session_id: None,
            error_code: Some("K504_DSH_TIMEOUT".into()),
            error_message: Some(message),
            partial: false,
            extra: json!({}),
        }
    }

    fn cancelled(sdk_like: bool) -> Self {
        if sdk_like {
            Self {
                ok: false,
                answer: String::new(),
                reasoning: String::new(),
                status: "unknown".into(),
                needs_resume: true,
                turn_status: "unknown".into(),
                new_dsh_session_id: None,
                error_code: Some("K499_DSH_CANCELLED".into()),
                error_message: Some("已终止本地 runtime；远端/落盘进度未知，可用「恢复会话 (session/resume)」继续查看，不会自动重发上一条 prompt".into()),
                partial: false,
                extra: json!({"cancelled": true}),
            }
        } else {
            Self {
                ok: false,
                answer: String::new(),
                reasoning: String::new(),
                status: "stopped".into(),
                needs_resume: false,
                turn_status: "cancelled".into(),
                new_dsh_session_id: None,
                error_code: Some("K499_DSH_CANCELLED".into()),
                error_message: Some("已取消并终止 DSH 子进程；未自动重发同一 prompt".into()),
                partial: false,
                extra: json!({"cancelled": true}),
            }
        }
    }

    fn error(code: &str, message: String) -> Self {
        Self {
            ok: false,
            answer: String::new(),
            reasoning: String::new(),
            status: "error".into(),
            needs_resume: false,
            turn_status: "error".into(),
            new_dsh_session_id: None,
            error_code: Some(code.into()),
            error_message: Some(message),
            partial: false,
            extra: json!({}),
        }
    }

    fn timeout_message(timeout_secs: u64) -> String {
        format!(
            "DSH 协议超时不等于回滚，已终止子进程，**未自动重发同一 prompt**；可点击恢复会话后用 session/resume 检查落盘事件（超时 {timeout_secs}s）"
        )
    }
}

// ───────────────────────────── Headless 模式 ─────────────────────────────

#[derive(Default, Debug)]
struct HeadlessAcc {
    session_id: Option<String>,
    text_parts: Vec<String>,
    reasoning: String,
    final_text: Option<String>,
    saw_final: bool,
    reason_kind: Option<String>,
    reason_explicit_null: bool,
    auto_review_error: Option<String>,
    error_message: Option<String>,
    tool_starts: HashMap<String, u64>,
}

#[derive(Debug)]
struct HeadlessVerdict {
    ok: bool,
    partial: bool,
    code: Option<&'static str>,
    message: Option<String>,
}

fn reason_kind_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => v.get("kind").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

fn apply_headless_event(acc: &mut HeadlessAcc, v: &Value) -> Vec<Value> {
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    if let Some(sid) = extract_session_id(v) {
        acc.session_id = Some(sid);
    }
    match ty {
        "session" => Vec::new(),
        "status" => {
            // DSH 0.2.x：turn/end 的 reason 在 status 事件里，final 仅携带 {type:"final", text}。
            if v.get("phase").and_then(Value::as_str) == Some("turn_end") {
                if let Some(rk) = v.get("reason").and_then(reason_kind_of) {
                    acc.reason_kind = Some(rk);
                }
            }
            Vec::new()
        }
        "text" => {
            if let Some(t) = v.get("text").and_then(Value::as_str).or_else(|| v.get("delta").and_then(Value::as_str)) {
                acc.text_parts.push(t.to_string());
            }
            Vec::new()
        }
        "thinking" => {
            if let Some(t) = first_str(v, &["text", "thinking", "delta"]) {
                if acc.reasoning.len() < 80_000 {
                    acc.reasoning.push_str(t);
                }
            }
            Vec::new()
        }
        "tool_call" => {
            let id = first_str(v, &["id", "toolCallId", "tool_call_id", "callId"]).unwrap_or("tool").to_string();
            let name = first_str(v, &["name", "toolName", "title"])
                .or_else(|| v.get("tool").and_then(Value::as_str))
                .or_else(|| v.get("tool").and_then(|t| t.get("name")).and_then(Value::as_str))
                .unwrap_or("tool")
                .to_string();
            acc.tool_starts.insert(id.clone(), now_ms());
            let raw_args = v.get("args").or_else(|| v.get("arguments")).or_else(|| v.get("input")).unwrap_or(&Value::Null);
            vec![json!({"type": "tool_call", "id": id, "round": 1, "name": name, "args": args_object(raw_args)})]
        }
        "tool_result" => {
            let id = first_str(v, &["id", "toolCallId", "tool_call_id", "callId"]).unwrap_or("tool").to_string();
            let name = first_str(v, &["name", "toolName"]).unwrap_or("tool").to_string();
            let err_val = v.get("error").filter(|e| !e.is_null() && **e != json!(""));
            let err_serialized = err_val.map(|e| display_value(e)).unwrap_or_default();
            let review_err = if err_serialized.contains("AUTO_REVIEW_DENIED") {
                Some("AUTO_REVIEW_DENIED".to_string())
            } else if err_serialized.contains("AUTO_REVIEW_FAILED") {
                Some("AUTO_REVIEW_FAILED".to_string())
            } else {
                None
            };
            let status_err = matches!(v.get("status").and_then(Value::as_str), Some("error" | "failed" | "cancelled"));
            let mut ok = v.get("ok").and_then(Value::as_bool).unwrap_or(true)
                && !status_err
                && v.get("is_error").and_then(Value::as_bool) != Some(true)
                && err_val.is_none();
            if review_err.is_some() {
                ok = false;
                acc.auto_review_error = review_err.clone();
            }
            let result_val = v.get("result").or_else(|| v.get("output")).or_else(|| v.get("content")).unwrap_or(&Value::Null);
            let body = if !err_serialized.is_empty() {
                format!("{err_serialized}\n{}", display_value(result_val))
            } else {
                display_value(result_val)
            };
            let ms = v
                .get("ms")
                .or_else(|| v.get("durationMs"))
                .and_then(Value::as_u64)
                .or_else(|| acc.tool_starts.get(&id).map(|s| now_ms().saturating_sub(*s)))
                .unwrap_or(0);
            vec![json!({
                "type": "tool_result",
                "id": id,
                "round": 1,
                "name": name,
                "ok": ok,
                "result_truncated": truncate_chars(&body, MAX_TRACE_TEXT),
                "ms": ms
            })]
        }
        "final" => {
            acc.saw_final = true;
            if matches!(v.get("reason"), Some(Value::Null)) {
                acc.reason_explicit_null = true;
            }
            if let Some(rk) = v.get("reason").and_then(reason_kind_of) {
                acc.reason_kind = Some(rk);
            }
            for key in ["text", "answer", "response", "finalResponse"] {
                if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    acc.final_text = Some(s.to_string());
                    break;
                }
            }
            if acc.final_text.is_none() {
                if let Some(ft) = v.get("final").and_then(|f| first_str(f, &["text", "answer", "finalResponse"])) {
                    acc.final_text = Some(ft.to_string());
                }
            }
            Vec::new()
        }
        "error" => {
            acc.error_message = Some(
                v.get("error")
                    .map(display_value)
                    .filter(|s| !s.is_empty())
                    .or_else(|| v.get("message").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| v.to_string()),
            );
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn headless_verdict(acc: &HeadlessAcc, exit_code: Option<i32>, stderr: &str) -> HeadlessVerdict {
    if let Some(review) = &acc.auto_review_error {
        return HeadlessVerdict {
            ok: false,
            partial: true,
            code: Some("K502_DSH_AUTO_REVIEW"),
            message: Some(format!("DSH 自动审查未通过（{review}），即使进程退出码为 0 也不视为全成功；请检查工具拒绝原因后手动调整任务，未自动重发 prompt")),
        };
    }
    let legacy_completed = !acc.reason_explicit_null
        && acc.reason_kind.is_none()
        && acc.error_message.is_none()
        && acc.final_text.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
    let hard_ok = exit_code == Some(0) && acc.saw_final && (acc.reason_kind.as_deref() == Some("completed") || legacy_completed);
    if hard_ok {
        return HeadlessVerdict { ok: true, partial: false, code: None, message: None };
    }
    let mut msg = format!(
        "headless 未满足成功硬判据（要求 exit==0 且收到 final 且 reason.kind==completed）：exit={exit_code:?}, saw_final={}, reason.kind={:?}",
        acc.saw_final, acc.reason_kind
    );
    if let Some(em) = &acc.error_message {
        msg.push_str(&format!("；DSH error: {em}"));
    }
    if !stderr.trim().is_empty() {
        msg.push_str(&format!("；stderr: {}", stderr.trim().chars().take(800).collect::<String>()));
    }
    let lower = msg.to_ascii_lowercase();
    if lower.contains("preset") && (lower.contains("conflict") || lower.contains("mismatch") || lower.contains("bound") || lower.contains("session")) {
        msg.push_str("（检测到 session preset 冲突类错误：请更换 worktree（cwd）或新建 DSH 会话，避免与原 session 绑定的 preset 冲突）");
    }
    HeadlessVerdict { ok: false, partial: false, code: Some("K502_DSH_HEADLESS_INCOMPLETE"), message: Some(msg) }
}

async fn run_headless(
    kernel: &Arc<Kernel>,
    sid: &str,
    cfg: &Value,
    sess: &Value,
    effective_prompt: &str,
    cancel_flag: &Arc<AtomicBool>,
) -> TurnOutcome {
    let timeout_secs = session_timeout(sess, cfg);
    let cwd = sess.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(".");
    let (program, prefix_args) = launcher_base(cfg).await;
    let extended = headless_extended_flags(&program, &prefix_args).await;
    if !extended {
        let pm = sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write");
        let ap = sess.get("approval_policy").and_then(Value::as_str).unwrap_or("never");
        let preset = sess.get("agent_preset").and_then(Value::as_str).unwrap_or("standard");
        let extra_dirs: Vec<String> = str_vec(sess.get("add_dirs")).into_iter().chain(str_vec(cfg.get("add_dirs"))).collect();
        if pm != "workspace-write" || ap != "never" || preset != "standard" || !extra_dirs.is_empty() {
            return TurnOutcome::error(
                "K409_DSH_HEADLESS_UNSUPPORTED_FLAGS",
                format!(
                    "本机 DSH 的 headless 不支持 --permission-mode/--approval-policy/--add-dir/--agent-preset 参数（当前请求：permission={pm}, approval={ap}, preset={preset}, add_dirs={}）。为免静默放宽权限已拒绝执行：请改用默认 workspace-write + never + standard，或切换到 sdk/acp 模式，或升级 DSH。",
                    extra_dirs.len()
                ),
            );
        }
    }
    let prompt_arg_mode = cfg.get("prompt_arg").and_then(Value::as_bool).unwrap_or(false)
        || sess.get("prompt_arg").and_then(Value::as_bool).unwrap_or(false);
    let mut args = prefix_args;
    args.extend(build_headless_args(
        cfg,
        sess,
        if prompt_arg_mode { Some(effective_prompt) } else { None },
        extended,
    ));
    let envs = build_envs(cfg, sid);
    let (secret, _) = resolve_api_key(cfg);

    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .current_dir(cwd);
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return TurnOutcome::error(
                "K503_DSH_SPAWN",
                format!("启动 DSH headless 失败（{program}）: {e}。请确认已安装并配置 dsh_bin 或 node_bin + dsh_entry，安装命令：{INSTALL_CMD}"),
            );
        }
    };
    let pid = child.id();
    if let Some(p) = pid {
        running_pids().lock().unwrap_or_else(|e| e.into_inner()).insert(sid.to_string(), p);
    }
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let Some(stdout) = stdout else {
        if let Some(p) = pid {
            kill_pid_tree(p).await;
        }
        return TurnOutcome::error("K503_DSH_SPAWN", "无法取得 headless stdout 管道".into());
    };

    // stdin 独立任务写入并关闭，避免 prompt 较大时子进程边写 stdout 边读 stdin 形成管道互锁。
    if !prompt_arg_mode {
        let prompt_bytes = effective_prompt.as_bytes().to_vec();
        tokio::spawn(async move {
            if let Some(mut w) = stdin.take() {
                let _ = w.write_all(&prompt_bytes).await;
                let _ = w.flush().await;
            }
        });
    } else {
        drop(stdin.take());
    }

    let stderr_buf = Arc::new(Mutex::new(Vec::<String>::new()));
    let stderr_buf_task = stderr_buf.clone();
    let stderr_handle = tokio::spawn(async move {
        if let Some(se) = stderr_pipe {
            let mut lines = BufReader::new(se).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut buf = stderr_buf_task.lock().unwrap_or_else(|e| e.into_inner());
                buf.push(line.chars().take(800).collect());
                if buf.len() > 40 {
                    buf.remove(0);
                }
            }
        }
    });

    let (tx, writer) = spawn_trace_writer(kernel.clone(), sid.to_string());
    let mut lines = BufReader::new(stdout).lines();
    let mut acc = HeadlessAcc::default();
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut cancelled = false;
    let mut timed_out = false;

    'read_loop: loop {
        tokio::select! {
            _ = tick.tick() => {
                if cancel_flag.load(Ordering::SeqCst) {
                    cancelled = true;
                    break 'read_loop;
                }
                if Instant::now() >= deadline {
                    timed_out = true;
                    break 'read_loop;
                }
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                            for ev in apply_headless_event(&mut acc, &v) {
                                let _ = tx.send(ev);
                            }
                        }
                    }
                    Ok(None) | Err(_) => break 'read_loop,
                }
            }
        }
    }
    drop(tx);

    if cancelled || timed_out || cancel_flag.load(Ordering::SeqCst) {
        if let Some(p) = pid {
            kill_pid_tree(p).await;
        }
        let _ = child.kill().await;
        let _ = timeout(Duration::from_secs(3), child.wait()).await;
    } else {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            timed_out = true;
        } else {
            match timeout(remain, child.wait()).await {
                Ok(Ok(_)) => {}
                _ => {
                    timed_out = true;
                    if let Some(p) = pid {
                        kill_pid_tree(p).await;
                    }
                    let _ = child.kill().await;
                }
            }
        }
    }
    flush_trace_writer(writer).await;
    stderr_handle.abort();
    running_pids().lock().unwrap_or_else(|e| e.into_inner()).remove(sid);

    let stderr_text = redact_secret(
        &stderr_buf.lock().unwrap_or_else(|e| e.into_inner()).join("\n"),
        &secret,
    );
    if cancelled || cancel_flag.load(Ordering::SeqCst) {
        let mut out = TurnOutcome::cancelled(false);
        out.new_dsh_session_id = acc.session_id.clone();
        return out;
    }
    if timed_out {
        let mut out = TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs));
        out.new_dsh_session_id = acc.session_id.clone();
        return out;
    }

    let exit_code = child.try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1));
    let verdict = headless_verdict(&acc, exit_code, &stderr_text);
    let answer = acc.final_text.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| acc.text_parts.concat());
    if verdict.ok {
        TurnOutcome::success(answer, acc.reasoning, acc.session_id, json!({"exit_code": exit_code}))
    } else {
        TurnOutcome {
            ok: false,
            answer,
            reasoning: acc.reasoning,
            status: "error".into(),
            needs_resume: false,
            turn_status: "error".into(),
            new_dsh_session_id: acc.session_id,
            error_code: verdict.code.map(str::to_string),
            error_message: verdict.message,
            partial: verdict.partial,
            extra: json!({"exit_code": exit_code}),
        }
    }
}

// ───────────────────────────── SDK / sdk-preset 模式 ─────────────────────────────

fn session_timeout(sess: &Value, cfg: &Value) -> u64 {
    sess.get("timeout_secs")
        .and_then(Value::as_u64)
        .or_else(|| cfg.get("timeout_secs").and_then(Value::as_u64))
        .unwrap_or(900)
        .clamp(1, 86400)
}

fn query_params(dsid: Option<&str>, cwd: &str, prompt: &str, shape: &str) -> Value {
    let mut obj = Map::new();
    if let Some(id) = dsid.filter(|s| !s.is_empty()) {
        obj.insert("sessionId".into(), json!(id));
    }
    obj.insert("cwd".into(), json!(cwd));
    match shape {
        "input" => {
            obj.insert("input".into(), json!(prompt));
        }
        _ => {
            obj.insert("contentBlocks".into(), json!([{"type": "text", "text": prompt}]));
        }
    }
    Value::Object(obj)
}

fn extract_immediate_query_completion(result: &Value) -> bool {
    if result.get("finalResponse").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false)
        || result.get("finishReason").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false)
    {
        return true;
    }
    result.get("result")
        .map(|inner| extract_immediate_query_completion(inner))
        .unwrap_or(false)
}

fn apply_query_response_result(shared: &Arc<Mutex<MonitorShared>>, resp: &Value) -> Option<String> {
    let result = resp.get("result").unwrap_or(resp);
    let mut sid = extract_session_id(result);
    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(id) = sid.take() {
        s.session_id = Some(id);
    }
    sid = s.session_id.clone();
    if let Some(fr) = first_str(result, &["finalResponse", "final_response", "answer", "text"]) {
        s.final_response = Some(fr.to_string());
    }
    if let Some(reason) = first_str(result, &["finishReason", "finish_reason"]) {
        s.finish_reason = Some(reason.to_string());
    }
    if s.final_response.is_some() || s.finish_reason.is_some() {
        if s.finish_reason.is_none() {
            s.finish_reason = Some("completed".into());
        }
        s.done = true;
    }
    sid
}

async fn run_sdk_query(
    kernel: &Arc<Kernel>,
    sid: &str,
    client: &RpcClient,
    cfg: &Value,
    sess: &Value,
    prompt: &str,
    cancel_flag: &Arc<AtomicBool>,
) -> TurnOutcome {
    let timeout_secs = session_timeout(sess, cfg);
    let cwd = sess.get("cwd").and_then(Value::as_str).unwrap_or(".");
    let mut dsid = sess.get("dsh_session_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let (secret, _) = resolve_api_key(cfg);
    let opts = MonitorOpts {
        approval_policy: sess.get("approval_policy").and_then(Value::as_str).unwrap_or("never").into(),
        permission_mode: sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write").into(),
        auto_approve: cfg.get("auto_approve").and_then(Value::as_bool).unwrap_or(false)
            || sess.get("auto_approve").and_then(Value::as_bool).unwrap_or(false),
        secret: secret.clone(),
    };
    let (shared, monitor_handle, writer) = spawn_rpc_monitor(kernel.clone(), sid, client, opts);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let query_timeout = Duration::from_secs(timeout_secs + 30);
    let mut query_shape = "contentBlocks";

    let params0 = query_params(dsid.as_deref(), cwd, prompt, "contentBlocks");
    let mut query_task = tokio::spawn({
        let c = client.clone();
        let p = params0;
        async move { c.request("session/query", p, query_timeout).await }
    });

    enum FirstStage {
        Response(Result<Result<Value, String>, tokio::task::JoinError>),
        Done,
        Cancelled,
        TimedOut,
    }

    let mut first_stage = loop {
        tokio::select! {
            r = &mut query_task => break FirstStage::Response(r),
            _ = tick.tick() => {
                if cancel_flag.load(Ordering::SeqCst) {
                    break FirstStage::Cancelled;
                }
                if Instant::now() >= deadline {
                    break FirstStage::TimedOut;
                }
                if shared.lock().unwrap_or_else(|e| e.into_inner()).done {
                    break FirstStage::Done;
                }
            }
        }
    };

    // 仅当服务端以 -32602 明确拒绝参数（未执行 prompt）时允许一次备选形状兼容。
    if let FirstStage::Response(Ok(Ok(resp))) = &first_stage {
        if let Some(e) = response_error(resp) {
            if e.0 == -32602 {
                query_shape = "input";
                tracing::info!(session = %sid, shape = "input", "DSH session/query 返回 -32602，使用 input 兼容参数形状重试一次（参数未执行）");
                let params1 = query_params(dsid.as_deref(), cwd, prompt, "input");
                query_task = tokio::spawn({
                    let c = client.clone();
                    async move { c.request("session/query", params1, query_timeout).await }
                });
                first_stage = loop {
                    tokio::select! {
                        r = &mut query_task => break FirstStage::Response(r),
                        _ = tick.tick() => {
                            if cancel_flag.load(Ordering::SeqCst) {
                                break FirstStage::Cancelled;
                            }
                            if Instant::now() >= deadline {
                                break FirstStage::TimedOut;
                            }
                            if shared.lock().unwrap_or_else(|e| e.into_inner()).done {
                                break FirstStage::Done;
                            }
                        }
                    }
                };
            }
        }
    }

    match first_stage {
        FirstStage::Cancelled => {
            query_task.abort();
            drop_rpc_client(sid, true).await;
            finish_monitor(monitor_handle, writer).await;
            return TurnOutcome::cancelled(true);
        }
        FirstStage::TimedOut => {
            query_task.abort();
            drop_rpc_client(sid, true).await;
            finish_monitor(monitor_handle, writer).await;
            return TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs));
        }
        FirstStage::Done => {
            query_task.abort();
            let new_sid = shared.lock().unwrap_or_else(|e| e.into_inner()).session_id.clone().or(dsid);
            let stderr = redacted_stderr(&shared, &secret);
            let out = {
                let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                sdk_finish_to_outcome(&s, new_sid, stderr, query_shape)
            };
            finish_monitor(monitor_handle, writer).await;
            return out.unwrap_or_else(|| TurnOutcome::error("K502_DSH_INCOMPLETE", "DSH 会话未正常完成".into()));
        }
        FirstStage::Response(Err(join_err)) => {
            finish_monitor(monitor_handle, writer).await;
            return TurnOutcome::error("K502_DSH_RPC", format!("DSH session/query 请求任务异常: {join_err}"));
        }
        FirstStage::Response(Ok(Err(e))) => {
            finish_monitor(monitor_handle, writer).await;
            let is_timeout = e.contains("超时");
            if is_timeout {
                drop_rpc_client(sid, true).await;
                return TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs));
            }
            return TurnOutcome::error("K502_DSH_RPC", format!("DSH session/query RPC 失败（未自动重发 prompt）: {e}"));
        }
        FirstStage::Response(Ok(Ok(resp))) => {
            if let Some((code, msg)) = response_error(&resp) {
                let full = format!("DSH session/query 返回错误 {code}: {msg}（未自动重发 prompt）");
                let is_bad = msg.contains("BAD_ANSWER") || full.contains("BAD_ANSWER");
                let mut out = TurnOutcome::error(
                    if is_bad { "K502_DSH_BAD_ANSWER" } else { "K502_DSH_QUERY_ERROR" },
                    if is_bad {
                        format!("{full}；请用 /compact 或继续对话补充修正后重试。")
                    } else {
                        full
                    },
                );
                out.new_dsh_session_id = dsid.clone();
                finish_monitor(monitor_handle, writer).await;
                return out;
            }
            if let Some(id) = apply_query_response_result(&shared, &resp) {
                dsid = Some(id);
            }
        }
    }

    // 请求已被接受但尚未给出最终结果：可选 session/wait 辅助收尾，同时持续消费通知直到 session.query.completed。
    let mut wait_finished = dsid.is_none();
    let mut wait_task = if let Some(id) = &dsid {
        let c = client.clone();
        let id = id.clone();
        Some(tokio::spawn(async move {
            c.request("session/wait", json!({"sessionId": id}), Duration::from_secs(timeout_secs + 10)).await
        }))
    } else {
        None
    };
    let mut final_out: Option<TurnOutcome> = None;

    loop {
        tokio::select! {
            _ = tick.tick() => {
                if cancel_flag.load(Ordering::SeqCst) {
                    final_out = Some(TurnOutcome::cancelled(true));
                    break;
                }
                if Instant::now() >= deadline {
                    final_out = Some(TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs)));
                    break;
                }
                let out = {
                    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if s.done {
                        let nsid = s.session_id.clone().or(dsid.clone());
                        let stderr = redacted_stderr(&shared, &secret);
                        sdk_finish_to_outcome(&s, nsid, stderr, query_shape)
                    } else {
                        None
                    }
                };
                if out.is_some() {
                    final_out = out;
                    break;
                }
                if client.is_dead() {
                    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    final_out = Some(TurnOutcome::error("K502_DSH_EXIT", format!("DSH 子进程意外退出：{}", s.failed.clone().unwrap_or_default())));
                    break;
                }
            }
            res = async {
                match wait_task.as_mut() {
                    Some(h) => Some(h.await),
                    None => None,
                }
            }, if !wait_finished => {
                wait_finished = true;
                if let Some(Ok(Ok(w))) = res {
                    if response_error(&w).map(|(c, _)| c != -32601).unwrap_or(false) || response_error(&w).is_none() {
                        apply_query_response_result(&shared, &w);
                    }
                }
                let out = {
                    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if s.done {
                        let nsid = s.session_id.clone().or(dsid.clone());
                        sdk_finish_to_outcome(&s, nsid, String::new(), query_shape)
                    } else { None }
                };
                if out.is_some() {
                    final_out = out;
                    break;
                }
            }
        }
    }

    if let Some(h) = wait_task.take() {
        if !wait_finished {
            h.abort();
        }
    }
    let needs_kill = final_out.as_ref().map(|o| o.turn_status == "unknown" || o.status == "stopped").unwrap_or(false);
    let mut out = final_out.unwrap_or_else(|| TurnOutcome::error("K502_DSH_INCOMPLETE", "DSH 会话未正常收敛".into()));
    if let Some(sid_in_state) = shared.lock().unwrap_or_else(|e| e.into_inner()).session_id.clone() {
        out.new_dsh_session_id = Some(sid_in_state);
    }
    finish_monitor(monitor_handle, writer).await;
    if needs_kill || out.turn_status == "unknown" || out.error_code.as_deref() == Some("K499_DSH_CANCELLED") {
        drop_rpc_client(sid, true).await;
    }
    out
}

async fn run_sdk_mode(
    kernel: &Arc<Kernel>,
    sid: &str,
    cfg: &Value,
    sess: &Value,
    prompt: &str,
    cancel_flag: &Arc<AtomicBool>,
) -> TurnOutcome {
    let mode = sess.get("mode").and_then(Value::as_str).unwrap_or("sdk");
    let (client, fresh, generation) = match get_rpc_client(sid, mode, cfg, sess).await {
        Ok(v) => v,
        Err(e) => {
            return TurnOutcome::error(
                "K503_DSH_SPAWN",
                format!("启动 DSH {mode} runtime 失败: {e}。安装命令：{INSTALL_CMD}；也可配置 dsh_bin 或 node_bin + dsh_entry"),
            );
        }
    };
    if let Err(e) = ensure_sdk_initialized(&client, sid, generation).await {
        drop_rpc_client(sid, true).await;
        return TurnOutcome::error("K502_DSH_INIT", e);
    }

    let mut dsid = sess.get("dsh_session_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let need_resume = dsid.is_some() && (fresh || sess.get("needs_resume").and_then(Value::as_bool).unwrap_or(false));
    let mut resume_note = None;
    if need_resume {
        if let Some(id) = &dsid {
            let pm = sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write");
            match client.request("session/resume", json!({"sessionId": id, "permissionMode": pm}), Duration::from_secs(30)).await {
                Ok(resp) => {
                    if let Some((code, msg)) = response_error(&resp) {
                        resume_note = Some(format!("session/resume 返回 {code}: {msg}；后续 session/query 仍将携带 sessionId 尝试续跑"));
                    } else if let Some(new_id) = extract_session_id(resp.get("result").unwrap_or(&resp)) {
                        dsid = Some(new_id);
                    }
                }
                Err(e) => {
                    resume_note = Some(format!("session/resume 调用失败: {e}；后续 session/query 仍将携带 sessionId 尝试续跑（不会重发旧 prompt）"));
                }
            }
            update_session(sid, |s| s["dsh_session_id"] = json!(dsid));
            push_trace(
                kernel,
                sid,
                json!({"type": "tool_result", "id": format!("resume-{}", rand_hex(3)), "round": 1, "name": "session/resume", "ok": resume_note.is_none(), "result_truncated": resume_note.clone().unwrap_or_else(|| format!("session/resume 成功 ({})", dsid.clone().unwrap_or_default())), "ms": 0}),
            )
            .await;
        }
    }

    let mut sess_for_query = sess.clone();
    sess_for_query["dsh_session_id"] = json!(dsid);
    let mut out = run_sdk_query(kernel, sid, &client, cfg, &sess_for_query, prompt, cancel_flag).await;
    if let Some(note) = resume_note {
        let mut extra = out.extra.clone();
        extra["resume_note"] = json!(note);
        out.extra = extra;
    }
    out
}

// ───────────────────────────── ACP 模式 ─────────────────────────────

async fn run_acp_mode(
    kernel: &Arc<Kernel>,
    sid: &str,
    cfg: &Value,
    sess: &Value,
    prompt: &str,
    cancel_flag: &Arc<AtomicBool>,
) -> TurnOutcome {
    let timeout_secs = session_timeout(sess, cfg);
    let cwd = sess.get("cwd").and_then(Value::as_str).unwrap_or(".");
    let (client, _fresh, generation) = match get_rpc_client(sid, "acp", cfg, sess).await {
        Ok(v) => v,
        Err(e) => return TurnOutcome::error("K503_DSH_SPAWN", format!("启动 DSH ACP 失败: {e}。安装命令：{INSTALL_CMD}")),
    };
    let (acp_sid, note) = match ensure_acp_session(sid, &client, generation, sess, cwd).await {
        Ok(v) => v,
        Err(e) => {
            drop_rpc_client(sid, true).await;
            return TurnOutcome::error("K502_DSH_ACP_INIT", e);
        }
    };
    update_session(sid, |s| s["dsh_session_id"] = json!(acp_sid));

    let (secret, _) = resolve_api_key(cfg);
    let opts = MonitorOpts {
        approval_policy: sess.get("approval_policy").and_then(Value::as_str).unwrap_or("never").into(),
        permission_mode: sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write").into(),
        auto_approve: cfg.get("auto_approve").and_then(Value::as_bool).unwrap_or(false),
        secret: secret.clone(),
    };
    let (shared, monitor_handle, writer) = spawn_rpc_monitor(kernel.clone(), sid, &client, opts);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut prompt_task = tokio::spawn({
        let c = client.clone();
        let session_id = acp_sid.clone();
        let text = prompt.to_string();
        async move {
            c.request(
                "session/prompt",
                json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
                Duration::from_secs(timeout_secs + 30),
            )
            .await
        }
    });

    let resp_opt: Option<Result<Result<Value, String>, tokio::task::JoinError>> = loop {
        tokio::select! {
            r = &mut prompt_task => break Some(r),
            _ = tick.tick() => {
                if cancel_flag.load(Ordering::SeqCst) {
                    break None;
                }
                if Instant::now() >= deadline {
                    break None;
                }
                if shared.lock().unwrap_or_else(|e| e.into_inner()).done {
                    break None;
                }
            }
        }
    };

    let cancelled_or_timeout = resp_opt.is_none();
    if cancelled_or_timeout {
        prompt_task.abort();
    }
    finish_monitor(monitor_handle, writer).await;

    if cancel_flag.load(Ordering::SeqCst) || (cancelled_or_timeout && cancel_flag.load(Ordering::SeqCst)) {
        let _ = client.notify("session/cancel", json!({"sessionId": acp_sid})).await;
        drop_rpc_client(sid, true).await;
        return TurnOutcome::cancelled(false);
    }
    if cancelled_or_timeout {
        drop_rpc_client(sid, true).await;
        return TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs));
    }

    let ok_outcome: Option<TurnOutcome> = {
        let s = shared.lock().unwrap_or_else(|e| e.into_inner());
        match &resp_opt {
            Some(Ok(Ok(resp))) => {
                let out = if let Some((code, msg)) = response_error(resp) {
                    TurnOutcome::error("K502_DSH_ACP_PROMPT", format!("ACP session/prompt 错误 {code}: {msg}（未自动重发 prompt）"))
                } else if let Some(reason) = s.finish_reason.as_deref().filter(|r| *r != "completed") {
                    let ans = s.final_response.clone().unwrap_or_else(|| s.text_acc.clone());
                    TurnOutcome {
                        ok: false,
                        answer: ans,
                        reasoning: s.reasoning.clone(),
                        status: if reason == "cancelled" { "stopped".into() } else { "error".into() },
                        needs_resume: false,
                        turn_status: if reason == "cancelled" { "cancelled".into() } else { "error".into() },
                        new_dsh_session_id: Some(acp_sid.clone()),
                        error_code: Some("K502_DSH_INCOMPLETE".into()),
                        error_message: Some(format!("DSH 活动结束原因为 {reason}（非 completed）")),
                        partial: false,
                        extra: json!({"note": note}),
                    }
                } else {
                    let result = resp.get("result").cloned().unwrap_or_else(|| resp.clone());
                    let stop = result.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                    let answer = s.final_response.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| s.text_acc.clone());
                    if stop == "cancelled" {
                        TurnOutcome::cancelled(false)
                    } else {
                        let mut extra = json!({"stopReason": stop, "acp_note": note});
                        if stop != "end_turn" {
                            extra["warning"] = json!(format!("ACP stopReason={stop}"));
                        }
                        TurnOutcome::success(answer, s.reasoning.clone(), Some(acp_sid.clone()), extra)
                    }
                };
                Some(out)
            }
            _ => None,
        }
    };
    if let Some(out) = ok_outcome {
        return out;
    }
    match resp_opt {
        Some(Ok(Err(e))) => {
            if e.contains("超时") {
                drop_rpc_client(sid, true).await;
                TurnOutcome::timeout(TurnOutcome::timeout_message(timeout_secs))
            } else {
                TurnOutcome::error("K502_DSH_RPC", format!("ACP session/prompt RPC 失败（未自动重发 prompt）: {e}"))
            }
        }
        _ => TurnOutcome::error("K502_DSH_ACP", "ACP session/prompt 未返回结果".into()),
    }
}

// ───────────────────────────── 斜杠命令与主入口 ─────────────────────────────

fn normalize_slash(input: &str) -> String {
    let s = input.trim();
    for (zh, en) in [("/压缩", "/compact"), ("/权限", "/permission"), ("/计划", "/plan"), ("/目标", "/goal")] {
        if s == zh {
            return en.to_string();
        }
        if let Some(rest) = s.strip_prefix(zh) {
            if rest.chars().next().map(char::is_whitespace).unwrap_or(false) {
                return format!("{en}{rest}");
            }
        }
    }
    s.to_string()
}

fn is_soft_plan_mode(mode: &str) -> bool {
    mode == "headless" || mode == "acp"
}

fn soft_plan_prompt(task: &str) -> String {
    format!(
        "[计划约束 / Soft Plan] 请先给出清晰的分步执行计划，再按计划逐步实施；每完成关键步骤简要核对结果，避免无计划的破坏性修改。\n\n任务：\n{task}"
    )
}

async fn finish_turn_trace(
    kernel: &Arc<Kernel>,
    sid: &str,
    mode: &str,
    mut out: TurnOutcome,
    soft_plan_used: bool,
    extra_note: Option<String>,
    elapsed_ms: u64,
) -> Value {
    if out.ok {
        let mut answer = if out.answer.trim().is_empty() {
            "（DSH 本轮已完成，未返回文本内容。）".to_string()
        } else {
            out.answer.clone()
        };
        if soft_plan_used {
            answer.push_str("\n\n> soft plan（非 DSH 原生 Plan 评审卡）");
        }
        if let Some(note) = &extra_note {
            answer.push_str(&format!("\n\n> {note}"));
        }
        let mut ev = json!({"type": "assistant", "answer": answer, "elapsed_ms": elapsed_ms});
        if !out.reasoning.trim().is_empty() {
            ev["reasoning"] = json!(truncate_chars(&out.reasoning, 40000));
        }
        push_trace(kernel, sid, ev).await;
        append_memory(kernel, sid, "assistant", &answer).await;
        update_session(sid, |s| {
            s["status"] = json!("done");
            s["needs_resume"] = json!(false);
            if let Some(nsid) = &out.new_dsh_session_id {
                s["dsh_session_id"] = json!(nsid);
            }
            s["last_error"] = Value::Null;
        });
        let mut resp = json!({
            "ok": true,
            "answer": answer,
            "session_id": sid,
            "dsh": true,
            "mode": mode,
            "turn_status": "completed",
            "elapsed_ms": elapsed_ms
        });
        for key in ["partial", "extra"] {
            if key == "partial" && out.partial {
                resp["partial"] = json!(true);
            }
            if key == "extra" {
                if let Some(obj) = out.extra.as_object() {
                    for (k, v) in obj {
                        resp[k] = v.clone();
                    }
                }
            }
        }
        if let Some(nsid) = &out.new_dsh_session_id {
            resp["dsh_session_id"] = json!(nsid);
        }
        resp
    } else {
        let msg = out.error_message.clone().unwrap_or_else(|| "DSH 执行失败".into());
        if out.partial && !out.answer.trim().is_empty() {
            push_trace(
                kernel,
                sid,
                json!({"type": "assistant", "answer": format!("{}\n\n> 警告：{msg}", out.answer), "elapsed_ms": elapsed_ms}),
            )
            .await;
        }
        push_trace(kernel, sid, json!({"type": "error", "where": "dsh", "message": msg})).await;
        let status = out.status.clone();
        let need_resume = out.needs_resume;
        update_session(sid, |s| {
            s["status"] = json!(status);
            s["needs_resume"] = json!(need_resume);
            if let Some(nsid) = &out.new_dsh_session_id {
                s["dsh_session_id"] = json!(nsid);
            }
        });
        let mut resp = json!({
            "ok": false,
            "turn_status": out.turn_status,
            "needs_resume": need_resume,
            "session_id": sid,
            "dsh": true,
            "mode": mode,
            "elapsed_ms": elapsed_ms,
            "error": {"code": out.error_code.unwrap_or_else(|| "K502_DSH_ERROR".into()), "message": msg}
        });
        if !out.answer.trim().is_empty() {
            resp["answer"] = json!(out.answer);
        }
        if out.partial {
            resp["partial"] = json!(true);
        }
        resp
    }
}

pub async fn chat_dsh(kernel: &Arc<Kernel>, req: &Value) -> Value {
    let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if !valid_session_id(&sid) {
        return err("K400", "session_id 缺失或含非法字符");
    }
    let message = req
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| req.get("user_text").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    if message.trim().is_empty() {
        return err("K400", "message 不能为空");
    }
    let Some(sess) = load_session(&sid) else {
        return err("K404", format!("DSH 会话不存在: {sid}"));
    };
    let (_guard, cancel_flag) = match try_acquire(&sid) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let start_ms = now_ms();
    let mode = sess.get("mode").and_then(Value::as_str).unwrap_or("sdk").to_string();
    let cfg = load_config();
    let timeout_secs = req.get("timeout_secs").and_then(Value::as_u64).map(|n| n.clamp(1, 86400)).unwrap_or_else(|| session_timeout(&sess, &cfg));

    update_session(&sid, |s| {
        s["status"] = json!("running");
        s["turn_count"] = json!(s.get("turn_count").and_then(Value::as_u64).unwrap_or(0) + 1);
        s["last_timeout_secs"] = json!(timeout_secs);
    });

    push_trace(kernel, &sid, json!({"type": "user", "text": message})).await;
    append_memory(kernel, &sid, "user", &message).await;

    let normalized = normalize_slash(&message);
    let mut soft_plan_used = sess.get("plan_soft").and_then(Value::as_bool).unwrap_or(false) && is_soft_plan_mode(&mode);
    let mut extra_note: Option<String> = None;

    // 斜杠命令分流：SDK 原生命令原样进 session/query；headless/acp 处理本地等价项并明确说明边界。
    if let Some(rest) = normalized.strip_prefix("/permission") {
        let arg = rest.trim();
        if !arg.is_empty() && valid_permission(arg) {
            update_session(&sid, |s| s["permission_mode"] = json!(arg));
            if mode != "sdk" && mode != "sdk-preset" {
                let answer = format!("已将会话权限预设更新为 `{arg}`，后续轮次生效。当前 {mode} 模式不走 SDK 原生 `/permission` slash 通道。");
                return finish_local_reply(kernel, &sid, &mode, answer, start_ms).await;
            }
        } else if arg.is_empty() && mode != "sdk" && mode != "sdk-preset" {
            let cur = sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write");
            let answer = format!("当前权限预设：`{cur}`。用法：`/permission <read-only|workspace-write|danger-full-access>`（headless/acp 下由宿主更新后续轮次配置）。");
            return finish_local_reply(kernel, &sid, &mode, answer, start_ms).await;
        }
    }

    if mode == "sdk" || mode == "sdk-preset" {
        let prompt = if normalized.starts_with('/') { normalized.clone() } else { message.clone() };
        let out = run_sdk_mode(kernel, &sid, &cfg, &sess_with_timeout(&sess, timeout_secs), &prompt, &cancel_flag).await;
        return finish_turn_trace(kernel, &sid, &mode, out, false, None, now_ms().saturating_sub(start_ms)).await;
    }

    if let Some(rest) = normalized.strip_prefix("/plan") {
        let tail = rest.trim_start_matches(|c: char| c == ' ' || c == '\t');
        if tail == "off" || tail.is_empty() {
            let enable = tail != "off";
            update_session(&sid, |s| s["plan_soft"] = json!(enable));
            let answer = if enable {
                "已开启 **soft plan（非 DSH 原生 Plan 评审卡）**：后续任务会先制定计划再执行；发送 `/plan off` 关闭。".to_string()
            } else {
                "已关闭 soft plan，后续任务直接执行。".to_string()
            };
            return finish_local_reply(kernel, &sid, &mode, answer, start_ms).await;
        }
        let task = tail.strip_prefix("off ").map(str::trim).unwrap_or(tail);
        if tail.starts_with("off ") {
            update_session(&sid, |s| s["plan_soft"] = json!(false));
            soft_plan_used = false;
            let out = execute_non_sdk(kernel, &sid, &cfg, &sess_with_timeout(&sess, timeout_secs), task, &cancel_flag, &mode).await;
            return finish_turn_trace(kernel, &sid, &mode, out, false, None, now_ms().saturating_sub(start_ms)).await;
        }
        update_session(&sid, |s| s["plan_soft"] = json!(true));
        soft_plan_used = true;
        let prompt = soft_plan_prompt(task);
        let out = execute_non_sdk(kernel, &sid, &cfg, &sess_with_timeout(&sess, timeout_secs), &prompt, &cancel_flag, &mode).await;
        return finish_turn_trace(kernel, &sid, &mode, out, soft_plan_used, None, now_ms().saturating_sub(start_ms)).await;
    }

    if normalized == "/compact" {
        let out = TurnOutcome::error(
            "K400_DSH_SLASH_UNSUPPORTED",
            format!("`/compact` 仅在 sdk / sdk-preset 模式原生支持；当前 {mode} 模式不支持该斜杠命令（headless 可新建会话获得干净上下文，ACP 为 automation-only）。"),
        );
        return finish_turn_trace(kernel, &sid, &mode, out, false, None, now_ms().saturating_sub(start_ms)).await;
    }

    let effective_prompt = if soft_plan_used {
        soft_plan_prompt(&message)
    } else if let Some(goal) = normalized.strip_prefix("/goal") {
        let goal_text = goal.trim();
        if goal_text.is_empty() && (mode == "acp" || mode == "headless") {
            let answer = format!("当前 {mode} 模式无 DSH 原生 `/goal` slash 通道（ACP 为 automation-only）。可发送 `/goal <具体目标>`，我会把目标作为明确任务约束交给 DSH 执行。");
            return finish_local_reply(kernel, &sid, &mode, answer, start_ms).await;
        }
        if !goal_text.is_empty() {
            if mode == "acp" {
                extra_note = Some("ACP 为 automation-only，本条目标已作为普通 prompt 发送，非原生 /goal slash 通道".into());
            }
            format!("请围绕以下目标持续推进并汇报结果：\n{goal_text}")
        } else {
            message.clone()
        }
    } else {
        message.clone()
    };

    let out = execute_non_sdk(kernel, &sid, &cfg, &sess_with_timeout(&sess, timeout_secs), &effective_prompt, &cancel_flag, &mode).await;
    finish_turn_trace(kernel, &sid, &mode, out, soft_plan_used, extra_note, now_ms().saturating_sub(start_ms)).await
}

fn sess_with_timeout(sess: &Value, timeout_secs: u64) -> Value {
    let mut s = sess.clone();
    s["timeout_secs"] = json!(timeout_secs);
    s
}

async fn execute_non_sdk(
    kernel: &Arc<Kernel>,
    sid: &str,
    cfg: &Value,
    sess: &Value,
    prompt: &str,
    cancel_flag: &Arc<AtomicBool>,
    mode: &str,
) -> TurnOutcome {
    if mode == "acp" {
        run_acp_mode(kernel, sid, cfg, sess, prompt, cancel_flag).await
    } else {
        run_headless(kernel, sid, cfg, sess, prompt, cancel_flag).await
    }
}

async fn finish_local_reply(kernel: &Arc<Kernel>, sid: &str, mode: &str, answer: String, start_ms: u64) -> Value {
    let elapsed = now_ms().saturating_sub(start_ms);
    push_trace(
        kernel,
        sid,
        json!({"type": "assistant", "answer": answer, "elapsed_ms": elapsed}),
    )
    .await;
    append_memory(kernel, sid, "assistant", &answer).await;
    update_session(sid, |s| {
        s["status"] = json!("done");
    });
    json!({"ok": true, "answer": answer, "session_id": sid, "dsh": true, "mode": mode, "local": true, "elapsed_ms": elapsed})
}

// ───────────────────────────── 取消与恢复 ─────────────────────────────

pub async fn cancel_dsh(session: &str) -> Value {
    let sid = session.trim();
    if sid.is_empty() {
        return err("K400", "缺 session_id");
    }
    if let Some(flag) = cancel_flags().lock().unwrap_or_else(|e| e.into_inner()).get(sid).cloned() {
        flag.store(true, Ordering::SeqCst);
    }
    let sess = load_session(sid);
    let mode = sess
        .as_ref()
        .and_then(|s| s.get("mode").and_then(Value::as_str))
        .unwrap_or("sdk")
        .to_string();

    let message = match mode.as_str() {
        "headless" => {
            let pid = running_pids().lock().unwrap_or_else(|e| e.into_inner()).get(sid).copied();
            if let Some(p) = pid {
                kill_pid_tree(p).await;
            }
            update_session(sid, |s| {
                s["status"] = json!("stopped");
            });
            "已终止 headless 子进程树，未自动重发同一 prompt".to_string()
        }
        "acp" => {
            if let Some(entry) = rpc_pool().lock().await.get(sid).map(|e| e.client.clone()) {
                if let Some(acp_sid) = sess.as_ref().and_then(|s| s.get("dsh_session_id")).and_then(Value::as_str) {
                    let _ = entry.notify("session/cancel", json!({"sessionId": acp_sid})).await;
                }
            }
            drop_rpc_client(sid, true).await;
            update_session(sid, |s| {
                s["status"] = json!("stopped");
            });
            "已发送 session/cancel 并终止 ACP 子进程，未自动重发同一 prompt".to_string()
        }
        _ => {
            // sdk / sdk-preset：直接杀 runtime 进程，状态 unknown + needs_resume。
            drop_rpc_client(sid, true).await;
            update_session(sid, |s| {
                s["status"] = json!("unknown");
                s["needs_resume"] = json!(true);
            });
            "已终止本地 runtime；远端/落盘进度未知，可用『恢复会话 (session/resume)』继续查看，不会自动重发上一条 prompt".to_string()
        }
    };
    approvals::cancel_for_session(sid);
    json!({"ok": true, "session_id": sid, "mode": mode, "status": if mode == "sdk" || mode == "sdk-preset" { "unknown" } else { "stopped" }, "message": message})
}

async fn resume_session(kernel: &Arc<Kernel>, sid: &str) -> Value {
    let Some(sess) = load_session(sid) else {
        return err("K404", "DSH 会话不存在");
    };
    let (_guard, _cancel) = match try_acquire(sid) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let mode = sess.get("mode").and_then(Value::as_str).unwrap_or("sdk").to_string();
    let cfg = load_config();

    if mode == "headless" {
        let dsid = sess.get("dsh_session_id").and_then(Value::as_str).unwrap_or("");
        let msg = if dsid.is_empty() {
            "headless 尚无已落盘 sessionId：下一轮将以新会话启动（本次恢复未重发上一 prompt）".to_string()
        } else {
            format!("headless 已就绪：下一轮将通过 `--session-id {dsid}` 与重传的 `--add-dir` 续跑（本次恢复未重发上一 prompt）")
        };
        push_trace(kernel, sid, json!({"type": "assistant", "answer": msg, "elapsed_ms": 0})).await;
        update_session(sid, |s| {
            s["status"] = json!("idle");
            s["needs_resume"] = json!(false);
        });
        return json!({"ok": true, "session_id": sid, "message": msg});
    }

    let (client, _fresh, generation) = match get_rpc_client(sid, &mode, &cfg, &sess).await {
        Ok(v) => v,
        Err(e) => return err("K503_DSH_SPAWN", format!("启动 runtime 失败: {e}")),
    };

    if mode == "acp" {
        let cwd = sess.get("cwd").and_then(Value::as_str).unwrap_or(".");
        match ensure_acp_session(sid, &client, generation, &sess, cwd).await {
            Ok((acp_sid, note)) => {
                update_session(sid, |s| {
                    s["dsh_session_id"] = json!(acp_sid);
                    s["status"] = json!("idle");
                    s["needs_resume"] = json!(false);
                });
                let msg = format!("ACP 会话已就绪（sessionId={acp_sid}）{}{}", note.map(|n| format!("；{n}")).unwrap_or_default(), "；本次恢复未重发上一 prompt");
                push_trace(kernel, sid, json!({"type": "assistant", "answer": msg, "elapsed_ms": 0})).await;
                return json!({"ok": true, "session_id": sid, "message": msg});
            }
            Err(e) => return err("K502_DSH_ACP_INIT", e),
        }
    }

    if let Err(e) = ensure_sdk_initialized(&client, sid, generation).await {
        return err("K502_DSH_INIT", e);
    }
    let dsid = sess.get("dsh_session_id").and_then(Value::as_str).unwrap_or("").to_string();
    if dsid.is_empty() {
        update_session(sid, |s| {
            s["status"] = json!("idle");
            s["needs_resume"] = json!(false);
        });
        let msg = "该会话尚无 dsh_session_id（超时发生在会话 ID 返回之前）：已重置为可发送状态，下一条消息会由 session/query 新建会话，绝不会自动重发上一 prompt".to_string();
        push_trace(kernel, sid, json!({"type": "assistant", "answer": msg, "elapsed_ms": 0})).await;
        return json!({"ok": true, "session_id": sid, "message": msg});
    }
    let pm = sess.get("permission_mode").and_then(Value::as_str).unwrap_or("workspace-write");
    match client.request("session/resume", json!({"sessionId": dsid, "permissionMode": pm}), Duration::from_secs(45)).await {
        Ok(resp) => {
            if let Some((code, msg)) = response_error(&resp) {
                let full = format!("session/resume 失败 ({code}): {msg}；未自动重发 prompt，可稍后重试恢复或检查 cwd/preset 是否一致");
                push_trace(kernel, sid, json!({"type": "error", "where": "dsh", "message": full})).await;
                update_session(sid, |s| {
                    s["status"] = json!("unknown");
                    s["needs_resume"] = json!(true);
                });
                return err("K502_DSH_RESUME", full);
            }
            let final_id = extract_session_id(resp.get("result").unwrap_or(&resp)).unwrap_or(dsid);
            update_session(sid, |s| {
                s["dsh_session_id"] = json!(final_id);
                s["status"] = json!("idle");
                s["needs_resume"] = json!(false);
            });
            let msg = format!("session/resume 成功：已恢复会话 `{final_id}`（permissionMode={pm}）。本次恢复未发送任何 prompt，请在确认落盘进度后自行输入下一步指令。");
            push_trace(kernel, sid, json!({"type": "assistant", "answer": msg, "elapsed_ms": 0})).await;
            json!({"ok": true, "session_id": sid, "dsh_session_id": final_id, "message": msg})
        }
        Err(e) => {
            let full = format!("session/resume 调用失败: {e}；未自动重发 prompt");
            push_trace(kernel, sid, json!({"type": "error", "where": "dsh", "message": full})).await;
            update_session(sid, |s| {
                s["status"] = json!("unknown");
                s["needs_resume"] = json!(true);
            });
            err("K502_DSH_RESUME", full)
        }
    }
}

// ───────────────────────────── HTTP 路由 ─────────────────────────────

fn parse_body(body: &[u8]) -> Value {
    serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}))
}

fn route_session_new(req: &Value) -> (u16, Value) {
    let cfg = load_config();
    let mode = req.get("mode").and_then(Value::as_str).unwrap_or_else(|| cfg_str(&cfg, "mode", "sdk")).to_string();
    if !valid_mode(&mode) {
        return (400, err("K400", "mode 必须为 headless / acp / sdk / sdk-preset 之一"));
    }
    let pm = req.get("permission_mode").and_then(Value::as_str).unwrap_or_else(|| cfg_str(&cfg, "permission_mode", "workspace-write")).to_string();
    if !valid_permission(&pm) {
        return (400, err("K400", "permission_mode 必须为 read-only / workspace-write / danger-full-access 之一"));
    }
    let ap = req.get("approval_policy").and_then(Value::as_str).unwrap_or_else(|| cfg_str(&cfg, "approval_policy", "never")).to_string();
    if !valid_approval(&ap) {
        return (400, err("K400", "approval_policy 必须为 ask 或 never"));
    }
    let agent = req.get("agent_preset").and_then(Value::as_str).unwrap_or_else(|| cfg_str(&cfg, "agent_preset", "standard")).to_string();
    if !valid_agent_preset(&agent) {
        return (400, err("K400", "agent_preset 不合法"));
    }
    let default_cwd = crate::config::workspace_root();
    let cwd = req
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_cwd.as_str());
    if !Path::new(cwd).is_dir() {
        return (400, err("K400", format!("cwd 不存在或不是目录: {cwd}")));
    }
    let sid = format!("dsh-{}", rand_hex(4));
    let first_prompt = req.get("prompt").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let title = req
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if first_prompt.is_empty() {
                format!("DSH · {mode}")
            } else {
                format!("DSH · {}", first_prompt.chars().take(24).collect::<String>())
            }
        });
    let title: String = title.chars().take(80).collect();
    let now = now_ms();
    let timeout_secs = req.get("timeout_secs").and_then(Value::as_u64).unwrap_or_else(|| cfg.get("timeout_secs").and_then(Value::as_u64).unwrap_or(900)).clamp(1, 86400);
    let danger_unconfirmed = pm == "danger-full-access" && req.get("confirm_danger").and_then(Value::as_bool) != Some(true);
    let sess = json!({
        "session_id": sid,
        "mode": mode,
        "permission_mode": pm,
        "approval_policy": ap,
        "agent_preset": agent,
        "cwd": cwd,
        "model": req.get("model").cloned().unwrap_or(Value::Null),
        "timeout_secs": timeout_secs,
        "add_dirs": str_vec(req.get("add_dirs")),
        "dsh_session_id": Value::Null,
        "status": "idle",
        "needs_resume": false,
        "plan_soft": false,
        "turn_count": 0,
        "title": title,
        "danger_warning": if danger_unconfirmed { json!("danger-full-access 高危权限未显式二次确认，请谨慎使用") } else { Value::Null },
        "created_at": now,
        "updated_at": now
    });
    {
        let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut map = read_sessions_unlocked();
        map.insert(sid.clone(), sess.clone());
        let _ = write_sessions_unlocked(&map);
    }
    topics::record_session(&sid, &json!({"title": title, "kind": "dsh", "origin": mode, "mode": mode}));

    let mut background = false;
    if !first_prompt.is_empty() {
        background = true;
        let k = req.get("_kernel").cloned(); // 占位无效路径，不在 route_session_new 内使用
        let _ = k;
    }
    let mut resp = json!({"ok": true, "session_id": sid, "session": sess, "background_prompt": !first_prompt.is_empty()});
    if danger_unconfirmed {
        resp["warning"] = json!("danger-full-access 高危权限未二次确认，请确认仅在可信任务/隔离环境使用");
    }
    let _ = background;
    (200, resp)
}

pub async fn route(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    if !route.starts_with("/api/dsh") {
        return None;
    }
    let req = parse_body(body);
    match (method, route) {
        ("GET", "/api/dsh/status") => Some((200, status_value().await)),
        ("GET", "/api/dsh/config") => Some((200, json!({"ok": true, "config": public_config(&load_config())}))),
        ("POST", "/api/dsh/config") => {
            let mut cfg = load_config();
            if let Some(obj) = req.as_object() {
                for key in ["dsh_bin", "dsh_entry", "node_bin", "base_url", "preset_flag"] {
                    if let Some(s) = obj.get(key).and_then(Value::as_str) {
                        cfg[key] = json!(s.trim());
                    }
                }
                if let Some(s) = obj.get("mode").and_then(Value::as_str) {
                    if !valid_mode(s) {
                        return Some((400, err("K400", "非法 mode")));
                    }
                    cfg["mode"] = json!(s);
                }
                if let Some(s) = obj.get("permission_mode").and_then(Value::as_str) {
                    if !valid_permission(s) {
                        return Some((400, err("K400", "非法 permission_mode")));
                    }
                    cfg["permission_mode"] = json!(s);
                }
                if let Some(s) = obj.get("approval_policy").and_then(Value::as_str) {
                    if !valid_approval(s) {
                        return Some((400, err("K400", "非法 approval_policy")));
                    }
                    cfg["approval_policy"] = json!(s);
                }
                if let Some(s) = obj.get("agent_preset").and_then(Value::as_str) {
                    if !valid_agent_preset(s) {
                        return Some((400, err("K400", "非法 agent_preset")));
                    }
                    cfg["agent_preset"] = json!(s);
                }
                if let Some(key) = obj.get("api_key").and_then(Value::as_str) {
                    if key == "__clear__" {
                        cfg["api_key"] = json!("");
                    } else if !key.is_empty() {
                        cfg["api_key"] = json!(key.trim());
                    }
                }
                for flag in ["isolate_dsh_home", "prompt_arg", "auto_approve"] {
                    if let Some(b) = obj.get(flag).and_then(Value::as_bool) {
                        cfg[flag] = json!(b);
                    }
                }
                if let Some(n) = obj.get("timeout_secs").and_then(Value::as_u64).filter(|n| *n > 0) {
                    cfg["timeout_secs"] = json!(n.clamp(1, 86400));
                }
                for arr_key in ["extra_args", "add_dirs", "acp_args"] {
                    if obj.get(arr_key).map(|v| v.is_array()).unwrap_or(false) {
                        cfg[arr_key] = json!(str_vec(obj.get(arr_key)));
                    }
                }
                if let Some(pa) = obj.get("preset_args").filter(|v| v.is_array() || v.is_object()) {
                    cfg["preset_args"] = pa.clone();
                }
            }
            match save_config(&cfg) {
                Ok(()) => Some((200, json!({"ok": true, "config": public_config(&cfg)}))),
                Err(e) => Some((500, err("K500", e))),
            }
        }
        ("GET", "/api/dsh/sessions") => {
            Some((200, json!({"ok": true, "sessions": all_sessions(), "workspace": crate::config::workspace_root()})))
        }
        ("POST", "/api/dsh/session/new") => {
            let (code, mut val) = route_session_new(&req);
            if code == 200 {
                let prompt = req.get("prompt").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if !prompt.is_empty() {
                    if let Some(sid) = val.get("session_id").and_then(Value::as_str).map(str::to_string) {
                        let k = kernel.clone();
                        tokio::spawn(async move {
                            let _ = chat_dsh(&k, &json!({"session_id": sid, "message": prompt})).await;
                        });
                    }
                }
                val["background_started"] = json!(!req.get("prompt").and_then(Value::as_str).unwrap_or("").trim().is_empty());
            }
            Some((code, val))
        }
        ("POST", "/api/dsh/mode") => {
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
            if load_session(&sid).is_none() {
                return Some((404, err("K404", "DSH 会话不存在")));
            }
            for (key, checker, label) in [
                ("mode", valid_mode as fn(&str) -> bool, "mode"),
                ("permission_mode", valid_permission, "permission_mode"),
                ("approval_policy", valid_approval, "approval_policy"),
                ("agent_preset", valid_agent_preset, "agent_preset"),
            ] {
                if let Some(s) = req.get(key).and_then(Value::as_str) {
                    if !checker(s) {
                        return Some((400, err("K400", format!("非法 {label}"))));
                    }
                }
            }
            let prev = load_session(&sid).unwrap_or_else(|| json!({}));
            let updated = update_session(&sid, |s| {
                for key in ["mode", "permission_mode", "approval_policy", "agent_preset"] {
                    if let Some(v) = req.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        s[key] = json!(v);
                    }
                }
                if let Some(t) = req.get("timeout_secs").and_then(Value::as_u64).filter(|t| *t > 0) {
                    s["timeout_secs"] = json!(t);
                }
            });
            let preset_changed = prev.get("agent_preset") != updated.as_ref().and_then(|s| s.get("agent_preset"));
            let mode_changed = prev.get("mode") != updated.as_ref().and_then(|s| s.get("mode"));
            let pool_key_changed = preset_changed
                || mode_changed
                || prev.get("permission_mode") != updated.as_ref().and_then(|s| s.get("permission_mode"))
                || prev.get("approval_policy") != updated.as_ref().and_then(|s| s.get("approval_policy"));
            if pool_key_changed {
                drop_rpc_client(&sid, true).await;
                update_session(&sid, |s| {
                    if s.get("dsh_session_id").map(|v| !v.is_null() && !v.as_str().unwrap_or("").is_empty()).unwrap_or(false) {
                        s["needs_resume"] = json!(true);
                    }
                });
            }
            let note = if preset_changed || mode_changed {
                "preset / 模式切换已保存；旧子进程连接已销毁，preset 切换对新子进程生效，下轮将自动重连并优先尝试 session/resume（绝不自动重发上一 prompt）"
            } else if pool_key_changed {
                "权限或审批策略已更新；旧子进程连接已销毁，下轮重连生效"
            } else {
                "配置已更新"
            };
            Some((200, json!({"ok": true, "session": updated, "note": note})))
        }
        ("POST", "/api/dsh/session/delete") => {
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
            if sid.is_empty() {
                return Some((400, err("K400", "缺 session_id")));
            }
            let _ = cancel_dsh(&sid).await;
            drop_rpc_client(&sid, true).await;
            {
                let _g = store_lock().lock().unwrap_or_else(|e| e.into_inner());
                let mut map = read_sessions_unlocked();
                map.remove(&sid);
                let _ = write_sessions_unlocked(&map);
            }
            let _ = topics::record_session(&sid, &json!({"archived": true, "closed": true}));
            if req.get("archive_trace").and_then(Value::as_bool).unwrap_or(true) {
                let _ = dispatch(kernel, "memory", json!({"op": "archive", "session_id": sid})).await;
            }
            Some((200, json!({"ok": true, "session_id": sid})))
        }
        ("POST", "/api/dsh/command") => {
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let command = req.get("command").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if sid.is_empty() || command.is_empty() {
                return Some((400, err("K400", "command 与 session_id 不能为空")));
            }
            if load_session(&sid).is_none() {
                return Some((404, err("K404", "DSH 会话不存在")));
            }
            let norm = normalize_slash(&command);
            let supported = norm.starts_with("/plan")
                || norm.starts_with("/goal")
                || norm.starts_with("/permission")
                || norm == "/compact";
            if !supported {
                return Some((400, err("K400", "仅支持 /plan、/goal、/permission、/compact（含中文别名）")));
            }
            if let Some(pm) = norm.strip_prefix("/permission").map(str::trim).filter(|s| !s.is_empty()) {
                if !valid_permission(pm) {
                    return Some((400, err("K400", format!("非法权限预设: {pm}"))));
                }
            }
            let val = chat_dsh(kernel, &json!({"session_id": sid, "message": norm, "_from_command": true})).await;
            let code = if val.get("ok").and_then(Value::as_bool) == Some(true) { 200 } else { 200 };
            Some((code, val))
        }
        ("POST", "/api/dsh/resume") => {
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
            if sid.is_empty() {
                return Some((400, err("K400", "缺 session_id")));
            }
            let val = resume_session(kernel, &sid).await;
            let code = if val.get("ok").and_then(Value::as_bool) == Some(true) { 200 } else { 200 };
            Some((code, val))
        }
        ("POST", "/api/dsh/stop") => {
            let sid = req
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    let q = super::ext_util::parse_query(query);
                    q.get("session").cloned()
                })
                .unwrap_or_default();
            if sid.is_empty() {
                return Some((400, err("K400", "缺 session_id")));
            }
            Some((200, cancel_dsh(&sid).await))
        }
        _ => Some((404, err("K404", format!("unknown dsh route: {method} {route}")))),
    }
}

// ───────────────────────────── 单元测试 ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_ndjson_success_and_final_preference() {
        let mut acc = HeadlessAcc::default();
        let lines = [
            json!({"type": "session", "session": {"sessionId": "ds-sess-1"}}),
            json!({"type": "status", "status": "running"}),
            json!({"type": "thinking", "text": "先读文件"}),
            json!({"type": "text", "text": "步骤一"}),
            json!({"type": "text", "text": "步骤二"}),
            json!({"type": "tool_call", "id": "tc1", "name": "read_file", "args": {"path": "a.txt"}}),
            json!({"type": "tool_result", "id": "tc1", "name": "read_file", "result": "hello"}),
            json!({"type": "final", "sessionId": "ds-sess-1", "reason": {"kind": "completed"}, "finalResponse": "最终答案"}),
        ];
        let mut tool_events = Vec::new();
        for l in &lines {
            tool_events.extend(apply_headless_event(&mut acc, l));
        }
        assert_eq!(acc.session_id.as_deref(), Some("ds-sess-1"));
        assert_eq!(acc.reasoning, "先读文件");
        assert_eq!(tool_events.len(), 2);
        assert_eq!(tool_events[0]["type"], "tool_call");
        assert_eq!(tool_events[0]["args"]["path"], "a.txt");
        assert_eq!(tool_events[1]["type"], "tool_result");
        assert_eq!(tool_events[1]["ok"], true);
        let v = headless_verdict(&acc, Some(0), "");
        assert!(v.ok);
        assert_eq!(acc.final_text.as_deref(), Some("最终答案"));
        assert_eq!(acc.text_parts.concat(), "步骤一步骤二");

        // 无 final 文本时回退拼接 text 块
        let mut acc2 = HeadlessAcc::default();
        apply_headless_event(&mut acc2, &json!({"type": "text", "text": "A"}));
        apply_headless_event(&mut acc2, &json!({"type": "text", "text": "B"}));
        apply_headless_event(&mut acc2, &json!({"type": "final", "reason": {"kind": "completed"}}));
        assert!(headless_verdict(&acc2, Some(0), "").ok);
        assert_eq!(acc2.text_parts.concat(), "AB");

        // exit 非 0 即使 final completed 也失败
        assert!(!headless_verdict(&acc, Some(1), "").ok);
    }

    #[test]
    fn headless_reason_null_and_auto_review_denied() {
        let mut null_reason = HeadlessAcc::default();
        apply_headless_event(&mut null_reason, &json!({"type": "final", "reason": null, "text": "半截"}));
        assert!(null_reason.saw_final);
        assert_eq!(null_reason.reason_kind, None);
        let v_null = headless_verdict(&null_reason, Some(0), "");
        assert!(!v_null.ok, "reason 为 null 绝不能算成功");

        let mut review = HeadlessAcc::default();
        let evs = apply_headless_event(&mut review, &json!({
            "type": "tool_result",
            "id": "t9",
            "name": "bash",
            "error": {"code": "AUTO_REVIEW_DENIED", "message": "blocked by review"},
            "result": null
        }));
        assert_eq!(evs[0]["ok"], false);
        apply_headless_event(&mut review, &json!({"type": "final", "reason": {"kind": "completed"}, "answer": "部分结果"}));
        let v = headless_verdict(&review, Some(0), "");
        assert!(!v.ok);
        assert!(v.partial);
        assert!(v.message.unwrap().contains("AUTO_REVIEW_DENIED"));

        let mut fail_review = HeadlessAcc::default();
        apply_headless_event(&mut fail_review, &json!({
            "type": "tool_result", "id": "t10", "error": "AUTO_REVIEW_FAILED: timeout"
        }));
        assert!(fail_review.auto_review_error.as_deref() == Some("AUTO_REVIEW_FAILED"));
    }

    #[test]
    fn node_version_gate_24_22_3() {
        assert!(!node_version_ok("22.23.3"));
        assert!(!node_version_ok("v22.23.3\n"));
        assert!(!node_version_ok("24.22.2"));
        assert!(node_version_ok("24.22.3"));
        assert!(node_version_ok("v24.22.3\r\n"));
        assert!(node_version_ok("25.1.0"));
        assert!(!node_version_ok("not a version"));
        assert_eq!(parse_node_version("v24.22.3"), Some((24, 22, 3)));
    }

    #[test]
    fn key_mask_never_leaks_plaintext() {
        let secret = "sk-testsecret987654321abcd";
        let masked = mask_key(secret);
        assert!(masked.contains("****"));
        assert!(masked.ends_with("1abc") || masked.ends_with("abcd"));
        assert!(!masked.contains("testsecret"));
        assert_eq!(mask_key("abc"), "****");
        assert_eq!(mask_key(""), "");

        let cfg = json!({"api_key": secret, "base_url": "https://api.deepseek.com"});
        let pub_cfg = public_config(&cfg);
        let serialized = serde_json::to_string(&pub_cfg).unwrap();
        assert!(!serialized.contains(secret), "脱敏配置不得包含原始 api_key");
        assert_eq!(pub_cfg["has_api_key"], true);
        assert!(pub_cfg["masked_key"].as_str().unwrap().contains("****"));
    }

    #[test]
    fn acp_and_dsh_update_mapping() {
        assert_eq!(
            map_acp_update(&json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "你好"}})),
            MappedUpdate::Message("你好".into())
        );
        assert_eq!(
            map_acp_update(&json!({"sessionUpdate": "agent_thought_chunk", "content": {"text": "想想"}})),
            MappedUpdate::Thought("想想".into())
        );
        match map_acp_update(&json!({
            "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Bash", "rawInput": {"command": "ls"}
        })) {
            MappedUpdate::ToolCall { id, name, args } => {
                assert_eq!(id, "c1");
                assert_eq!(name, "Bash");
                assert_eq!(args["command"], "ls");
            }
            other => panic!("unexpected {other:?}"),
        }
        match map_acp_update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "done"}}]
        })) {
            MappedUpdate::ToolResult { id, ok, text, .. } => {
                assert_eq!(id, "c1");
                assert!(ok);
                assert!(text.contains("done"));
            }
            other => panic!("unexpected {other:?}"),
        }

        match map_dsh_session_event(&json!({"type": "tool_call", "toolCallId": "k2", "toolName": "edit", "args": "{\"a\":1}"})) {
            MappedUpdate::ToolCall { id, name, args } => {
                assert_eq!(id, "k2");
                assert_eq!(name, "edit");
                assert_eq!(args["a"], 1);
            }
            other => panic!("unexpected {other:?}"),
        }

        let qopts = question_options_from_params(&json!({"questions": [{"options": [{"value": "yes", "label": "是"}, "no"]}]}));
        assert_eq!(qopts[0]["id"], "yes");
        assert!(qopts.as_array().unwrap().iter().any(|o| o["id"] == "__cancel__"));

        assert_eq!(normalize_slash("/压缩"), "/compact");
        assert_eq!(normalize_slash("/权限 read-only"), "/permission read-only");
        assert_eq!(normalize_slash("/计划 off"), "/plan off");
        assert_eq!(normalize_slash("/目标 完成重构"), "/goal 完成重构");
    }

    #[test]
    fn headless_args_rebuild_session_and_add_dirs_each_turn() {
        let cfg = default_config();
        let sess = json!({
            "cwd": "D:/work",
            "permission_mode": "workspace-write",
            "approval_policy": "never",
            "dsh_session_id": "s-123",
            "agent_preset": "standard",
            "add_dirs": ["D:/extra1", "D:/extra2"]
        });
        let args = build_headless_args(&cfg, &sess, None, true);
        assert_eq!(args.last().map(String::as_str), Some("-"));
        assert_eq!(args.windows(2).filter(|w| w[0] == "--add-dir").count(), 3);
        assert!(args.windows(2).any(|w| w[0] == "--session-id" && w[1] == "s-123"));
        assert!(args.windows(2).any(|w| w[0] == "--permission-mode" && w[1] == "workspace-write"));

        let legacy = build_headless_args(&cfg, &sess, None, false);
        assert_eq!(legacy, vec!["headless", "--json", "--session-id", "s-123", "-"]);
    }

    #[test]
    fn headless_dsh_020_real_stream_shape() {
        let mut acc = HeadlessAcc::default();
        let lines = [
            json!({"type":"session", "sessionId":"session-020", "cwd":"D:/work"}),
            json!({"type":"tool_call", "callId":"c-1", "tool":"bash", "input":{"command":"ls"}}),
            json!({"type":"tool_result", "callId":"c-1", "status":"completed", "result":"a.txt"}),
            json!({"type":"status", "phase":"turn_end", "turn":1, "reason":{"kind":"completed"}}),
            json!({"type":"final", "text":"目录如下"}),
        ];
        let mut evs = Vec::new();
        for l in &lines {
            evs.extend(apply_headless_event(&mut acc, l));
        }
        assert_eq!(acc.session_id.as_deref(), Some("session-020"));
        assert_eq!(evs[0]["name"], json!("bash"));
        assert_eq!(evs[0]["args"]["command"], json!("ls"));
        assert_eq!(evs[1]["ok"], json!(true));
        assert_eq!(evs[1]["result_truncated"], json!("a.txt"));
        assert!(headless_verdict(&acc, Some(0), "").ok);

        let mut fail_acc = HeadlessAcc::default();
        let res = apply_headless_event(&mut fail_acc, &json!({"type":"tool_result", "callId":"c2", "status":"error", "result":"denied"}));
        assert_eq!(res[0]["ok"], json!(false));
    }
}
