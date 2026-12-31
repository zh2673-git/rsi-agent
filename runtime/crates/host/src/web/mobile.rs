//! 手机远程控制：桌面控制路由（`/api/mobile/server/*` 等）+ 窄路由独立监听器。
//! 窄监听器只服务手机白名单静态资源与鉴权后的 `/api/mobile/*` 业务接口，
//! 绝不暴露桌面配置/模型/实例接口，也不暴露 token 查询与开关机接口。

use super::{approvals, chat_core, ext_util, topics};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

// B6 外网入口：通过 cloudflared 隧道把窄监听器暴露成 https 公网地址，
// 解决手机浏览器在 http://192.168.x.x 下不是安全上下文（MediaRecorder / crypto.subtle 被拒）的问题。
// 不在宿主内引入 rustls，也不把手机服务直接暴露到公网端口。
const CLOUDFLARED_BIN: &str = "cloudflared";
const TUNNEL_HOST_KEY: &str = "tunnel_hostname";

const DEFAULT_PORT: u16 = 8725;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// B1 上传通道上限：32MB（手机拍的照片/截图要能整张进来；非上传路由仍是 2MB）。
const MAX_UPLOAD_BYTES: usize = 32 * 1024 * 1024;
const UPLOAD_ROUTE: &str = "/api/mobile/upload";
/// B3 语音请求上限：24MB（audio_b64 ≤16MB 的编码后体量）。
const MAX_VOICE_BYTES: usize = 24 * 1024 * 1024;
/// B3 语音转写路由：请求体是 audio_b64，量级与上传同档（≤16MB base64 ≈ 21MB）。
const VOICE_ROUTE: &str = "/api/mobile/voice";
/// B1 限流：每个 token 每分钟最多这么多次（正常对话 + 轮询远低于此，挡脚本刷）。
const RATE_LIMIT_PER_MIN: usize = 240;
/// B1 流式通道（SSE）：GET /api/mobile/stream?session=…&after=…&token=…
/// 只有这条和 WS 允许把 token 放在 query 上（EventSource/WebSocket 无法带自定义头）。
const STREAM_ROUTE: &str = "/api/mobile/stream";
/// B1 WebSocket 通道：GET /api/mobile/ws?session=…&after=…&token=…（Upgrade: websocket）
const WS_ROUTE: &str = "/api/mobile/ws";

#[derive(Clone, Debug)]
struct MobileConfig {
    enabled: bool,
    port: u16,
    bind_host: String,
    token: String,
    auto_start: bool,
    /// B5 TLS 模式：off（默认 http）| selfsigned（自签 https，需 scripts/mobile_tls.ps1）
    tls_mode: String,
    /// B6 反向代理 / cloudflared 隧道的公网 Host 白名单（追加到本机/局域网白名单之后）。
    host_allowlist: Vec<String>,
    /// B6 隧道公网域名（如 xxx.trycloudflare.com），用于生成 https 手机入口。
    tunnel_hostname: String,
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
    tunnel: Mutex<Option<RunningTunnel>>,
    last_bind_err: Mutex<Option<String>>,
    /// B1 限流：key = token 指纹（不存明文）→ (窗口起点 ms, 计数)。
    rate: Mutex<HashMap<String, (u64, usize)>>,
    /// P2 隧道自诊断：重拉次数 / 窄入口是否可用 / 最后一次失败原因。
    diag: Mutex<TunnelDiag>,
    /// P2 隧道守护任务槽（gen 用来让「用户手动停隧道」能立刻叫停守护）。
    guard: Mutex<GuardSlot>,
}

/// P2 守护任务槽：`gen` 单调递增，守护每次醒来都比对，不一致就自行退出。
#[derive(Default)]
struct GuardSlot {
    gen: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// P2 隧道自诊断状态（`GET /api/mobile/diag` 的 `tunnel` 段来源）。
#[derive(Clone, Debug, Default)]
struct TunnelDiag {
    /// 隧道重拉累计次数（手动「一键开启隧道」时清零）。
    restarts: u32,
    /// 窄入口当前是否可用（隧道在跑且未放弃重试）。
    narrow_up: bool,
    /// 最后一次失败的原文（成功重拉后清空）。
    last_error: Option<String>,
}

/// P2 退避表：2s → 4s → 8s → 16s → 30s，共 5 次，用完即放弃。
const TUNNEL_BACKOFF_SECS: [u64; 5] = [2, 4, 8, 16, 30];
/// 上游探活周期（秒）与「连续几次不可达才算掉线」的阈值。
const UPSTREAM_PROBE_SECS: u64 = 12;
const UPSTREAM_FAIL_THRESHOLD: u32 = 2;

/// 一键隧道：宿主自己起 cloudflared，读到 trycloudflare 域名后自动写入配置。
struct RunningTunnel {
    host: String,
    stop_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let cfg = load_config_from_disk();
        Shared {
            config: RwLock::new(cfg),
            server: Mutex::new(None),
            tunnel: Mutex::new(None),
            last_bind_err: Mutex::new(None),
            rate: Mutex::new(HashMap::new()),
            diag: Mutex::new(TunnelDiag::default()),
            guard: Mutex::new(GuardSlot::default()),
        }
    })
}

/// P2 diag 读写（单独拿锁，避免和 config/tunnel 锁交叉）。
fn diag_snapshot() -> TunnelDiag {
    shared().diag.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn diag_restarts_bump() -> u32 {
    let mut d = shared().diag.lock().unwrap_or_else(|e| e.into_inner());
    d.restarts = d.restarts.saturating_add(1);
    d.restarts
}

fn diag_set_narrow(up: bool) {
    shared().diag.lock().unwrap_or_else(|e| e.into_inner()).narrow_up = up;
}

fn diag_set_error(msg: Option<String>) {
    shared().diag.lock().unwrap_or_else(|e| e.into_inner()).last_error = msg;
}

fn diag_reset(restarts: bool) {
    let mut d = shared().diag.lock().unwrap_or_else(|e| e.into_inner());
    if restarts {
        d.restarts = 0;
    }
    d.last_error = None;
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
            "tls_mode": cfg.tls_mode,
            "host_allowlist": cfg.host_allowlist,
            "tunnel_hostname": cfg.tunnel_hostname,
        }),
    )
}

fn parse_host_list(v: &Value) -> Vec<String> {
    let arr = match v.get("host_allowlist").and_then(Value::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    arr.iter()
        .filter_map(Value::as_str)
        .filter_map(clean_hostname)
        .take(16)
        .collect()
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
    let tls_mode = v
        .get("tls_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("off")
        .to_string();
    let host_allowlist = parse_host_list(&v);
    let tunnel_hostname = v
        .get(TUNNEL_HOST_KEY)
        .and_then(Value::as_str)
        .and_then(clean_hostname)
        .unwrap_or_default();
    let cfg = MobileConfig { enabled, port, bind_host, token, auto_start, tls_mode, host_allowlist, tunnel_hostname };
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
    // B5 TLS：tls_mode=selfsigned 时，局域网入口指向本机 8443 的 TLS 反代
    // （outputs/mobile-https-proxy.py 终结 TLS 后转发回本 host 的 http 端口）。
    // 只有 https 才是浏览器「安全上下文」，手机端才允许 getUserMedia 录音；纯 http 的
    // 局域网地址在手机上永远 window.isSecureContext=false —— 这是应用内二维码一直没用处的根因。
    let lan_url = if cfg.tls_mode.eq_ignore_ascii_case("selfsigned") {
        format!("https://{lan_ip}:8443/m#token={}", cfg.token)
    } else {
        format!("http://{lan_ip}:{port}/m#token={}", cfg.token)
    };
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
    // B6 公网隧道入口：cloudflared 自身终结 TLS，宿主仍只监听纯 HTTP；
    // 这条 https 地址是安全上下文，手机浏览器可用录音/crypto.subtle。
    let tunnel_host = if cfg.tunnel_hostname.is_empty() {
        cfg.host_allowlist.iter().find(|h| h.contains('.')).cloned()
    } else {
        Some(cfg.tunnel_hostname.clone())
    };
    let public_url = tunnel_host.map(|host| format!("https://{host}/m#token={}", cfg.token));
    if let Some(url) = &public_url {
        urls.insert(0, json!(url.clone()));
    }
    let local_entry = json!(local_url);
    if !urls.iter().any(|u| u == &local_entry) {
        urls.push(local_entry);
    }
    // 有公网 https 入口时默认二维码/推送直接给安全上下文地址。
    let mobile_url = public_url.unwrap_or(mobile_url);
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
        "tls_mode": cfg.tls_mode,
        "upload_max_bytes": MAX_UPLOAD_BYTES,
        "rate_limit_per_min": RATE_LIMIT_PER_MIN,
        "tunnel_hostname": cfg.tunnel_hostname,
        "tunnel_running": running_tunnel_host().is_some(),
        "cloudflared_found": cloudflared_bin_path().is_some(),
        "firewall_rule": firewall_rule_name(port),
    })
}

