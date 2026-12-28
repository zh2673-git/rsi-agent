//! 扩展功能共享基础工具：不引入新 crate，不依赖 rand/reqwest/axum。

use agent_kernel_kernel::Kernel;
use agent_kernel_sdk::{Envelope, PluginId};
use serde_json::{json, Value};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn rand_hex(bytes_len: usize) -> String {
    let mut out = String::new();
    while out.len() < bytes_len * 2 {
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.write_u64(now_ms());
        h.write_usize(&out as *const _ as usize);
        h.write_u64(std::process::id() as u64);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out.truncate(bytes_len * 2);
    out
}

pub fn workspace() -> PathBuf {
    PathBuf::from(crate::config::workspace_root())
}

/// 扩展数据目录：`<WORKSPACE_ROOT>/.rsi`。
pub fn data_root() -> PathBuf {
    workspace().join(".rsi")
}

pub fn bot_dir(bot_id: &str) -> Option<PathBuf> {
    if bot_id.is_empty()
        || bot_id.len() > 64
        || !bot_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(bots_root().join(bot_id))
}

/// Bot 全局存储根：优先 `RSI_BOTS_HOME`（测试隔离用），否则用户级目录
/// （Windows `%LOCALAPPDATA%/rsi-agent/bots`，其余 `$HOME/.rsi/bots`），不再落在当前工作区
/// `.rsi/bots` —— 旧版换工作区后 Bot 列表直接清空，用户以为 Bot 丢了。
pub fn bots_root() -> PathBuf {
    if let Ok(p) = std::env::var("RSI_BOTS_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    let root = default_global_bots_root();
    migrate_legacy_workspace_bots(&root);
    root
}

fn default_global_bots_root() -> PathBuf {
    if cfg!(windows) {
        if let Ok(la) = std::env::var("LOCALAPPDATA") {
            if !la.trim().is_empty() {
                return PathBuf::from(la.trim()).join("rsi-agent").join("bots");
            }
        }
    }
    if let Ok(h) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        if !h.trim().is_empty() {
            return PathBuf::from(h.trim()).join(".rsi").join("bots");
        }
    }
    data_root().join("bots")
}

fn migrate_legacy_workspace_bots(global_root: &Path) {
    static MIGRATED: OnceLock<()> = OnceLock::new();
    MIGRATED.get_or_init(|| {
        let legacy = data_root().join("bots");
        if legacy == global_root || !legacy.is_dir() {
            return;
        }
        if std::fs::create_dir_all(global_root).is_err() {
            return;
        }
        if let Ok(rd) = std::fs::read_dir(&legacy) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let src = entry.path();
                if !src.is_dir() || !name.to_string_lossy().starts_with("b-") {
                    continue;
                }
                let dst = global_root.join(&name);
                if dst.exists() {
                    continue;
                }
                // 跨盘（如 D: 工作区 → C: AppData）rename 必失败，需复制后删源目录。
                if std::fs::rename(&src, &dst).is_err() {
                    if copy_dir_recursive(&src, &dst).is_ok() {
                        let _ = std::fs::remove_dir_all(&src);
                    }
                }
            }
        }
    });
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

pub fn ensure_dir(p: &Path) -> Result<(), String> {
    std::fs::create_dir_all(p).map_err(|e| format!("创建目录失败 {}: {e}", p.display()))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data".into());
    let tmp = path.with_file_name(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写临时文件失败 {}: {e}", tmp.display()))?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows 目标已存在时 rename 可能失败：退化为替换后重试一次。
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("原子替换失败 {}: {e}", path.display())
            })
        }
    }
}

pub fn read_json(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

pub fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    let s = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    atomic_write(path, s.as_bytes())
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(q: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        m.insert(percent_decode(k), percent_decode(v));
    }
    m
}

pub fn valid_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '#' | '-'))
}

pub fn err(code: &str, msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": {"code": code, "message": msg.into()}})
}

pub fn ok() -> Value {
    json!({"ok": true})
}

pub async fn dispatch(kernel: &Kernel, target: &str, payload: Value) -> Value {
    kernel
        .dispatch(Envelope::new(PluginId::new(target), payload))
        .await
        .unwrap_or_else(|e| err("K500", e.to_string()))
}