/// B6 隧道状态：只回显配置与可执行文件探测结果，不持有公网密钥/令牌。
fn tunnel_status_json() -> Value {
    let cfg = current_config();
    let public_url = if cfg.tunnel_hostname.is_empty() {
        cfg.host_allowlist.iter().find(|h| h.contains('.')).cloned()
    } else {
        Some(cfg.tunnel_hostname.clone())
    }
    .map(|h| format!("https://{h}/m#token={}", cfg.token));
    json!({
        "ok": true,
        "bin": CLOUDFLARED_BIN,
        "bin_found": cloudflared_bin_path().is_some(),
        "host_allowlist": cfg.host_allowlist,
        "tunnel_hostname": cfg.tunnel_hostname,
        "public_url": public_url,
        "tls_mode": cfg.tls_mode,
    })
}

/// P2 自诊断：`GET /api/mobile/diag`。字段名是前端契约，不要改名。
/// 它回答「503 是哪一段断的」：tunnel.up/url/restarts/narrow_up/last_error 看隧道段，
/// upstream.reachable 看本机上游段，cloudflared 看缺件，backoff 看还要等多久。
async fn diag_json() -> Value {
    let cfg = current_config();
    let d = diag_snapshot();
    let running = running_snapshot();
    let port = running.as_ref().map(|r| r.0).unwrap_or(cfg.port);
    let bind_host = running.as_ref().map(|r| r.1.clone()).unwrap_or_else(|| cfg.bind_host.clone());
    let probe_host = if bind_host == "0.0.0.0" || bind_host == "::" || bind_host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        bind_host.clone()
    };
    let reachable = upstream_reachable(&probe_host, port).await;
    let tunnel_up = tunnel_alive();
    let url = if cfg.tunnel_hostname.is_empty() {
        cfg.host_allowlist.iter().find(|h| h.contains('.')).cloned()
    } else {
        Some(cfg.tunnel_hostname.clone())
    }
    .map(|h| format!("https://{h}/m"));
    // cloudflared 的 state/version/path 一律从组件中心取，不在这里另写一套探测。
    let cloudflared = match crate::web::components::find_component("cloudflared") {
        Some(comp) => {
            let v = crate::web::components::component_view(&comp);
            json!({
                "state": v.get("state").and_then(Value::as_str).unwrap_or("missing"),
                "version": v.get("version").and_then(Value::as_str).unwrap_or(""),
                "path": v.get("path").cloned().unwrap_or(Value::Null),
            })
        }
        None => json!({ "state": "missing", "version": "", "path": Value::Null }),
    };
    json!({
        "ok": true,
        "tunnel": {
            "up": tunnel_up,
            "url": url,
            "restarts": d.restarts,
            "narrow_up": d.narrow_up && reachable,
            "last_error": d.last_error,
        },
        "cloudflared": cloudflared,
        "upstream": { "host": probe_host, "port": port, "reachable": reachable },
        "backoff": backoff_plan(TUNNEL_BACKOFF_SECS.len()),
    })
}

/// cloudflared 可执行文件在哪（P1 组件中心统一解析：用户组件目录 → 安装树 bin → PATH）。
/// 组件中心没登记（用户手改了注册表）时退回老逻辑：只扫 PATH。
fn cloudflared_bin_path() -> Option<String> {
    if let Some(p) = crate::web::components::resolve_binary("cloudflared") {
        return Some(p);
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into());
    let exts: Vec<&str> = std::iter::once("")
        .chain(pathext.split(';').filter(|s| !s.is_empty()))
        .collect();
    let dirs = std::env::var("PATH").unwrap_or_default();
    for dir in dirs.split(';') {
        let dir = dir.trim().trim_matches('"');
        if dir.is_empty() {
            continue;
        }
        for ext in &exts {
            let candidate = std::path::Path::new(dir).join(format!("{CLOUDFLARED_BIN}{ext}"));
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// 生成 cloudflared 一键命令预览（不含 token，不自动启动外部进程）。
/// 公网 hostname 必须显式出现在 host_allowlist 或 tunnel_hostname 中，否则窄监听器会 403。
fn tunnel_command_preview(hostname: &str, port: u16) -> Result<String, String> {
    let host = clean_hostname(hostname).ok_or_else(|| "隧道域名非法".to_string())?;
    if !host.contains('.') {
        return Err("隧道域名必须带点号（如 xxx.trycloudflare.com）".into());
    }
    let cfg = current_config();
    let allowed = cfg
        .host_allowlist
        .iter()
        .any(|h| h.eq_ignore_ascii_case(&host))
        || cfg
            .tunnel_hostname
            .eq_ignore_ascii_case(&host);
    if !allowed {
        return Err(format!("域名 {host} 不在 host_allowlist / tunnel_hostname 白名单，请先在配置中加入"));
    }
    Ok(format!(
        "cloudflared tunnel --url http://127.0.0.1:{port}/ --http-host-header {host}"
    ))
}

/// 从 cloudflared 启动日志里提取 trycloudflare 临时域名（只认白名单字符，避免命令注入）。
fn extract_trycloudflare_host(log: &str) -> Option<String> {
    for token in log.split_whitespace() {
        let t = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.' && c != ':');
        let host = if let Some(rest) = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")) {
            rest.split('/').next().unwrap_or("")
        } else if t.starts_with("https:") || t.starts_with("http:") {
            // 终端里 URL 可能被折行显示成 https:/xxx.trycloudflare.com
            let rest = t.split_once(':').map(|(_, r)| r).unwrap_or("");
            rest.trim_start_matches('/').split('/').next().unwrap_or("")
        } else {
            continue;
        };
        if host.ends_with(".trycloudflare.com") {
            if let Some(clean) = clean_hostname(host) {
                return Some(clean);
            }
        }
    }
    None
}

/// B7 防火墙放行：规则名里带端口，命中同名规则即等价于「该端口已放行」，
/// 因此不必解析 netsh 的本地化输出（中文/英文都能用）。
const FIREWALL_RULE_PREFIX: &str = "rsi-agent-mobile";

fn firewall_rule_name(port: u16) -> String {
    format!("{FIREWALL_RULE_PREFIX}-{port}")
}

/// 调 netsh 唯一入口：参数都是代码内常量/数字，不接用户输入，无注入面。
#[cfg(windows)]
fn run_netsh(args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用 netsh 失败: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_string())
    }
}

fn firewall_status_json(port: u16) -> Value {
    let name = firewall_rule_name(port);
    #[cfg(windows)]
    {
        let exists = run_netsh(&["advfirewall", "firewall", "show", "rule", &format!("name={name}")]).is_ok();
        json!({
            "ok": true,
            "supported": true,
            "rule": name,
            "port": port,
            "allowed": exists,
        })
    }
    #[cfg(not(windows))]
    {
        json!({ "ok": true, "supported": false, "rule": name, "port": port, "allowed": false,
                "reason": "仅 Windows 支持 netsh 防火墙放行" })
    }
}

/// 提权自修复：host 自己以普通权限运行时，netsh `set/add rule` 会因「需要提升」失败，
/// 而用户又不想手敲脚本。这里弹一次 UAC（Start-Process -Verb RunAs），由一个临时
/// PowerShell 脚本完成两件事：① 删掉拦本程序入站的 `react-agent-host` Block 规则
/// （Windows 装完 exe 后自动给的不信任规则，只挂 Public）；② 把 `rsi-agent-mobile-<port>`
/// 重建为 `Profile=Any` 的放行规则。脚本结果写临时文件，读回 "ok" 才算成功。
/// 返回 None = 用户拒了 UAC / 没有 powershell / 执行失败，调用方回落到原来的响应。
#[cfg(windows)]
fn firewall_repair_elevated(port: u16) -> Option<Value> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let name = firewall_rule_name(port);
    let dir = std::env::temp_dir();
    let stamp = std::process::id();
    let ps1 = dir.join(format!("rsi-agent-fw-{stamp}.ps1"));
    let stamp_file = dir.join(format!("rsi-agent-fw-{stamp}.txt"));
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\r\n\
         Get-NetFirewallRule -DisplayName 'react-agent-host' |\r\n  \
         Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' }} |\r\n  \
         Remove-NetFirewallRule\r\n\
         $allow = Get-NetFirewallRule -DisplayName '{name}' -ErrorAction SilentlyContinue\r\n\
         if ($allow) {{ Set-NetFirewallRule -DisplayName '{name}' -Enabled True -Profile Any -Direction Inbound -Action Allow }}\r\n\
         else {{ New-NetFirewallRule -DisplayName '{name}' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {port} -Profile Any | Out-Null }}\r\n\
         $still = @(Get-NetFirewallRule -DisplayName 'react-agent-host' | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' }}).Count\r\n\
         $rule = Get-NetFirewallRule -DisplayName '{name}' -ErrorAction SilentlyContinue\r\n\
         if ($still -eq 0 -and $rule -and $rule.Action -eq 'Allow') {{ 'ok' | Out-File -FilePath '{out}' -Encoding ascii }}\r\n",
        name = name,
        port = port,
        out = stamp_file.display()
    );
    if std::fs::write(&ps1, script).is_err() {
        return None;
    }
    let ps = format!(
        "Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{}')",
        ps1.display()
    );
    let ok = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_file(&ps1);
    let repaired = ok
        && std::fs::read_to_string(&stamp_file)
            .map(|t| t.trim() == "ok")
            .unwrap_or(false);
    let _ = std::fs::remove_file(&stamp_file);
    if repaired {
        Some(json!({ "ok": true, "support": true, "rule": name, "port": port,
                     "allowed": true, "already": false, "widened": true, "repaired": true,
                     "note": "已通过 UAC 提权删除入站阻止规则，并重建 Profile=Any 的放行规则" }))
    } else {
        None
    }
}

/// 幂等放行：规则已存在就直接返回 already=true，不重复 add。
fn firewall_ensure(port: u16) -> (u16, Value) {
    let name = firewall_rule_name(port);
    #[cfg(windows)]
    {
        let show = run_netsh(&["advfirewall", "firewall", "show", "rule", &format!("name={name}")]);
        if show.is_ok() {
            // 旧版规则只写了 profile=private,domain，在「公用(Public)」网络上不放行；
            // 已存在也补一次 set，把覆盖范围补齐到 any（未提权时失败，改用提权修复）。
            let widened = run_netsh(&[
                "advfirewall", "firewall", "set", "rule",
                &format!("name={name}"),
                "new", "profile=any",
            ]).is_ok();
            if !widened {
                // 规则在但改不动（host 未提权）：弹一次 UAC，由提权进程删掉拦我们程序
                // 入站的 Block 规则并重建 profile=any 的放行规则——用户只需点一次「是」。
                if let Some(v) = firewall_repair_elevated(port) {
                    return (200, v);
                }
            }
            return (200, json!({ "ok": true, "support": true, "rule": name, "port": port, "allowed": true, "already": true, "widened": widened }));
        }
        let port_s = port.to_string();
        match run_netsh(&[
            "advfirewall", "firewall", "add", "rule",
            &format!("name={name}"),
            "dir=in", "action=allow", "protocol=TCP",
            &format!("localport={port_s}"),
            // 任何网络配置文件都放行：Windows 常把家用 Wi-Fi 判成「公用(Public)」，
            // 只写 private,domain 会导致手机扫码连不上（白屏）。
            "profile=any",
        ]) {
            Ok(_) => (200, json!({ "ok": true, "rule": name, "port": port, "allowed": true, "already": false })),
            Err(e) => {
                // netsh 需要管理员；未提权时输出里会有「需要提升」之类的本地化文本。
                let hint = if e.contains("提升") || e.to_ascii_lowercase().contains("elevat") || e.contains("管理员") {
                    "需要管理员权限：请以管理员身份重启桌面端，或手动执行 netsh advfirewall firewall add rule"
                } else {
                    "防火墙规则添加失败"
                };
                (400, ext_util::err("K400", format!("{hint}（netsh: {e}）")))
            }
        }
    }
    #[cfg(not(windows))]
    {
        (400, ext_util::err("K400", "仅 Windows 支持防火墙一键放行"))
    }
}

async fn tunnel_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static TL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    TL.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

fn running_tunnel_host() -> Option<String> {
    shared()
        .tunnel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|t| t.host.clone())
}

// ── P2 隧道守护：掉线按退避表重拉，最多 5 次 ────────────────────────────────

/// 退避表前 `n` 项（纯函数，单测直接比对 2/4/8/16/30）。
fn backoff_plan(n: usize) -> Vec<u64> {
    TUNNEL_BACKOFF_SECS.iter().take(n).copied().collect()
}

/// 重拉结果的收敛态。
#[derive(Debug, PartialEq, Eq)]
struct BackoffOutcome {
    /// 本次守护实际尝试了几次重拉。
    attempts: u32,
    /// 是否重拉成功（false 且 attempts>0 = 用尽后放弃）。
    recovered: bool,
    /// 用尽退避表仍未成功 → 应置 narrow_up=false 并停止重试。
    gave_up: bool,
    last_error: Option<String>,
}

/// 纯函数驱动退避状态机：`attempt_once(第几次)` 返回 Ok 即收敛为 recovered。
/// 抽出 `attempt_once` 就是为了单测能不给真进程、不真 sleep 也能验序列与上限。
#[allow(dead_code)] // 规格机：tunnel_guard 走真实 sleep + 同一张退避表，单测走这里
fn backoff_drive(max: usize, mut attempt_once: impl FnMut(u32) -> Result<(), String>) -> BackoffOutcome {
    let mut attempts = 0u32;
    let mut last_error = None;
    for i in 0..max.min(TUNNEL_BACKOFF_SECS.len()) {
        attempts += 1;
        match attempt_once(i as u32) {
            Ok(()) => {
                return BackoffOutcome { attempts, recovered: true, gave_up: false, last_error: None };
            }
            Err(e) => last_error = Some(e),
        }
    }
    BackoffOutcome { attempts, recovered: false, gave_up: true, last_error }
}

/// 本机上游（窄监听器）是否还能连上 —— 隧道断了会 503，上游死了会 502/503。
async fn upstream_reachable(host: &str, port: u16) -> bool {
    let target = if host == "0.0.0.0" || host.is_empty() || host == "::" {
        "127.0.0.1".to_string()
    } else {
        host.to_string()
    };
    match tokio::time::timeout(
        std::time::Duration::from_millis(800),
        TcpStream::connect((target.as_str(), port)),
    )
    .await
    {
        Ok(Ok(_)) => true,
        _ => false,
    }
}

/// 云端隧道进程是否还活着：`cloudflared` 子进程退出时 spawn 的任务会把手上的槽清掉，
/// 所以「槽里没有 RunningTunnel」就是进程死了（或没起过）。
fn tunnel_alive() -> bool {
    running_tunnel_host().is_some()
}

/// 重拉一次：先把手上的旧隧道停干净（进程早就没了也要清槽），再起新的。
async fn tunnel_relaunch(port: u16) -> Result<String, String> {
    if running_tunnel_host().is_some() {
        tunnel_stop().await;
    }
    match tunnel_start(port).await {
        Ok(_) => running_tunnel_host().ok_or_else(|| "重拉后仍没有隧道域名".to_string()),
        Err((_, err)) => Err(err
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("隧道重拉失败")
            .to_string()),
    }
}

/// 守护任务身份：`gen` 与槽里的不一致就说明用户已经手动停/重启过隧道，本任务自行退出。
fn guard_current(gen: u64) -> bool {
    shared().guard.lock().unwrap_or_else(|e| e.into_inner()).gen == gen
}

fn guard_cancel() {
    let mut g = shared().guard.lock().unwrap_or_else(|e| e.into_inner());
    g.gen = g.gen.wrapping_add(1);
    if let Some(t) = g.task.take() {
        t.abort();
    }
}

/// 布置守护：隧道起来后挂一个后台任务盯它。端口变了就重挂。
fn guard_arm(port: u16) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut g = shared().guard.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = g.task.take() {
        t.abort();
    }
    g.gen = g.gen.wrapping_add(1);
    let gen = g.gen;
    g.task = Some(handle.spawn(async move { tunnel_guard(gen, port).await }));
}