pub async fn trace_append(kernel: &Kernel, session: &str, events: Value) -> Result<(), String> {
    let v = dispatch(
        kernel,
        "memory",
        json!({"op": "trace.append", "session_id": session, "events": events}),
    )
    .await;
    if v.get("ok") == Some(&json!(true)) {
        Ok(())
    } else {
        Err(v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("trace.append 失败")
            .to_string())
    }
}

#[derive(Debug, Clone)]
pub struct ProcOut {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub error: Option<String>,
}

fn configure_cmd(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// 直接以 argv 执行子进程（不经 shell），带超时与 Windows 进程树清理。
pub async fn run_proc(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    envs: &[(String, String)],
    timeout_secs: u64,
) -> ProcOut {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    configure_cmd(&mut cmd);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ProcOut {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(format!("无法启动 {program}: {e}")),
            }
        }
    };
    let pid = child.id();
    match tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), child.wait_with_output()).await {
        Ok(Ok(out)) => ProcOut {
            ok: out.status.success(),
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            timed_out: false,
            error: None,
        },
        Ok(Err(e)) => ProcOut {
            ok: false,
            code: -1,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            error: Some(format!("子进程等待失败: {e}")),
        },
        Err(_) => {
            if let Some(pid) = pid {
                kill_pid_tree(pid).await;
            }
            ProcOut {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
                error: Some(format!("{program} 执行超过 {timeout_secs}s 已终止")),
            }
        }
    }
}

pub async fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
        let _ = c.output();
    }
    #[cfg(not(windows))]
    {
        let _ = tokio::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .await;
    }
}

pub async fn command_path(name: &str) -> Option<String> {
    if name.trim().is_empty() || name.contains('/') || name.contains('\\') || name.contains(' ') {
        return None;
    }
    #[cfg(windows)]
    let prog = "where";
    #[cfg(not(windows))]
    let prog = "which";
    let out = run_proc(prog, &[name.to_string()], None, &[], 8).await;
    if !out.ok {
        return None;
    }
    pick_command_path(&out.stdout)
}

fn pick_command_path(stdout: &str) -> Option<String> {
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    #[cfg(windows)]
    {
        // npm 全局目录通常同时有 POSIX 无扩展名脚本、.ps1、.cmd。Rust Command::new
        // 不能直接运行前两者；实测完整路径 .cmd 可经 std 批处理支持正常启动。
        let rank = |l: &str| {
            let low = l.to_ascii_lowercase();
            if low.ends_with(".exe") { 0 }
            else if low.ends_with(".cmd") { 1 }
            else if low.ends_with(".bat") { 2 }
            else if low.ends_with(".ps1") { 4 }
            else if Path::new(l).extension().is_none() { 3 }
            else { 2 }
        };
        let mut sorted = lines.clone();
        sorted.sort_by_key(|l| rank(l));
        return sorted.into_iter().next().map(str::to_string);
    }
    #[cfg(not(windows))]
    {
        lines.into_iter().next().map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(windows)]
    fn command_path_prefers_exe_then_cmd_over_ps1_and_shim() {
        let out = "C:\\npm\\foo\r\nC:\\npm\\foo.ps1\r\nC:\\npm\\foo.cmd\r\nC:\\npm\\foo.exe\r\n";
        assert_eq!(super::pick_command_path(out).as_deref(), Some("C:\\npm\\foo.exe"));
        let no_exe = "C:\\npm\\foo\r\nC:\\npm\\foo.ps1\r\nC:\\npm\\foo.cmd\r\n";
        assert_eq!(super::pick_command_path(no_exe).as_deref(), Some("C:\\npm\\foo.cmd"));
    }
}