/// P2 隧道守护：周期探活（进程 + 上游），掉线按 2/4/8/16/30 秒退避重拉，最多 5 次。
/// 每次重拉 `tunnel.restarts` +1；用尽仍不成 → `narrow_up=false` 并停止重试。
async fn tunnel_guard(gen: u64, port: u16) {
    let mut fails = 0u32;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(UPSTREAM_PROBE_SECS)).await;
        if !guard_current(gen) {
            return;
        }
        let dead = !tunnel_alive();
        let up = if dead {
            false
        } else {
            upstream_reachable("127.0.0.1", port).await
        };
        if up {
            fails = 0;
            diag_set_narrow(true);
            continue;
        }
        fails += 1;
        if fails < UPSTREAM_FAIL_THRESHOLD {
            continue; // 单次抖动不算掉线，避免高频重拉
        }
        diag_set_narrow(false);
        diag_set_error(Some(if dead {
            "隧道进程已退出".to_string()
        } else {
            format!("窄监听器 127.0.0.1:{port} 连接失败（上游不可达）")
        }));
        // 退避重拉：第 i 次先睡 backoff_plan[i] 秒再动手。
        let mut outcome = BackoffOutcome {
            attempts: 0,
            recovered: false,
            gave_up: true,
            last_error: None,
        };
        for i in 0..TUNNEL_BACKOFF_SECS.len() {
            tokio::time::sleep(std::time::Duration::from_secs(TUNNEL_BACKOFF_SECS[i])).await;
            if !guard_current(gen) {
                return;
            }
            diag_restarts_bump();
            match tunnel_relaunch(port).await {
                Ok(host) => {
                    outcome = BackoffOutcome {
                        attempts: i as u32 + 1,
                        recovered: true,
                        gave_up: false,
                        last_error: None,
                    };
                    diag_set_error(None);
                    diag_set_narrow(true);
                    tracing::info!("手机隧道已重拉（第 {} 次）：{host}", i + 1);
                    break;
                }
                Err(e) => {
                    diag_set_error(Some(e));
                    tracing::warn!("手机隧道第 {} 次重拉失败，继续退避", i + 1);
                }
            }
        }
        if outcome.recovered {
            fails = 0;
            continue;
        }
        // 5 次全败：放弃，narrow_up 保持 false，不再重试。
        diag_set_narrow(false);
        tracing::warn!(
            "手机隧道重拉 {} 次全部失败，已停止重试（narrow_up=false）",
            TUNNEL_BACKOFF_SECS.len()
        );
        return;
    }
}

/// 一键隧道：宿主自己拉起 cloudflared，从日志里取临时域名并自动写回配置。
/// 手机换到外网（非同 Wi-Fi）时不用手敲命令，点一下就有 https 入口。
async fn tunnel_start(port: u16) -> Result<Value, (u16, Value)> {
    let _g = tunnel_lock().await;
    if running_tunnel_host().is_some() {
        return Ok(tunnel_status_json());
    }
    // 缺件走组件中心统一形态（K424 + component + fix），前端据此直接给「安装」按钮。
    let bin = match cloudflared_bin_path() {
        Some(b) => b,
        None => {
            return Err((
                424,
                crate::web::components::missing_error(
                    "K424",
                    "cloudflared",
                    "本机未找到 cloudflared：一键隧道要靠它把本地端口映射到公网",
                ),
            ))
        }
    };
    let local = format!("http://127.0.0.1:{port}/");
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["tunnel", "--no-autoupdate", "--url", &local]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        // tokio::process::Command 在 Windows 上有 inherent 的 creation_flags
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| (400, err_k400(format!("启动 cloudflared 失败: {e}"))))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| (400, err_k400("cloudflared 没有 stderr")))?;
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    let mut host: Option<String> = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while host.is_none() {
        match tokio::time::timeout_at(deadline, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Some(h) = extract_trycloudflare_host(&line) {
                    host = Some(h);
                }
            }
            _ => break,
        }
    }
    let host = match host {
        Some(h) => h,
        None => {
            let _ = child.kill().await;
            return Err((
                400,
                err_k400("cloudflared 30 秒内未返回 trycloudflare 域名（网络不通或端口未启动）"),
            ));
        }
    };
    update_config(|c| {
        c.tunnel_hostname = host.clone();
        if !c.host_allowlist.iter().any(|x| x.eq_ignore_ascii_case(&host)) {
            c.host_allowlist.push(host.clone());
        }
    });
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        // 把剩余 stderr 读掉，否则管道写满会把 cloudflared 卡死。
        let drain = tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { let _ = child.kill().await; break; }
                }
                _ = child.wait() => break,
            }
        }
        drain.abort();
    });
    shared()
        .tunnel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(RunningTunnel { host, stop_tx, task });
    // P2：隧道起来了就挂守护（掉线自愈），并把上一次的失败痕迹清掉。
    diag_set_narrow(true);
    diag_reset(false);
    guard_arm(port);
    Ok(tunnel_status_json())
}

async fn tunnel_stop() {
    let _g = tunnel_lock().await;
    // 先撤守护：否则守护线程会把刚停掉的隧道又拉起来（stop 与守护赛跑）。
    guard_cancel();
    let cur = shared().tunnel.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(t) = cur {
        let _ = t.stop_tx.send(true);
        let _ = t.task.await;
    }
    diag_set_narrow(false);
    diag_set_error(None);
    update_config(|c| c.tunnel_hostname.clear());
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
        ("GET", "/api/mobile/diag") => Some((200, diag_json().await)),
        ("GET", "/api/mobile/tunnel/status") => Some((200, tunnel_status_json())),
        ("POST", "/api/mobile/tunnel/start") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let cur = current_config();
            let port = req
                .get("port")
                .and_then(Value::as_u64)
                .filter(|p| *p <= u16::MAX as u64)
                .map(|p| p as u16)
                .unwrap_or(cur.port);
            let listen_port = running_snapshot().map(|r| r.0).unwrap_or(port);
            match tunnel_start(listen_port).await {
                Ok(v) => Some((200, v)),
                Err((code, err)) => Some((code, err)),
            }
        }
        ("POST", "/api/mobile/tunnel/stop") => {
            tunnel_stop().await;
            Some((200, tunnel_status_json()))
        }
        ("GET", "/api/mobile/firewall/status") => {
            let cur = current_config();
            let port = running_snapshot().map(|r| r.0).unwrap_or(cur.port);
            Some((200, firewall_status_json(port)))
        }
        ("POST", "/api/mobile/firewall/ensure") => {
            let cur = current_config();
            let port = running_snapshot().map(|r| r.0).unwrap_or(cur.port);
            Some(firewall_ensure(port))
        }
        ("POST", "/api/mobile/tunnel/config") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let allow_raw = req
                .get("host_allowlist")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).filter_map(clean_hostname).take(16).collect::<Vec<_>>());
            let host_raw = req
                .get(TUNNEL_HOST_KEY)
                .and_then(Value::as_str)
                .and_then(clean_hostname);
            let cmd_preview = req.get("hostname").and_then(Value::as_str).map(|h| {
                let port = current_config().port;
                tunnel_command_preview(h, port)
            });
            if let Some(Err(e)) = cmd_preview.as_ref() {
                return Some((400, err_k400(e.clone())));
            }
            let preview = cmd_preview.and_then(Result::ok);
            let cfg = update_config(|c| {
                if let Some(list) = allow_raw {
                    c.host_allowlist = list;
                }
                if let Some(h) = host_raw {
                    c.tunnel_hostname = h;
                }
            });
            let mut resp = tunnel_status_json();
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("config".into(), json!({
                    "host_allowlist": cfg.host_allowlist,
                    "tunnel_hostname": cfg.tunnel_hostname,
                }));
                if let Some(cmd) = preview {
                    obj.insert("command_preview".into(), json!(cmd));
                }
            }
            Some((200, resp))
        }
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
        ("POST", UPLOAD_ROUTE) => upload(kernel, query, body).await,
        ("POST", VOICE_ROUTE) => voice(kernel, body).await,
        ("GET", VOICE_ROUTE) => voice_status(kernel).await,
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
    if let Ok(rd) = std::fs::read_dir(ext_util::bots_root()) {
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
    // B4 计划审批：计划卡片的「确认执行/退回修改」不是 approvals 队列里的条目
    // （计划由 exit_plan_mode 以 plan_proposed 事件落在 trace 上），
    // 所以 kind=plan 走独立分支：确认 → 直接给该会话发一条实施指令；退回 → 把意见回给 Agent。
    let kind = req.get("kind").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    if kind == "plan" {
        return approve_plan(kernel, &req);
    }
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

/// B4 `POST /api/mobile/approve` 的 kind=plan 分支：
/// 计划卡片上的「确认执行 / 退回修改」→ 直接往该会话投一条指令，让 Agent 接着干或改计划。
/// 请求体：{"kind":"plan","session_id":"m-…","decision":"approve"|"reject","comment":"…"}
/// 兼容 decision/action 两种写法；缺 decision 时按 approve 处理。
fn approve_plan(kernel: &Arc<Kernel>, req: &Value) -> (u16, Value) {
    let sid = req
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !ext_util::valid_session_id(&sid) {
        return (400, err_k400("session_id 非法或缺失"));
    }
    let raw_decision = req
        .get("decision")
        .or_else(|| req.get("action"))
        .or_else(|| req.get("answer"))
        .and_then(Value::as_str)
        .unwrap_or("approve")
        .trim()
        .to_ascii_lowercase();
    let comment = req
        .get("comment")
        .or_else(|| req.get("note"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let rejected = matches!(
        raw_decision.as_str(),
        "reject" | "deny" | "cancel" | "dismiss" | "no" | "退回" | "拒绝"
    );
    let message = if rejected {
        if comment.is_empty() {
            "计划未通过，请按你的判断调整后再提交。".to_string()
        } else {
            format!("计划未通过，修改意见：{comment}")
        }
    } else if comment.is_empty() {
        "计划已确认，请按计划实施。".to_string()
    } else {
        format!("计划已确认，请按计划实施。补充要求：{comment}")
    };
    if topics::is_running(&sid) {
        return (409, ext_util::err("K409", "该会话正在回复中，可稍后再发或先停止"));
    }
    let payload = json!({"session_id": sid, "message": message});
    let body_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let (code, mut v) = chat(kernel, &body_bytes);
    if code != 202 {
        return (code, v);
    }
    if let Some(obj) = v.as_object_mut() {
        obj.insert("kind".to_string(), json!("plan"));
        obj.insert("decision".to_string(), json!(if rejected { "reject" } else { "approve" }));
    }
    (code, v)
}

// ── 窄监听器：静态白名单与最小 HTTP/1.1 解析 ────────────────────────────────

/// 窄监听器静态资源纯函数白名单（绝不含桌面 HTML / 其他 vendor 脚本）。
/// B1 上传：原始字节落到 `.rsi/mobile-uploads/<rand>-<safe名>`，返回可交给 Agent 的路径。
/// 大文件不进 chat 的 b64 附件（那条路有 2.8M 字符硬闸），走文件引用让 Agent 用工具读。
async fn upload(_kernel: &Arc<Kernel>, query: &str, body: &[u8]) -> (u16, Value) {
    let q = ext_util::parse_query(query);
    let raw_name = q.get("name").map(String::as_str).unwrap_or("upload.bin");
    let safe_name = sanitize_upload_name(raw_name);
    let mime = q.get("mime").map(String::as_str).unwrap_or("application/octet-stream");
    if body.is_empty() {
        return (400, err_k400("上传内容为空"));
    }
    if body.len() > MAX_UPLOAD_BYTES {
        return (413, ext_util::err("K413", "上传超过 32MB 上限"));
    }
    let dir = ext_util::data_root().join("mobile-uploads");
    if let Err(e) = ext_util::ensure_dir(&dir) {
        return (500, ext_util::err("K500", format!("上传目录创建失败: {e}")));
    }
    let id = ext_util::rand_hex(6);
    let file_name = format!("{id}-{safe_name}");
    let path = dir.join(&file_name);
    if let Err(e) = ext_util::atomic_write(&path, body) {
        return (500, ext_util::err("K500", format!("写入失败: {e}")));
    }
    let meta = json!({
        "id": id,
        "name": raw_name,
        "mime": mime,
        "size": body.len(),
        "path": path.to_string_lossy().replace('\\', "/"),
        "rel_path": format!(".rsi/mobile-uploads/{file_name}"),
    });
    (200, json!({ "ok": true, "upload": meta, "upload_max_bytes": MAX_UPLOAD_BYTES }))
}

/// B3 语音：两路合一个端点。
///   - 带 `audio_b64` → asr.transcribe（手机录音转文字）
///   - 带 `text`       → tts.synth（host 侧合成语音，手机端用 <audio> 播）
/// fail-open：插件缺失/依赖没装时回空 + note，前端退回浏览器能力（打字 / speechSynthesis）。
async fn voice(kernel: &Arc<Kernel>, body: &[u8]) -> (u16, Value) {
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = req.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let audio = req.get("audio_b64").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if text.is_empty() && audio.is_empty() {
        return (400, err_k400("audio_b64 或 text 缺失"));
    }
    if text.chars().count() > 2000 {
        return (400, err_k400("text 超过 2000 字上限"));
    }
    if audio.len() > 16 * 1024 * 1024 {
        return (413, ext_util::err("K413", "音频超过 16MB 上限"));
    }
    // 两个都给时按 asr 走（历史行为优先，老前端只发 audio_b64）。
    let payload = if audio.is_empty() {
        json!({
            "op": "tts.synth",
            "text": text,
            "voice": req.get("voice").cloned().unwrap_or(Value::Null),
        })
    } else {
        json!({
            "op": "asr.transcribe",
            "audio_b64": audio,
            "mime": req.get("mime").cloned().unwrap_or(json!("audio/webm")),
            "language": req.get("language").cloned().unwrap_or(Value::Null),
        })
    };
    let empty_key = if audio.is_empty() { "audio_b64" } else { "text" };
    let resp = ext_util::dispatch(kernel, "voice", payload).await;
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        return (200, resp);
    }
    // 插件缺失/未装依赖：不等价于请求失败——把「不可用」原样带回，前端退回浏览器能力。
    let msg = resp
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("语音插件不可用");
    let mut degraded = json!({"ok": true, "engine": "none", "note": msg});
    if let Some(obj) = degraded.as_object_mut() {
        obj.insert(empty_key.to_string(), json!(""));
    }
    (200, degraded)
}

async fn voice_status(kernel: &Arc<Kernel>) -> (u16, Value) {
    let resp = ext_util::dispatch(kernel, "voice", json!({"op": "asr.status"})).await;
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        (200, resp)
    } else {
        (200, json!({"ok": true, "available": false, "engine": "none", "note": "voice 插件未加载"}))
    }
}

/// 上传文件名净化：只保留安全字符、限长 80，绝不接受路径分隔符或点段。
fn sanitize_upload_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .take(80)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "upload.bin".to_string();
    }
    cleaned
}

/// 清洗代理/隧道 Host：去协议、去端口、去空白、转小写；拒绝非法字符与空值。
fn clean_hostname(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let s = if s.len() >= 8 && s[..8].eq_ignore_ascii_case("https://") {
        &s[8..]
    } else if s.len() >= 7 && s[..7].eq_ignore_ascii_case("http://") {
        &s[7..]
    } else {
        s
    };
    let s = strip_port(s.split('/').next().unwrap_or(s)).trim();
    if s.is_empty() || s.len() > 253 {
        return None;
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '[' || c == ']')
    {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

/// B1 Host 头校验（DNS rebinding 防线）：Host 的主机部分必须是本机回环 / 局域网 IP / 配置的绑定地址 / 显式白名单。
/// 无 Host 头（HTTP/1.0 风格）一律拒绝——浏览器与手机 WebView 必带 Host。
fn host_allowed(headers: &[(String, String)], port: u16, bind_host: &str, lan_ip: &str) -> bool {
    host_allowed_with(headers, port, bind_host, lan_ip, &[])
}

fn host_allowed_with(
    headers: &[(String, String)],
    port: u16,
    bind_host: &str,
    lan_ip: &str,
    extra: &[String],
) -> bool {
    let host = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.trim())
        .unwrap_or("");
    if host.is_empty() {
        return false;
    }
    let allowed = allowed_hosts(port, bind_host, lan_ip, extra);
    let host_only = strip_port(host);
    allowed.iter().any(|a| a.eq_ignore_ascii_case(host_only))
}

fn allowed_hosts(port: u16, bind_host: &str, lan_ip: &str, extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = vec!["127.0.0.1".into(), "localhost".into(), "[::1]".into()];
    let b = bind_host.trim();
    if !b.is_empty() && b != "0.0.0.0" && b != "::" {
        names.push(b.to_string());
    }
    let ip = lan_ip.trim();
    if !ip.is_empty() && ip != "127.0.0.1" {
        names.push(ip.to_string());
    }
    for h in extra {
        names.push(h.clone());
    }
    let _ = port;
    names.sort();
    names.dedup();
    names
}

/// 从 Host 值里剥掉 `:port`（IPv6 形如 `[::1]:8725` 保留方括号主机）。
fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((h, _)) = rest.split_once(']') {
            let end = h.len() + 2;
            return &host[..end];
        }
        return host;
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    }
}