/// 极简原生 TCP HTTP JSON 客户端（仅 http://，用于调用本机子实例，零 reqwest 依赖）。
pub async fn http_json(
    method: &str,
    url: &str,
    body: Option<&Value>,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<Value, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "http_json 仅支持 http:// 地址".to_string())?;
    let (authority, path_part) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "端口非法".to_string())?),
        None => (authority, 80),
    };
    let fut = async {
        let mut stream = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("连接 {authority} 失败: {e}"))?;
        let payload = body.map(|v| serde_json::to_vec(v)).transpose().map_err(|e| e.to_string())?;
        let mut req = format!("{method} {path_part} HTTP/1.1\r\nhost: {authority}\r\nconnection: close\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(p) = &payload {
            req.push_str(&format!("content-type: application/json\r\ncontent-length: {}\r\n", p.len()));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        if let Some(p) = payload {
            stream.write_all(&p).await.map_err(|e| e.to_string())?;
        }
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        let text_head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| "非法 HTTP 响应".to_string())?;
        let head = String::from_utf8_lossy(&raw[..text_head_end]).into_owned();
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let is_chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
        let mut b = raw[text_head_end + 4..].to_vec();
        if is_chunked {
            b = decode_chunked(&b);
        }
        let parsed: Value = serde_json::from_slice(&b).unwrap_or_else(|_| {
            json!({"ok": status >= 200 && status < 300, "raw": String::from_utf8_lossy(&b).to_string(), "status": status})
        });
        if status >= 200 && status < 300 {
            Ok(parsed)
        } else {
            Err(format!("HTTP {status}: {}", &parsed.to_string().chars().take(300).collect::<String>()))
        }
    };
    tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), fut)
        .await
        .map_err(|_| format!("HTTP 请求超时（{timeout_secs}s）"))?
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let Some(end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else { break };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + end]);
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(hex, 16) else { break };
        pos += end + 2;
        if size == 0 || pos + size > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        pos += size + 2;
    }
    out
}

/// Bot 人格 + 记忆 + 专属技能清单（每轮从磁盘读取，编辑后立即热生效）。
pub fn bot_prompt_extra(bot_id: &str) -> Option<String> {
    let dir = bot_dir(bot_id)?;
    if !dir.is_dir() {
        return None;
    }
    let mut parts = Vec::new();
    if let Ok(soul) = std::fs::read_to_string(dir.join("SOUL.md")) {
        if !soul.trim().is_empty() {
            parts.push(format!("# 当前 Bot 人格（SOUL.md）\n\n{}", soul.trim()));
        }
    }
    if let Ok(mem) = std::fs::read_to_string(dir.join("MEMORY.md")) {
        let m = mem.trim();
        if !m.is_empty() {
            let capped: String = if m.len() > 16000 {
                format!("{}…", m.chars().take(16000).collect::<String>())
            } else {
                m.to_string()
            };
            parts.push(format!("# 当前 Bot 长期记忆（MEMORY.md）\n\n{capped}\n\n（可主动更新此记忆：MEMORY.md 位于 {}）", dir.join("MEMORY.md").display()));
        }
    }
    let skills_dir = dir.join("skills");
    if let Ok(rd) = std::fs::read_dir(&skills_dir) {
        let mut sk = Vec::new();
        for entry in rd.flatten() {
            let f = entry.path().join("SKILL.md");
            if let Ok(txt) = std::fs::read_to_string(&f) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let desc = txt
                    .lines()
                    .find(|l| l.trim().starts_with("description:"))
                    .map(|l| l.trim_start_matches("description:").trim().to_string())
                    .unwrap_or_else(|| txt.lines().take(4).collect::<Vec<_>>().join(" "));
                sk.push(format!("- **{name}**（技能文件 {}）：{desc}", f.display()));
            }
        }
        if !sk.is_empty() {
            parts.push(format!("# 此 Bot 专属技能（skills/）\n\n需要时使用 read_file 阅读对应 SKILL.md 后执行：\n{}", sk.join("\n")));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

static LAN_IP: OnceLock<Option<String>> = OnceLock::new();

/// 探测局域网 IPv4（仅 UDP connect 不发送流量，失败回落 127.0.0.1）。
pub fn lan_ipv4() -> String {
    LAN_IP
        .get_or_init(|| {
            let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
            sock.connect("8.8.8.8:80").ok()?;
            let ip = sock.local_addr().ok()?.ip();
            if ip.is_ipv4() && !ip.is_loopback() {
                Some(ip.to_string())
            } else {
                None
            }
        })
        .clone()
        .unwrap_or_else(|| "127.0.0.1".into())
}

pub fn global_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}