/// B1 限流：每 token 60 秒滑动窗口最多 RATE_LIMIT_PER_MIN 次。
/// 纯函数便于单测；key 是 token 哈希指纹（不落明文）。
fn rate_allow(map: &mut HashMap<String, (u64, usize)>, key: &str, now_ms: u64, limit: usize) -> bool {
    let entry = map.entry(key.to_string()).or_insert((now_ms, 0));
    if now_ms.saturating_sub(entry.0) >= 60_000 {
        *entry = (now_ms, 1);
        return true;
    }
    if entry.1 >= limit {
        return false;
    }
    entry.1 += 1;
    true
}

fn token_fingerprint(token: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut h);
    format!("{:016x}", h.finish())
}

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
    token_candidates(headers).into_iter().any(|tok| ct_eq(tok, expected))
}

/// 常量时间比较：逐字节累加异或，长度不同直接 false。
fn ct_eq(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() != y.len() || x.is_empty() {
        return false;
    }
    // 逐字节常量时间累加比较，避免提前退出。
    let mut diff = 0u8;
    for (p, q) in x.iter().zip(y.iter()) {
        diff |= p ^ q;
    }
    diff == 0
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

async fn write_raw_response(stream: &mut TcpStream, code: u16, content_type: &str, body: &[u8]) {
    write_raw_response_via(stream, code, content_type, body, "").await;
}

/// P2：`via` 非空时附加 `X-RSI-VIA` 头（`narrow` = 局域网窄入口直连，`tunnel` = 经云端隧道）。
/// 空串 = 不加头（同源直连，桌面主监听器那条路根本不走这里）。
async fn write_raw_response_via(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
    via: &str,
) {
    let via_hdr = if via.is_empty() {
        String::new()
    } else {
        format!("x-rsi-via: {via}\r\n")
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: {content_type}\r\n{via_hdr}cache-control: no-store\r\nx-content-type-options: nosniff\r\nreferrer-policy: no-referrer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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

/// P2：这次请求是「经隧道」还是「局域网窄入口直连」——判据是 Host 头是不是公网隧道域名。
fn via_kind(headers: &[(String, String)], tunnel_hostname: &str, allowlist: &[String]) -> &'static str {
    let host = headers
        .iter()
        .find(|(k, _)| k == "host")
        .map(|(_, v)| strip_port(v.trim()).to_ascii_lowercase())
        .unwrap_or_default();
    if host.is_empty() {
        return "narrow";
    }
    if !tunnel_hostname.is_empty() && host == tunnel_hostname.to_ascii_lowercase() {
        return "tunnel";
    }
    if allowlist.iter().any(|h| h.eq_ignore_ascii_case(&host) && h.contains('.') && !is_ip_literal(&host)) {
        return "tunnel";
    }
    "narrow"
}

/// IP 字面量（v4/v6）不算隧道域名 —— 局域网直连的 Host 头就是 `192.168.1.9:8725`，
/// 它同样带 `.`，只按「含点」判会把局域网访问误报成走隧道。
fn is_ip_literal(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.parse::<std::net::Ipv4Addr>().is_ok() || h.parse::<std::net::Ipv6Addr>().is_ok()
}

async fn write_json_response(stream: &mut TcpStream, code: u16, v: Value) {
    let bytes = serde_json::to_vec(&v).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    write_raw_response(stream, code, "application/json; charset=utf-8", &bytes).await;
}

/// P2：带 `X-RSI-VIA` 的 JSON 响应（窄监听器所有响应都走这条）。
async fn write_json_via(stream: &mut TcpStream, code: u16, v: Value, via: &str) {
    let bytes = serde_json::to_vec(&v).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    write_raw_response_via(stream, code, "application/json; charset=utf-8", &bytes, via).await;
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
            write_json_via(&mut stream, code, err_k400(msg), "narrow").await;
            return Ok(());
        }
    };
    // B1 Host 校验（DNS rebinding 防线）：必须先于任何业务处理。
    let cfg_for_host = current_config();
    // P2：这条连接是隧道来的还是局域网窄入口直连 —— 后面所有响应都带 X-RSI-VIA。
    let via = via_kind(&head.headers, &cfg_for_host.tunnel_hostname, &cfg_for_host.host_allowlist);
    let lan_ip = ext_util::lan_ipv4();
    let port_now = running_snapshot().map(|r| r.0).unwrap_or(cfg_for_host.port);
    if !host_allowed_with(
        &head.headers,
        port_now,
        &cfg_for_host.bind_host,
        &lan_ip,
        &cfg_for_host.host_allowlist,
    ) {
        write_json_via(&mut stream, 403, ext_util::err("K403", "Host 不在白名单（本机/局域网/已配置隧道域名），疑似 DNS rebinding"), via).await;
        return Ok(());
    }
    // B1/B3 按路由定体量上限：上传 32MB、语音 24MB，其余 2MB。
    let is_upload = head.path == UPLOAD_ROUTE && head.method == "POST";
    let is_voice = head.path == VOICE_ROUTE && head.method == "POST";
    let body_limit = if is_upload {
        MAX_UPLOAD_BYTES
    } else if is_voice {
        MAX_VOICE_BYTES
    } else {
        MAX_BODY_BYTES
    };
    if head.content_length > body_limit {
        let msg = if is_upload {
            "上传超过 32MB 上限"
        } else if is_voice {
            "语音请求超过 24MB 上限"
        } else {
            "请求体超过 2MB 上限"
        };
        write_json_via(&mut stream, 413, ext_util::err("K413", msg), via).await;
        return Ok(());
    }
    let read_timeout = if is_upload || is_voice {
        Duration::from_secs(120)
    } else {
        Duration::from_secs(15)
    };
    let mut body: Vec<u8> = buf[head_end + 4..].to_vec();
    if body.len() > head.content_length {
        body.truncate(head.content_length);
    }
    while body.len() < head.content_length {
        let n = tokio::time::timeout(read_timeout, stream.read(&mut tmp))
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
                Some((ct, bytes)) => write_raw_response_via(&mut stream, 200, ct, &bytes, via).await,
                None => write_json_via(&mut stream, 404, ext_util::err("K404", "静态资源不存在"), via).await,
            }
            return Ok(());
        }
    }

    // 2) 仅放行 `/api/mobile/*` 且必须 token 匹配；其他路径（含 `/api/config` 等）一律 404。
    if is_mobile_api_path(&head.path) {
        let cfg = current_config();
        // 浏览器 EventSource / WebSocket 不能自定义请求头，这两条流式路由额外接受 `?token=`；
        // 其余接口仍只认 Authorization / X-Mobile-Token。
        let is_streamish = head.path == STREAM_ROUTE || head.path == WS_ROUTE;
        let q_token = ext_util::parse_query(&head.query)
            .get("token")
            .map(|s| s.to_string())
            .unwrap_or_default();
        let authed = token_matches(&head.headers, &cfg.token)
            || (is_streamish && !q_token.is_empty() && ct_eq(&q_token, &cfg.token));
        if !authed {
            write_json_via(
                &mut stream,
                401,
                ext_util::err("K401", "token 无效或已重置，请重新扫码配对"),
                via,
            )
            .await;
            return Ok(());
        }
        // B1 每 token 限流（60s 窗口）——只在 token 通过后计数，避免无凭证扫描打满表。
        let fp = token_fingerprint(&cfg.token);
        let allowed = {
            let mut m = shared().rate.lock().unwrap_or_else(|e| e.into_inner());
            rate_allow(&mut m, &fp, ext_util::now_ms(), RATE_LIMIT_PER_MIN)
        };
        if !allowed {
            write_json_via(&mut stream, 429, ext_util::err("K429", "请求过于频繁，请稍后再试"), via).await;
            return Ok(());
        }
        // B1 流式端点：窄监听器独占（带鉴权/限流），长连接逐帧 flush。
        if head.path == STREAM_ROUTE && head.method == "GET" {
            stream_sse(&mut stream, &kernel, &head.query, via).await;
            return Ok(());
        }
        // B1 WebSocket：标准 upgrade 握手，之后与 SSE 同源推送 trace 增量。
        if head.path == WS_ROUTE && head.method == "GET" {
            let has_upgrade = head.headers.iter().any(|(k, v)| k == "upgrade" && v.eq_ignore_ascii_case("websocket"));
            if !has_upgrade {
                write_json_via(&mut stream, 400, err_k400("缺少 Upgrade: websocket 头"), via).await;
                return Ok(());
            }
            stream_ws(&mut stream, &kernel, &head.headers, &head.query, via).await;
            return Ok(());
        }
        let (code, v) = handle_mobile_api(&kernel, &head.method, &head.path, &head.query, &body).await;
        write_json_via(&mut stream, code, v, via).await;
        return Ok(());
    }
    write_json_via(&mut stream, 404, ext_util::err("K404", "路径不存在"), via).await;
    Ok(())
}

/// B1 SSE 流式端点：把 `trace.read` 的增量事件按 SSE 帧推给手机端。
/// 仅在窄监听器内调用（已通过 token + 限流 + Host 校验）。
async fn stream_sse(stream: &mut TcpStream, kernel: &Arc<Kernel>, query: &str, via: &str) {
    use tokio::time::Duration;
    let q = ext_util::parse_query(query);
    let sid = q.get("session").or_else(|| q.get("session_id")).map(String::as_str).unwrap_or("");
    if !ext_util::valid_session_id(sid) {
        write_json_via(stream, 400, err_k400("session_id 非法或缺失"), via).await;
        return;
    }
    let mut cursor = q.get("after").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\nx-rsi-via: {via}\r\ncache-control: no-store\r\nx-accel-buffering: no\r\nconnection: close\r\n\r\n"
    );
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;
    let mut idle_rounds = 0u32;
    loop {
        let resp = ext_util::dispatch(
            kernel,
            "memory",
            json!({"op": "trace.read", "session_id": sid, "after": cursor}),
        )
        .await;
        let batch = resp.get("events").and_then(Value::as_array).cloned().unwrap_or_default();
        let next = resp.get("next").and_then(Value::as_u64).unwrap_or(cursor);
        let mut progressed = false;
        for ev in &batch {
            if let Ok(line) = serde_json::to_string(ev) {
                if stream.write_all(format!("data: {line}\n\n").as_bytes()).await.is_err() {
                    return; // 客户端已断开
                }
                progressed = true;
            }
        }
        if next > cursor {
            cursor = next;
            progressed = true;
        }
        if progressed {
            idle_rounds = 0;
            let _ = stream.write_all(format!("event: cursor\ndata: {{\"next\":{cursor}}}\n\n").as_bytes()).await;
        } else {
            idle_rounds += 1;
            let _ = stream.write_all(b": keepalive\n\n").await;
            if idle_rounds >= 2 && !topics::is_running(sid) {
                break;
            }
            if idle_rounds >= 40 {
                break;
            }
        }
        let _ = stream.flush().await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let _ = stream.flush().await;
}

/// B1 WebSocket 端点：标准 RFC6455 握手（无新依赖，手写 SHA-1/base64），
/// 之后与 SSE 同源推送 `trace.read` 增量（文本帧 = 一个 JSON 事件）。
/// 仅在窄监听器内调用（已通过 token + 限流 + Host 校验）。
async fn stream_ws(
    stream: &mut TcpStream,
    kernel: &Arc<Kernel>,
    headers: &[(String, String)],
    query: &str,
    via: &str,
) {
    use tokio::time::Duration;
    let key = headers
        .iter()
        .find(|(k, _)| k == "sec-websocket-key")
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    if key.is_empty() {
        write_json_via(stream, 400, err_k400("缺少 Sec-WebSocket-Key"), via).await;
        return;
    }
    let accept = ws_accept_key(&key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\nx-rsi-via: {via}\r\n\r\n"
    );
    if stream.write_all(resp.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;

    let q = ext_util::parse_query(query);
    let sid = q.get("session").or_else(|| q.get("session_id")).map(String::as_str).unwrap_or("");
    if !ext_util::valid_session_id(sid) {
        let _ = send_ws_text(stream, &json!({"type":"error","message":"session_id 非法或缺失"}).to_string()).await;
        return;
    }
    let mut cursor = q.get("after").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let mut idle_rounds = 0u32;
    let mut tick = [0u8; 4096];
    loop {
        let resp = ext_util::dispatch(
            kernel,
            "memory",
            json!({"op": "trace.read", "session_id": sid, "after": cursor}),
        )
        .await;
        let batch = resp.get("events").and_then(Value::as_array).cloned().unwrap_or_default();
        let next = resp.get("next").and_then(Value::as_u64).unwrap_or(cursor);
        let mut progressed = false;
        let base = cursor;
        for (i, ev) in batch.iter().enumerate() {
            // 与 trace() 同语义注入 cursor，前端可直接复用 appendEvents 的去重逻辑。
            let mut evv = ev.clone();
            if let Some(o) = evv.as_object_mut() {
                o.insert("cursor".to_string(), json!(base + i as u64 + 1));
            }
            if let Ok(line) = serde_json::to_string(&evv) {
                if send_ws_text(stream, &line).await.is_err() {
                    return; // 客户端已断开
                }
                progressed = true;
            }
        }
        if next > cursor {
            cursor = next;
            progressed = true;
        }
        if progressed {
            idle_rounds = 0;
            let _ = send_ws_text(stream, &json!({"type":"cursor","next":cursor}).to_string()).await;
        } else {
            idle_rounds += 1;
            // 心跳：ping 帧（opcode 0x9），客户端回 pong。
            if send_ws_frame(stream, 0x9, b"ka").await.is_err() {
                return;
            }
            if idle_rounds >= 2 && !topics::is_running(sid) {
                let _ = send_ws_frame(stream, 0x8, &[]).await;
                break;
            }
            if idle_rounds >= 40 {
                let _ = send_ws_frame(stream, 0x8, &[]).await;
                break;
            }
        }
        // 读客户端帧（pong/close），顺带给下轮轮询留节拍。
        match tokio::time::timeout(Duration::from_millis(400), stream.read(&mut tick)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let op = tick[0] & 0x0f;
                if op == 0x8 {
                    let _ = send_ws_frame(stream, 0x8, &[]).await;
                    break;
                }
                if n > 0 && tick[0] & 0x80 == 0x80 {
                    // 客户端要求关闭
                    break;
                }
            }
            Ok(Err(_)) => break,
            Err(_) => {}
        }
    }
}

/// RFC6455 服务端文本帧（不分片、不掩码；服务端帧禁止掩码）。
fn ws_text_frame(payload: &str) -> Vec<u8> {
    let data = payload.as_bytes();
    let mut out = Vec::with_capacity(data.len() + 10);
    out.push(0x81); // FIN + text
    let n = data.len();
    if n < 126 {
        out.push(n as u8);
    } else if n <= 0xFFFF {
        out.push(126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(data);
    out
}

async fn send_ws_text(stream: &mut TcpStream, payload: &str) -> Result<(), ()> {
    let f = ws_text_frame(payload);
    stream.write_all(&f).await.map_err(|_| ())?;
    let _ = stream.flush().await;
    Ok(())
}

async fn send_ws_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> Result<(), ()> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | (opcode & 0x0f));
    let n = payload.len();
    if n < 126 {
        out.push(n as u8);
    } else if n <= 0xFFFF {
        out.push(126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    stream.write_all(&out).await.map_err(|_| ())?;
    let _ = stream.flush().await;
    Ok(())
}

/// RFC6455 accept：base64(sha1(client-key + 固定 GUID))。
fn ws_accept_key(client_key: &str) -> String {
    let mut buf = Vec::with_capacity(client_key.len() + 36);
    buf.extend_from_slice(client_key.as_bytes());
    buf.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    b64_encode(&sha1(&buf))
}

/// 手写 base64（标准表、带 padding）——免引入依赖。
fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 手写 SHA-1（RFC3174）——只用于 WS accept，别处不用。
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_accept_key_matches_rfc6455_vector() {
        // RFC 6455 §1.3 官方示例：key 与 accept 都是标准答案。
        assert_eq!(ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_encode(b"Ma"), "TWE=");
    }

    #[test]
    fn ws_text_frame_layout_is_unmasked_and_correctly_length_tagged() {
        let f = ws_text_frame("hi");
        assert_eq!(f, vec![0x81, 0x02, b'h', b'i']);
        let big = "x".repeat(200);
        let f2 = ws_text_frame(&big);
        assert_eq!(f2[0], 0x81);
        assert_eq!(f2[1], 126);
        assert_eq!(u16::from_be_bytes([f2[2], f2[3]]), 200);
        assert_eq!(f2.len(), 4 + 200);
        let huge = "y".repeat(70_000);
        let f3 = ws_text_frame(&huge);
        assert_eq!(f3[1], 127);
        assert_eq!(f3.len(), 10 + 70_000);
    }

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

    #[test]
    fn host_header_guard_blocks_dns_rebinding() {
        let h = |v: &str| vec![("host".to_string(), v.to_string())];
        assert!(host_allowed(&h("127.0.0.1:8725"), 8725, "0.0.0.0", "192.168.1.9"));
        assert!(host_allowed(&h("192.168.1.9:8725"), 8725, "0.0.0.0", "192.168.1.9"));
        assert!(host_allowed(&h("localhost"), 8725, "0.0.0.0", "192.168.1.9"));
        // DNS rebinding：外部域名/外部 IP 一律拒绝；无 Host 也拒绝。
        assert!(!host_allowed(&h("evil.example.com:8725"), 8725, "0.0.0.0", "192.168.1.9"));
        assert!(!host_allowed(&h("10.9.9.9:8725"), 8725, "0.0.0.0", "192.168.1.9"));
        assert!(!host_allowed(&[], 8725, "0.0.0.0", "192.168.1.9"));
        // 指定绑定地址时只认该地址 + 回环。
        assert!(host_allowed(&h("127.0.0.1:8725"), 8725, "192.168.1.9", "192.168.1.9"));
        assert!(!host_allowed(&h("evil.com"), 8725, "192.168.1.9", "192.168.1.9"));
    }

    #[test]
    fn firewall_rule_name_is_port_scoped_and_stable() {
        assert_eq!(firewall_rule_name(8725), "rsi-agent-mobile-8725");
        assert_eq!(firewall_rule_name(8725), firewall_rule_name(8725), "同名规则才能幂等");
        assert_ne!(firewall_rule_name(8725), firewall_rule_name(8726));
        // 状态查询与放行用的是同一个名字，否则 show 永远查不到、每次都重复 add。
        let st = firewall_status_json(8725);
        assert_eq!(st.get("rule").and_then(Value::as_str), Some("rsi-agent-mobile-8725"));
        assert_eq!(st.get("port").and_then(Value::as_u64), Some(8725));
    }

    #[test]
    fn tunnel_host_allowlist_and_command_preview() {
        let h = |v: &str| vec![("host".to_string(), v.to_string())];
        let extra = vec!["abc.trycloudflare.com".into()];
        assert!(host_allowed_with(&h("abc.trycloudflare.com"), 8725, "127.0.0.1", "192.168.1.9", &extra));
        assert!(!host_allowed_with(&h("evil.trycloudflare.com"), 8725, "127.0.0.1", "192.168.1.9", &extra));
        assert_eq!(
            clean_hostname("HTTPS://Abc.TryCloudflare.Com:443/m"),
            Some("abc.trycloudflare.com".into())
        );
        assert_eq!(clean_hostname("bad host/evil"), None);
        assert_eq!(
            extract_trycloudflare_host("log https://fresh-123.trycloudflare.com ok"),
            Some("fresh-123.trycloudflare.com".into())
        );
        assert_eq!(extract_trycloudflare_host("no tunnel here"), None);
    }

    #[test]
    fn rate_limit_window_and_reset() {
        let mut m: HashMap<String, (u64, usize)> = HashMap::new();
        let t0 = 1_000_000u64;
        assert!(rate_allow(&mut m, "tokA", t0, 3));
        assert!(rate_allow(&mut m, "tokA", t0 + 10, 3));
        assert!(rate_allow(&mut m, "tokA", t0 + 20, 3));
        assert!(!rate_allow(&mut m, "tokA", t0 + 30, 3), "窗口内第 4 次应被拒");
        // 另一个 token 不受影响。
        assert!(rate_allow(&mut m, "tokB", t0 + 30, 3));
        // 60 秒后窗口重置。
        assert!(rate_allow(&mut m, "tokA", t0 + 60_000, 3));
    }

    #[test]
    fn upload_name_sanitized_and_route_scoped() {
        assert_eq!(sanitize_upload_name("photo.jpg"), "photo.jpg");
        assert_eq!(sanitize_upload_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_upload_name("C:\\Windows\\sys.ini"), "sys.ini");
        assert_eq!(sanitize_upload_name(".."), "upload.bin");
        assert_eq!(sanitize_upload_name(""), "upload.bin");
        assert_eq!(sanitize_upload_name("a\"b*.png"), "a_b_.png");
        assert!(UPLOAD_ROUTE == "/api/mobile/upload");
        assert!(MAX_UPLOAD_BYTES > MAX_BODY_BYTES);
    }

    #[test]
    fn backoff_plan_is_the_documented_2_4_8_16_30_table() {
        assert_eq!(backoff_plan(5), vec![2, 4, 8, 16, 30]);
        assert_eq!(backoff_plan(0), Vec::<u64>::new());
        assert_eq!(backoff_plan(2), vec![2, 4]);
        // 要的比表长也只给表里有的，不能凭空造出一个 60 秒。
        assert_eq!(backoff_plan(99), vec![2, 4, 8, 16, 30]);
        assert_eq!(TUNNEL_BACKOFF_SECS, [2, 4, 8, 16, 30]);
    }

    #[test]
    fn backoff_drive_stops_at_first_success_and_counts_attempts() {
        // 第 2 次（index 1）成功 → attempts=2、recovered、不放弃。
        let mut seen: Vec<u32> = Vec::new();
        let out = backoff_drive(5, |i| {
            seen.push(i);
            if i == 1 {
                Ok(())
            } else {
                Err(format!("fail-{i}"))
            }
        });
        assert_eq!(seen, vec![0, 1], "成功后不该再试后面的退避位");
        assert_eq!(
            out,
            BackoffOutcome { attempts: 2, recovered: true, gave_up: false, last_error: None }
        );
    }

    #[test]
    fn backoff_drive_gives_up_after_the_table_is_exhausted() {
        let mut seen: Vec<u32> = Vec::new();
        let out = backoff_drive(5, |i| {
            seen.push(i);
            Err(format!("boom-{i}"))
        });
        assert_eq!(seen, vec![0, 1, 2, 3, 4], "退避位一个不多一个不少");
        assert_eq!(out.attempts, 5);
        assert!(!out.recovered);
        assert!(out.gave_up, "用尽退避表必须给出 gave_up，守护才停手");
        assert_eq!(out.last_error.as_deref(), Some("boom-4"), "留最后一次错误给 diag");
    }

    #[test]
    fn backoff_drive_never_exceeds_the_table_even_if_asked_for_more() {
        let mut n = 0;
        let out = backoff_drive(99, |_| {
            n += 1;
            Err("x".to_string())
        });
        assert_eq!(n, TUNNEL_BACKOFF_SECS.len(), "上限由退避表长度兜住");
        assert_eq!(out.attempts, TUNNEL_BACKOFF_SECS.len() as u32);
        assert!(out.gave_up);
    }

    #[test]
    fn via_kind_separates_narrow_lan_from_tunnel_host() {
        let h = |v: &str| vec![("host".to_string(), v.to_string())];
        let allow = vec!["192.168.1.9".to_string(), "abc.trycloudflare.com".to_string()];
        // Host 头 == 当前隧道域名 → tunnel。
        assert_eq!(via_kind(&h("abc.trycloudflare.com"), "abc.trycloudflare.com", &allow), "tunnel");
        assert_eq!(via_kind(&h("ABC.TryCloudflare.com:443"), "abc.trycloudflare.com", &allow), "tunnel");
        // 局域网地址 / 回环 / 无 Host → narrow。
        assert_eq!(via_kind(&h("192.168.1.9:8725"), "abc.trycloudflare.com", &allow), "narrow");
        assert_eq!(via_kind(&h("127.0.0.1:8725"), "", &allow), "narrow");
        assert_eq!(via_kind(&[], "abc.trycloudflare.com", &allow), "narrow");
        // 配置里的域名（allowlist 中含点的那条）也算隧道来路。
        assert_eq!(via_kind(&h("abc.trycloudflare.com"), "", &allow), "tunnel");
        // 换了一条隧道（旧域名不在配置里）仍是窄口直连。
        assert_eq!(via_kind(&h("old.trycloudflare.com"), "abc.trycloudflare.com", &allow), "narrow");
    }
}

