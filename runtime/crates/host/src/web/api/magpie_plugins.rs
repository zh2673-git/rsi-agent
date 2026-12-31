//! Magpie 模型插件管理 API（左栏「扩展 → 插件」子页）。
//!
//! 设计要点：
//! - 全部经 `Command` 直接调 `magpie plugin ...`（argv 参数、stdin=null、不经 shell），
//!   复用 `ext_util::run_proc`（带超时 + Windows 进程树清理 + CREATE_NO_WINDOW）。
//! - `plugin list --json` 原始输出可达 250KB（大量多语言 option 文案），Host 侧裁剪成
//!   摘要后再给前端，并做 15s 内存缓存，避免开一次面板反复拉起 CLI。
//! - 装卸/启停/更新后主动触发 llm-adapter `models.list` 刷新模型目录；绝不自动杀用户
//!   正在跑的 `magpie serve`——只有用户显式点「重启本地网关」才按回环端口精确重启。
//! - 登录放后台任务跑，增量读取 stdout/stderr 提取 https 登录链接，HTTP 请求立即返回
//!   task_id，前端轮询 `/api/magpie-plugins/login-status`，不阻塞也不卡死。

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::ChildStdin;

use super::super::ext_util::{kill_pid_tree, now_ms, parse_query, rand_hex, read_json, run_proc};
use super::super::{bad_request, dispatch_or_err, json_resp};
use agent_kernel_kernel::Kernel;

const LIST_CACHE_TTL: Duration = Duration::from_secs(15);
const LIST_TIMEOUT_SECS: u64 = 45;

type ListCache = tokio::sync::Mutex<Option<(Instant, Value)>>;
static LIST_CACHE: OnceLock<ListCache> = OnceLock::new();

struct LoginState {
    id: String,
    provider: String,
    method: String,
    method_type: String,
    status: String, // running | done | failed | timeout | cancelled
    urls: Vec<String>,
    log: String,
    started_at: u64,
    ended_at: Option<u64>,
    message: String,
    // 交互状态：awaiting 为 null 或 {kind: text|code|key, prompt, hint, secret}
    awaiting: Value,
    tail: String,
    answered_log_len: usize,
    last_output_ms: u64,
    asked_silent_key: bool,
    auto_opened: Option<String>,
    cancelled: bool,
    pid: Option<u32>,
}

struct LoginIo {
    stdin: ChildStdin,
    first_answer: String,
}

static LOGIN_TASKS: OnceLock<Mutex<BTreeMap<String, Arc<Mutex<LoginState>>>>> = OnceLock::new();
static LOGIN_IO: OnceLock<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<LoginIo>>>>> = OnceLock::new();

fn list_cache() -> &'static ListCache {
    LIST_CACHE.get_or_init(|| tokio::sync::Mutex::new(None))
}

fn login_tasks() -> &'static Mutex<BTreeMap<String, Arc<Mutex<LoginState>>>> {
    LOGIN_TASKS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn login_ios() -> &'static Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<LoginIo>>>> {
    LOGIN_IO.get_or_init(|| Mutex::new(BTreeMap::new()))
}

async fn invalidate_list_cache() {
    let mut guard = list_cache().lock().await;
    *guard = None;
}

fn magpie_config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MAGPIE_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("magpie")
}

fn find_magpie() -> Option<PathBuf> {
    super::routegroups::find_magpie_exe()
}

async fn run_magpie(exe: &Path, args: &[&str], timeout_secs: u64) -> super::super::ext_util::ProcOut {
    let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    // T-20261231-06：宿主不读 WinINet，子进程继承不到系统代理——统一从 config 的 net 段取
    // 代理变量注入；`plugin add` / `plugin update` 要联网拉 npm 包，另加 npm_config_* 三个键。
    let mut envs = crate::net::proxy_env();
    if matches!(args.first(), Some(&"plugin")) && matches!(args.get(1), Some(&"add") | Some(&"update")) {
        envs.extend(crate::net::npm_env());
    }
    run_proc(&exe.to_string_lossy(), &owned, None, &envs, timeout_secs).await
}

/// 从 spec（如 `@scope/name@latest`、`foo@0.1.0`）提取裸包名。
pub(crate) fn pkg_key_of_spec(spec: &str) -> String {
    let s = spec.trim().trim_start_matches("npm:");
    if let Some(rest) = s.strip_prefix('@') {
        if let Some(slash) = rest.find('/') {
            let after_scope = &rest[slash + 1..];
            if let Some(at2) = after_scope.find('@') {
                return format!("@{}", &rest[..slash + 1 + at2]);
            }
        }
        return s.to_string();
    }
    match s.find('@') {
        Some(i) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// npm 包名/社区名输入白名单：禁止以 `-` 开头（防 CLI flag 注入）、禁空白与 shell 元字符。
pub(crate) fn valid_pkg_input(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 120 || s.starts_with('-') || s.starts_with('/') {
        return false;
    }
    let body = s.strip_prefix("npm:").unwrap_or(s);
    if body.is_empty() || body.starts_with('-') || body.contains("..") && !body.contains('@') {
        return false;
    }
    body.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '/' | '_' | '.' | '-'))
}

pub(crate) fn valid_provider_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// 登录方式形态：browser（网页 OAuth）/ local-import（读本机客户端登录态，不弹网页）/
/// api（密钥类，面板内填写）/ form（带参数输入后走网页或回跳）/ oauth（其它标准 OAuth）。
pub(crate) fn method_kind(m: &Value) -> &'static str {
    let label = m.get("label").and_then(Value::as_str).unwrap_or("").trim();
    let low = label.to_lowercase();
    let mtype = m.get("type").and_then(Value::as_str).unwrap_or("");
    if mtype == "api" {
        return "api";
    }
    if low.contains("从本机") && low.contains("导入") {
        return "local-import";
    }
    if low.contains("browser") {
        return "browser";
    }
    let has_param_hint = m.get("placeholder").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
        || low.contains("pat")
        || low.contains("enterprise")
        || low.contains("企业")
        || low.contains("domain")
        || low.contains("域名")
        || low.contains("专属域")
        || low.contains("输入")
        || low.contains("粘贴");
    if low.contains("sign in with") && !has_param_hint {
        return "browser";
    }
    if has_param_hint {
        return "form";
    }
    "oauth"
}

pub(crate) fn method_usable(m: &Value) -> bool {
    // 交互式引擎支持 stdin 作答，因此非空 label 的方式均可发起；前端按 kind 明示预期行为。
    m.get("label").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

fn pick_method(p: &Value, wanted: Option<&str>) -> Result<String, String> {
    let ms = p.get("methods").and_then(Value::as_array).cloned().unwrap_or_default();
    let usable: Vec<&Value> = ms.iter().filter(|m| method_usable(m)).collect();
    if let Some(w) = wanted.map(str::trim).filter(|s| !s.is_empty()) {
        if w.starts_with('-') || w.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
            return Err("非法的登录方式参数".to_string());
        }
        if usable.iter().any(|m| m.get("label").and_then(Value::as_str) == Some(w)) {
            return Ok(w.to_string());
        }
        return Err(format!("未找到登录方式「{w}」，请在下拉框中重新选择"));
    }
    for kind in ["browser", "oauth", "form"] {
        if let Some(m) = usable.iter().find(|m| method_kind(m) == kind) {
            if let Some(l) = m.get("label").and_then(Value::as_str) {
                return Ok(l.to_string());
            }
        }
    }
    // 没有网页方式时优先密钥/令牌方式，避免默认选「本机导入」导致用户误以为没弹网页。
    if let Some(m) = usable.iter().find(|m| method_kind(m) != "local-import") {
        if let Some(l) = m.get("label").and_then(Value::as_str) {
            return Ok(l.to_string());
        }
    }
    usable
        .first()
        .and_then(|m| m.get("label").and_then(Value::as_str))
        .map(str::to_string)
        .ok_or_else(|| format!("该 provider 没有声明任何登录方式: {}", p.get("id").and_then(Value::as_str).unwrap_or("")))
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for nc in chars.by_ref() {
                    if nc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn extract_urls(text: &str, urls: &mut Vec<String>) {
    for token in text.split_whitespace() {
        let t = token.trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | '`' | '(' | ')'));
        if t.starts_with("https://") || t.starts_with("http://") {
            let clean = t.trim_end_matches(['.', ',', ';']).to_string();
            if clean.len() < 2048 && !urls.contains(&clean) && urls.len() < 8 {
                urls.push(clean);
            }
        }
    }
}

fn compact_provider(p: &Value) -> Value {
    let methods: Vec<Value> = p
        .get("methods")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|m| method_usable(m))
        .map(|m| {
            json!({
                "label": m.get("label").and_then(Value::as_str).unwrap_or("").trim(),
                "type": m.get("type").and_then(Value::as_str).unwrap_or(""),
                "kind": method_kind(m),
                "keyless": m.get("keyless").and_then(Value::as_bool).unwrap_or(false),
                "usable": true,
            })
        })
        .collect();
    let models = p.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
    let model_count = models.len();
    let free_count = models.iter().filter(|m| m.get("free").and_then(Value::as_bool) == Some(true)).count();
    let sample_models: Vec<Value> = models
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .take(10)
        .map(|s| json!(s))
        .collect();
    let raw_icon = p.get("icon").and_then(Value::as_str).unwrap_or("").trim();
    let icon = if (raw_icon.starts_with("data:image/") && raw_icon.len() <= 200_000)
        || (raw_icon.len() <= 64 && !raw_icon.is_empty() && !raw_icon.starts_with("data:") && !raw_icon.contains(char::is_whitespace))
    {
        raw_icon
    } else {
        ""
    };
    json!({
        "id": p.get("id").and_then(Value::as_str).unwrap_or(""),
        "name": p.get("name").and_then(Value::as_str).unwrap_or(""),
        "icon": icon,
        "api": p.get("api").and_then(Value::as_str).unwrap_or(""),
        "signedIn": p.get("signedIn").and_then(Value::as_bool).unwrap_or(false),
        "checkin": p.get("checkin").and_then(Value::as_bool).unwrap_or(false),
        "usage": p.get("usage").and_then(Value::as_bool).unwrap_or(false),
        "methods": methods,
        "modelCount": model_count,
        "freeModelCount": free_count,
        "sampleModels": sample_models,
    })
}

/// 对外共享：取同一份缓存的插件 provider 摘要（供设置页「本地网关登录渠道」与扩展页共用，保证严格同步）。
pub(crate) async fn cached_provider_summaries() -> Result<Vec<Value>, String> {
    let exe = find_magpie().ok_or_else(|| "未找到 magpie.exe".to_string())?;
    let raw = list_json_raw(&exe, false).await?;
    Ok(raw
        .get("providers")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(compact_provider).collect())
        .unwrap_or_default())
}

/// 将面板提交的输入整理成单行（换行→空格，兼容多行 JSON ptKey 粘贴；去 NUL、限长 6 万字符）。
fn sanitize_login_input(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| *c != '\0')
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= 60_000 {
        trimmed.to_string()
    } else {
        trimmed.chars().take(60_000).collect()
    }
}

/// 判断 URL 是否像浏览器登录授权链接（避免把日志里顺带提到的 API 文档链接自动弹开）。
fn looks_like_login_url(url: &str, line_context: &str) -> bool {
    let u = url.to_ascii_lowercase();
    if !(u.starts_with("https://") || u.starts_with("http://")) || u.len() > 2048 {
        return false;
    }
    let ctx = line_context.to_ascii_lowercase();
    const URL_HINTS: [&str; 10] = ["/oauth", "login", "signin", "sign-in", "auth", "device", "authorize", "passport", "token", "sso"];
    const CTX_HINTS: [&str; 8] = ["sign in", "go to", "open this", "login", "browser", "登录", "授权", "浏览器"];
    URL_HINTS.iter().any(|k| u.contains(k)) || CTX_HINTS.iter().any(|k| ctx.contains(k))
}

/// 用系统默认浏览器打开 http(s) 链接（桌面端不依赖 webview 弹窗策略）。
pub(crate) fn open_url_in_browser(url: &str) -> Result<(), String> {
    let u = url.trim();
    if !(u.starts_with("https://") || u.starts_with("http://"))
        || u.len() > 2048
        || u.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("链接不合法（仅支持 http/https）".to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", u])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd.spawn().map_err(|e| format!("打开系统浏览器失败：{e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(u)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("打开系统浏览器失败：{e}"))?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(u)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("打开系统浏览器失败：{e}"))?;
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err("当前平台不支持自动打开浏览器".to_string())
}

/// 精选目录（2026-12-28 实测口径；额度、限制如实标注，不夸大收益）。
fn curated_catalog() -> Vec<Value> {
    vec![
        json!({
            "pkg": "@magpie-community/opencode-workbuddy-auth",
            "title": "WorkBuddy（腾讯）",
            "network": "mixed",
            "networkLabel": "国内站为主",
            "checkinLabel": "每日 100 积分/号",
            "desc": "WorkBuddy 国内 + 国际双 provider，每日签到领积分换模型调用。",
            "note": "实测部分账号 refresh token 可能被吊销，遇到失败在卡片上点「重新登录」即可；国际站 workbuddy-ai 需代理。",
        }),
        json!({
            "pkg": "@magpie-community/opencode-trae-auth",
            "title": "Trae（字节）",
            "network": "mixed",
            "networkLabel": "Trae CN 直连",
            "checkinLabel": "每日 50 积分/号",
            "desc": "trae-cn / trae-global 双 provider，每日签到领积分。",
            "note": "Trae CN 登录态偶发过期（签到报 failed / sign-in expired 时模型也不可用），点「重新登录」刷新登录态。",
        }),
        json!({
            "pkg": "@magpie-community/opencode-qoder-auth",
            "title": "Qoder / 千问办公",
            "network": "mixed",
            "networkLabel": "qoder-cn 直连",
            "checkinLabel": "免费号已无每日额度",
            "desc": "qoder / qoder-cn / qwenwork 等 provider。",
            "note": "2026-11-19 起免费号不再给每日 credits（签到显示 ineligible 属正常），只有试用/付费个人版/会员卡可领。",
        }),
        json!({
            "pkg": "@magpie-community/opencode-kiro-auth",
            "title": "Kiro（亚马逊）",
            "network": "proxy",
            "networkLabel": "国际站需代理",
            "checkinLabel": "50 credits 周期重置",
            "desc": "Kiro 额度按周期重置（非每日签到），适合走代理补充模型来源。",
            "note": "国际站，需要稳定代理出口；未见每日签到条目。",
        }),
        json!({
            "pkg": "@magpie-community/opencode-zcode-auth",
            "title": "ZCode / 智谱 GLM Coding Plan",
            "network": "mixed",
            "networkLabel": "国内 BigModel 直连",
            "checkinLabel": "Gift 礼包需在客户端领",
            "desc": "接入 ZCode 与 GLM Coding Plan（国内 open.bigmodel.cn / 国际 api.z.ai）。有 GLM Coding Plan 直接走订阅；有 gift 时多出 -Trial 免费模型优先花赠送额度。",
            "note": "重要：2026-11-07 起 gift 领取加了阿里云验证码，插件不会强领（强领会吃 3007 浪费机会），请按插件列出的待领清单在 ZCode 客户端点领。单账号并发约 3、本机合计约 6，触发风控会 429 或 IP 级 405 封 1~2 小时。",
        }),
        json!({
            "pkg": "magpie-modelscope-hub",
            "title": "ModelScope 魔搭",
            "network": "direct",
            "networkLabel": "国内直连",
            "checkinLabel": "每日 200 魔粒",
            "desc": "阿里魔搭社区国内 + 国际模型，每日登录即算签到领魔粒，还带画图模型。国内网络最稳的免费来源之一。",
            "note": "魔粒额度有限，适合多来源叠加使用，不要指望单号无限量。",
        }),
        json!({
            "pkg": "magpie-joyclaw-auth",
            "title": "京东 JoyAI（JoyClaw）",
            "network": "direct",
            "networkLabel": "国内直连",
            "checkinLabel": "每日 1 万积分（当日有效）",
            "desc": "京东 JoyAI 模型接入，支持多账号每日签到。",
            "note": "签到积分当日有效、不累计，当天领到当天用。",
        }),
        json!({
            "pkg": "officeace-auth",
            "title": "华为云 OfficeAce / CodeArts",
            "network": "direct",
            "networkLabel": "国内直连",
            "checkinLabel": "每日 50~100 积分",
            "desc": "华为云 OfficeAce + CodeArts 编程套餐接入，支持每日签到。",
            "note": "国内直连；签到额度随厂商活动规则调整。",
        }),
        json!({
            "pkg": "magpie-plugin-codar",
            "title": "Codar 科搭 / SpeedAI",
            "network": "direct",
            "networkLabel": "国内为主",
            "checkinLabel": "滚动 24h 签到",
            "desc": "Codar / SpeedAI（api.claw.speedai.com）模型接入，每日滚动签到。",
            "note": "距上次签到满 24h 才能再次签到，不是按自然日零点刷新。",
        }),
        json!({
            "pkg": "magpie-plugin-dumate-plus",
            "title": "百度 DuMate（搭子）",
            "network": "direct",
            "networkLabel": "国内直连",
            "checkinLabel": "每日签到 + 积分",
            "desc": "百度搭子模型与每日签到额度。",
            "note": "国内直连；第三方社区维护插件，上游接口变动可能导致短期不可用。",
        }),
        json!({
            "pkg": "magpie-lobsterai-auth",
            "title": "有道 LobsterAI",
            "network": "direct",
            "networkLabel": "国内直连",
            "checkinLabel": "积分 + 每日签到",
            "desc": "网易有道 LobsterAI 接入与每日签到。",
            "note": "国内直连；第三方社区插件，安装前请确认包名拼写无误。",
        }),
    ]
}

fn is_curated(pkg: &str) -> bool {
    curated_catalog().iter().any(|c| c["pkg"].as_str() == Some(pkg))
}

fn read_checkin_by_provider() -> (String, BTreeMap<String, Value>) {
    let v = read_json(&magpie_config_dir().join("plugin-checkin.json"));
    let mut by_prov: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut day = String::new();
    if let Some(obj) = v.as_object() {
        for (k, row) in obj {
            let prov = k.split('|').next().unwrap_or("").to_string();
            if day.is_empty() {
                day = row.get("day").and_then(Value::as_str).unwrap_or("").to_string();
            }
            by_prov.entry(prov).or_default().push(row);
        }
    }
    let mut out = BTreeMap::new();
    for (prov, rows) in by_prov {
        let mut claimed = 0u32;
        let mut failed = 0u32;
        let mut ineligible = 0u32;
        let mut captcha = 0u32;
        let mut credits = 0f64;
        let mut samples: Vec<String> = Vec::new();
        for r in &rows {
            let outcome = r.get("outcome").and_then(Value::as_str).unwrap_or("other");
            match outcome {
                "claimed" => {
                    claimed += 1;
                    credits += r.get("credit").and_then(Value::as_f64).unwrap_or(0.0);
                }
                "ineligible" => ineligible += 1,
                "captcha" | "manual" => captcha += 1,
                _ => failed += 1,
            }
            if samples.len() < 3 {
                if let Some(msg) = r.get("msg").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let short: String = msg.chars().take(180).collect();
                    samples.push(short);
                } else if outcome == "claimed" {
                    let credit = r.get("credit").and_then(Value::as_f64).unwrap_or(0.0);
                    samples.push(format!("领到 {} 积分", credit));
                } else {
                    samples.push(format!("状态: {outcome}"));
                }
            }
        }
        out.insert(
            prov,
            json!({
                "accounts": rows.len(),
                "claimed": claimed,
                "failed": failed,
                "ineligible": ineligible,
                "captcha": captcha,
                "credits": credits,
                "samples": samples,
            }),
        );
    }
    (day, out)
}

fn window_summary(w: &Value) -> Value {
    json!({
        "name": w.get("name").and_then(Value::as_str).unwrap_or(""),
        "display": w.get("display").and_then(Value::as_str).unwrap_or(""),
        "used": w.get("used").and_then(Value::as_f64),
        "limit": w.get("limit").and_then(Value::as_f64),
        "unit": w.get("unit").and_then(Value::as_str).unwrap_or(""),
        "resetsAt": w.get("resetsAt").and_then(Value::as_str).unwrap_or(""),
    })
}

/// 读取额度：合并本地缓存 quotas.json 与网关实时 /magpie/quotas（若可用）。
fn collect_quotas_for_providers(prov_ids: &[String], live_quotas: Option<&Value>) -> Vec<Value> {
    let mut merged: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let local = read_json(&magpie_config_dir().join("quotas.json"));
    let mut ingest = |key: &str, at: &str, q: &Value| {
        let prov = q
            .get("provider")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| key.split('/').next().map(str::to_string))
            .unwrap_or_default();
        if !prov_ids.contains(&prov) {
            return;
        }
        let dedup = format!("{}|{}", prov, q.get("user").and_then(Value::as_str).unwrap_or(key));
        let windows: Vec<Value> = q
            .get("windows")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().take(4).map(window_summary).collect())
            .unwrap_or_default();
        if windows.is_empty() {
            return;
        }
        let entry = json!({
            "provider": prov,
            "name": q.get("name").and_then(Value::as_str).unwrap_or(&prov),
            "plan": q.get("plan").and_then(Value::as_str).unwrap_or(""),
            "user": q.get("user").and_then(Value::as_str).unwrap_or(""),
            "at": at,
            "windows": windows,
        });
        match merged.get(&dedup) {
            Some((prev_at, _)) if prev_at.as_str() >= at => {}
            _ => {
                merged.insert(dedup, (at.to_string(), entry));
            }
        }
    };
    if let Some(obj) = local.as_object() {
        for (k, row) in obj {
            let at = row.get("at").and_then(Value::as_str).unwrap_or("");
            if let Some(q) = row.get("quota") {
                ingest(k, at, q);
            }
        }
    }
    if let Some(lq) = live_quotas {
        if let Some(obj) = lq.as_object() {
            // 网关 /magpie/quotas 可能是 map（key→quota）或包一层对象
            for (k, row) in obj {
                let q = if row.get("quota").is_some() { &row["quota"] } else { row };
                ingest(k, row.get("at").and_then(Value::as_str).unwrap_or("live"), q);
            }
        } else if let Some(arr) = lq.as_array() {
            for q in arr {
                ingest("live", "live", q);
            }
        }
    }
    merged.into_values().map(|(_, v)| v).take(8).collect()
}

async fn list_json_raw(exe: &Path, force: bool) -> Result<Value, String> {
    if !force {
        let guard = list_cache().lock().await;
        if let Some((t, v)) = guard.as_ref() {
            if t.elapsed() < LIST_CACHE_TTL {
                return Ok(v.clone());
            }
        }
    }
    let out = run_magpie(exe, &["plugin", "list", "--json"], LIST_TIMEOUT_SECS).await;
    if !out.ok {
        return Err(if out.timed_out {
            format!("magpie plugin list 超时（>{LIST_TIMEOUT_SECS}s）")
        } else {
            let msg = out.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            format!("magpie plugin list 失败: {}", if msg.is_empty() { &out.stdout.lines().next().unwrap_or("CLI 非 0 退出") } else { msg })
                .chars().take(200).collect::<String>()
        });
    }
    let v: Value = serde_json::from_str(&out.stdout).map_err(|e| format!("解析 plugin list JSON 失败: {e}"))?;
    let mut guard = list_cache().lock().await;
    *guard = Some((Instant::now(), v.clone()));
    Ok(v)
}

async fn build_overview(kernel: &Kernel, force: bool) -> Value {
    let exe = find_magpie();
    let cfg = read_json(&crate::config::config_file());
    let base_url = cfg.get("llm").and_then(|l| l.get("base_url")).and_then(Value::as_str).unwrap_or("").to_string();
    let is_loopback = base_url.starts_with("http://127.0.0.1:") || base_url.starts_with("http://localhost:");
    let cur_provider = cfg.get("llm").and_then(|l| l.get("provider")).and_then(Value::as_str).unwrap_or("").to_string();

    // 网关状态（含实时模型数与额度）：只在 base_url 为本机回环时去探，避免外站慢请求拖住列表。
    let up_status = if is_loopback {
        match tokio::time::timeout(Duration::from_secs(8), dispatch_or_err(kernel, "llm-adapter", json!({"op": "upstream.status"}))).await {
            Ok(Ok(v)) => v,
            _ => json!({"up": false}),
        }
    } else {
        json!({"up": false})
    };
    let gateway_up = up_status.get("up").and_then(Value::as_bool).unwrap_or(false);
    let live_quotas = up_status.get("quotas");

    let Some(exe) = exe else {
        return json!({
            "ok": false,
            "magpieFound": false,
            "error": "未找到 magpie.exe（可在 MAGPIE_EXE 环境变量指定）",
            "catalog": curated_catalog(),
            "installed": [],
            "gateway": {"configured": is_loopback, "baseUrl": base_url, "up": false},
        });
    };

    let (raw, list_err) = match list_json_raw(&exe, force).await {
        Ok(v) => (v, None),
        Err(e) => (json!({}), Some(e)),
    };

    let loaded_arr = raw.get("loaded").and_then(Value::as_array).cloned().unwrap_or_default();
    let loaded_specs: Vec<String> = loaded_arr.iter().filter_map(|l| l.get("spec").and_then(Value::as_str).map(str::to_string)).collect();
    let plugins_arr = raw.get("plugins").and_then(Value::as_array).cloned().unwrap_or_default();
    let all_prov: Vec<Value> = raw.get("providers").and_then(Value::as_array).cloned().unwrap_or_default();

    // 配置里声明的 spec（即使本次加载失败也列出来，方便卸载/修复）
    let plugins_json = read_json(&magpie_config_dir().join("plugins.json"));
    let cfg_specs: Vec<String> = plugins_json
        .get("plugins")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|p| p.get("spec").and_then(Value::as_str).map(str::to_string)).collect())
        .unwrap_or_default();

    let mut specs: Vec<String> = Vec::new();
    let plugin_specs: Vec<String> = plugins_arr.iter().filter_map(|p| p.get("spec").and_then(Value::as_str).map(str::to_string)).collect();
    for s in cfg_specs.iter().chain(plugin_specs.iter()) {
        if !specs.contains(s) {
            specs.push(s.clone());
        }
    }

    let (checkin_day, checkin_map) = read_checkin_by_provider();
    let catalog = curated_catalog();

    let mut installed: Vec<Value> = Vec::new();
    for spec in &specs {
        let pkg = pkg_key_of_spec(spec);
        let enabled = loaded_specs.iter().any(|ls| pkg_key_of_spec(ls) == pkg);
        let provs: Vec<Value> = all_prov
            .iter()
            .filter(|p| p.get("spec").and_then(Value::as_str).map(|s| pkg_key_of_spec(s) == pkg).unwrap_or(false))
            .map(compact_provider)
            .collect();
        let mut prov_ids: Vec<String> = provs.iter().filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string)).collect();
        // loaded[].provides 补充 provider id（部分未加载成功的插件也能对上签到 provider 名）
        for l in &loaded_arr {
            if l.get("spec").and_then(Value::as_str).map(|s| pkg_key_of_spec(s) == pkg).unwrap_or(false) {
                if let Some(arr) = l.get("provides").and_then(Value::as_array) {
                    for id in arr.iter().filter_map(Value::as_str) {
                        if !prov_ids.iter().any(|x| x == id) {
                            prov_ids.push(id.to_string());
                        }
                    }
                }
            }
        }
        let prov_checkin: Vec<Value> = prov_ids
            .iter()
            .filter_map(|pid| checkin_map.get(pid).map(|c| json!({"provider": pid, "summary": c})))
            .collect();
        let quotas = collect_quotas_for_providers(&prov_ids, live_quotas);
        let cur_entry = catalog.iter().find(|c| c["pkg"].as_str() == Some(pkg.as_str())).cloned();
        let total_models: u64 = provs.iter().map(|p| p.get("modelCount").and_then(Value::as_u64).unwrap_or(0)).sum();
        let free_models: u64 = provs.iter().map(|p| p.get("freeModelCount").and_then(Value::as_u64).unwrap_or(0)).sum();
        let any_signed_in = provs.iter().any(|p| p.get("signedIn").and_then(Value::as_bool) == Some(true));

        installed.push(json!({
            "pkg": pkg,
            "spec": spec,
            "enabled": enabled,
            "providers": provs,
            "providerIds": prov_ids,
            "modelsCount": total_models,
            "freeModelCount": free_models,
            "anySignedIn": any_signed_in,
            "checkin": prov_checkin,
            "quotas": quotas,
            "curated": cur_entry.is_some(),
        }));
    }

    // 本地网关模型清单里的前若干 id（帮用户确认新装插件模型是否已出现）
    let gateway_models_sample: Value = up_status
        .get("models")
        .and_then(Value::as_u64)
        .map(|n| json!(n))
        .unwrap_or(Value::Null);

    json!({
        "ok": true,
        "magpieFound": true,
        "magpieExe": exe.to_string_lossy(),
        "listError": list_err,
        "cached": !force,
        "installed": installed,
        "catalog": catalog,
        "checkinDay": checkin_day,
        "gateway": {
            "configured": is_loopback,
            "baseUrl": base_url,
            "provider": cur_provider,
            "up": gateway_up,
            "modelCount": gateway_models_sample,
            "note": up_status.get("note").and_then(Value::as_str).unwrap_or(""),
        },
    })
}

/// GET /api/magpie-plugins?refresh=1
pub(crate) async fn magpie_plugins_list(stream: &mut TcpStream, kernel: &Kernel, query: &str) -> anyhow::Result<()> {
    let q = parse_query(query);
    let force = q.get("refresh").map(|v| v == "1" || v == "true").unwrap_or(false);
    let out = build_overview(kernel, force).await;
    json_resp(stream, 200, out).await
}

async fn refresh_models_after_change(kernel: &Kernel) -> Value {
    match tokio::time::timeout(Duration::from_secs(20), dispatch_or_err(kernel, "llm-adapter", json!({"op": "models.list"}))).await {
        Ok(Ok(v)) => {
            let count = v.get("models").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
            json!({"ok": count > 0, "count": count})
        }
        Ok(Err(e)) => {
            let msg = e.get("error").and_then(|x| x.get("message")).and_then(Value::as_str).unwrap_or("刷新失败");
            json!({"ok": false, "count": 0, "error": msg})
        }
        Err(_) => json!({"ok": false, "count": 0, "error": "拉取模型目录超时（20s）"}),
    }
}

/// 只停「监听本地网关回环端口且进程名为 magpie」的进程，然后重新拉起 serve。
/// 仅在用户显式点击「重启本地网关」时触发。
async fn restart_local_gateway(exe: &Path) -> Result<Value, String> {
    let cfg = read_json(&crate::config::config_file());
    let base = cfg.get("llm").and_then(|l| l.get("base_url")).and_then(Value::as_str).unwrap_or("");
    let is_loopback = base.starts_with("http://127.0.0.1:") || base.starts_with("http://localhost:");
    if !is_loopback {
        return Err("当前 llm.base_url 不是本机回环地址，拒绝自动重启网关（避免误杀其它服务）".to_string());
    }
    let after_host = base.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    let port: u16 = after_host.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(0);
    if port == 0 {
        return Err("无法从 base_url 解析网关端口".to_string());
    }

    // 找监听该端口的 PID（netstat 只读）
    let ns = run_proc("netstat.exe", &["-ano".to_string(), "-p".to_string(), "tcp".to_string()], None, &[], 15).await;
    let needle = format!(":{port}");
    let mut pids: Vec<u32> = Vec::new();
    for line in ns.stdout.lines() {
        if !line.contains("LISTENING") {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 && cols[1].ends_with(&needle) {
            if let Ok(pid) = cols[4].parse::<u32>() {
                if pid != 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
    }
    for pid in pids {
        let filter_arg = format!("PID eq {pid}");
        let tl = run_proc("tasklist.exe", &["/FI".to_string(), filter_arg, "/FO".to_string(), "CSV".to_string(), "/NH".to_string()], None, &[], 10).await;
        let first = tl.stdout.lines().next().unwrap_or("").to_lowercase();
        if !first.contains("magpie") {
            continue; // 不是 magpie 进程绝不杀
        }
        kill_pid_tree(pid).await;
    }
    // 等端口释放后交给上游统一启动逻辑（spawn_blocking 起 serve）
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let up = tokio::time::timeout(Duration::from_millis(400), tokio::net::TcpStream::connect(("127.0.0.1", port))).await.map(|r| r.is_ok()).unwrap_or(false);
        if !up {
            break;
        }
    }
    let exe_c = exe.to_path_buf();
    let log_path = crate::config::config_file().parent().map(|p| p.join(".magpie-serve.log"));
    let mut cmd = std::process::Command::new(&exe_c);
    cmd.args(["serve"]).stdin(std::process::Stdio::null());
    if let Some(p) = log_path {
        if let (Ok(o), Ok(e)) = (
            std::fs::OpenOptions::new().create(true).append(true).open(&p),
            std::fs::OpenOptions::new().create(true).append(true).open(&p),
        ) {
            cmd.stdout(std::process::Stdio::from(o));
            cmd.stderr(std::process::Stdio::from(e));
        } else {
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
    } else {
        cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Err(e) = tokio::task::spawn_blocking(move || { let mut c = cmd; c.spawn() }).await.map_err(|e| e.to_string())? {
        return Err(format!("重启 magpie serve 失败: {e}"));
    }
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let up = tokio::time::timeout(Duration::from_millis(400), tokio::net::TcpStream::connect(("127.0.0.1", port))).await.map(|r| r.is_ok()).unwrap_or(false);
        if up {
            return Ok(json!({"restarted": true, "port": port, "up": true}));
        }
    }
    Ok(json!({"restarted": true, "port": port, "up": false, "note": "已发起重启但端口暂未就绪，请稍后再试"}))
}

/// POST /api/magpie-plugins/action
pub(crate) async fn magpie_plugins_action(stream: &mut TcpStream, kernel: &Kernel, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_resp(stream, 400, bad_request(format!("body 非法 JSON: {e}"), None)).await,
    };
    let action = req.get("action").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let Some(exe) = find_magpie() else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie.exe"}})).await;
    };

    if action == "refresh_models" {
        let mr = refresh_models_after_change(kernel).await;
        return json_resp(stream, 200, json!({"ok": true, "modelsRefresh": mr})).await;
    }
    if action == "restart_gateway" {
        return match restart_local_gateway(&exe).await {
            Ok(v) => {
                invalidate_list_cache().await;
                let mut out = v.clone();
                out["modelsRefresh"] = refresh_models_after_change(kernel).await;
                json_resp(stream, 200, json!({"ok": true, "result": out})).await
            }
            Err(msg) => json_resp(stream, 400, bad_request(msg, None)).await,
        };
    }
    if action == "checkin" {
        let out = run_magpie(&exe, &["accounts", "checkin"], 180).await;
        let text = format!("{}\n{}", out.stdout, out.stderr);
        let lines: Vec<String> = text
            .lines()
            .map(|l| strip_ansi(l).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let lines: Vec<String> = lines.into_iter().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
        invalidate_list_cache().await;
        return json_resp(stream, 200, json!({"ok": out.ok, "timedOut": out.timed_out, "lines": lines})).await;
    }

    if action == "logout" {
        let provider = req.get("provider").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if !valid_provider_id(&provider) {
            return json_resp(stream, 400, bad_request("非法 provider（仅小写字母/数字/短横线）", Some("provider"))).await;
        }
        let out = run_magpie(&exe, &["plugin", "logout", &provider], 60).await;
        invalidate_list_cache().await;
        let msg = if out.ok { format!("已清除 {provider} 的登录态") } else { strip_ansi(&out.stderr).trim().chars().take(200).collect::<String>() };
        return json_resp(stream, 200, json!({"ok": out.ok, "message": msg})).await;
    }

    if !matches!(action.as_str(), "add" | "rm" | "on" | "off" | "update") {
        return json_resp(stream, 400, bad_request("action 仅支持 add / rm / on / off / update / checkin / logout / refresh_models / restart_gateway", Some("action"))).await;
    }

    let name = req.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if action != "update" && !valid_pkg_input(&name) {
        return json_resp(stream, 400, bad_request("非法包名（仅 npm 包名字符：字母数字 @ / . _ -，禁止以 - 开头）", Some("name"))).await;
    }

    if action == "add" {
        let pkg = pkg_key_of_spec(&name);
        if !is_curated(&pkg) && req.get("confirmRisk").and_then(Value::as_bool) != Some(true) {
            return json_resp(stream, 200, json!({
                "ok": false,
                "needConfirm": true,
                "message": format!("「{name}」不在精选目录里。非精选 / 第三方插件会把登录态交给社区代码处理，且可能只提供额度中转或网关路由、不一定支持签到。确认要继续安装吗？"),
            })).await;
        }
    }

    let (args, timeout_secs): (Vec<&str>, u64) = match action.as_str() {
        "add" => (vec!["plugin", "add", name.as_str()], 240),
        "rm" => (vec!["plugin", "rm", name.as_str()], 150),
        "on" => (vec!["plugin", "on", name.as_str()], 90),
        "off" => (vec!["plugin", "off", name.as_str()], 90),
        "update" => (vec!["plugin", "update"], 300),
        _ => unreachable!(),
    };

    let out = run_magpie(&exe, &args, timeout_secs).await;
    invalidate_list_cache().await;
    let stdout_tail: String = out.stdout.lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    let stderr_clean = strip_ansi(&out.stderr);
    let stderr_real = stderr_clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("sign-in has expired"))
        .last()
        .unwrap_or("")
        .to_string();

    if !out.ok {
        let reason = if out.timed_out {
            format!("命令执行超时（>{}s），已自动终止子进程树。请检查网络/镜像源后重试", timeout_secs)
        } else if !stderr_real.is_empty() {
            stderr_real.chars().take(300).collect::<String>()
        } else {
            stdout_tail.trim().chars().take(300).collect::<String>()
        };
        // T-20261231-06：联网动作（add/update）失败一律归类为 dns/tls/404/timeout，
        // 返回 K425 结构化错误，绝不把几百行 stderr 原样甩给前端（截尾进 error.detail）。
        if matches!(action.as_str(), "add" | "update") {
            let blob = format!("{}\n{}\n{}", out.stderr, out.stdout, out.error.clone().unwrap_or_default());
            let kind = crate::net::classify_error(&blob);
            let kind = if out.timed_out { "timeout" } else { kind };
            return json_resp(
                stream,
                200,
                json!({
                    "ok": false,
                    "action": action,
                    "message": crate::net::reason_text(kind),
                    "output": stdout_tail,
                    "error": {
                        "code": "K425",
                        "reason": kind,
                        "message": crate::net::reason_text(kind),
                        "detail": crate::net::tail_for_detail(&format!("{}\n{}", out.stderr, out.stdout), 12, 600),
                    },
                }),
            )
            .await;
        }
        return json_resp(stream, 200, json!({"ok": false, "action": action, "message": reason, "output": stdout_tail})).await;
    }

    let mut models_refresh = Value::Null;
    if matches!(action.as_str(), "add" | "rm" | "on" | "off" | "update") {
        models_refresh = refresh_models_after_change(kernel).await;
    }

    json_resp(stream, 200, json!({
        "ok": true,
        "action": action,
        "message": stdout_tail.trim(),
        "modelsRefresh": models_refresh,
    })).await
}

/// POST /api/magpie-plugins/login {provider, method?} → 后台交互式任务，立即返回 task_id。
pub(crate) async fn magpie_plugins_login_start(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await,
    };
    let provider = req.get("provider").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if !valid_provider_id(&provider) {
        return json_resp(stream, 400, bad_request("非法 provider（仅小写字母/数字/短横线，≤64 字符）", Some("provider"))).await;
    }
    let wanted = req.get("method").and_then(Value::as_str).map(str::to_string);
    let Some(exe) = find_magpie() else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie.exe"}})).await;
    };
    let raw = match list_json_raw(&exe, false).await {
        Ok(v) => v,
        Err(e) => return json_resp(stream, 502, json!({"ok": false, "error": {"code": "K502", "message": e}})).await,
    };
    let all_prov = raw.get("providers").and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(p) = all_prov.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(provider.as_str())) else {
        return json_resp(stream, 400, bad_request(format!("当前未安装该 provider 插件: {provider}"), Some("provider"))).await;
    };
    let method = match pick_method(p, wanted.as_deref()) {
        Ok(m) => m,
        Err(e) => {
            return json_resp(stream, 400, bad_request(e, Some("method"))).await;
        }
    };
    let method_obj = p
        .get("methods")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| m.get("label").and_then(Value::as_str) == Some(method.as_str()));
    let method_type = method_obj
        .and_then(|m| m.get("type").and_then(Value::as_str))
        .unwrap_or("oauth")
        .to_string();
    let method_keyless = method_obj
        .and_then(|m| m.get("keyless").and_then(Value::as_bool))
        .unwrap_or(false);

    // 同一 provider 已有正在跑的登录任务则直接复用，避免重复弹一堆浏览器窗口。
    let existing: Option<(String, String)> = {
        let map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for (_, t) in map.iter() {
            let st = t.lock().unwrap_or_else(|e| e.into_inner());
            if st.provider == provider && st.status == "running" {
                found = Some((st.id.clone(), st.method.clone()));
                break;
            }
        }
        found
    };
    if let Some((tid, m)) = existing {
        return json_resp(stream, 200, json!({"ok": true, "taskId": tid, "reused": true, "method": m})).await;
    }

    let kind = method_kind(&json!({"label": method.as_str(), "type": method_type.as_str()}));
    let init_msg = match kind {
        "local-import" => "正在读取本机客户端已登录的登录态（此方式不会打开浏览器；若本机未登录客户端，请改用密钥方式）…",
        "api" => "正在启动密钥方式登录（不会弹网页；下方出现输入框时请依次填入对应密钥/参数）…",
        "form" => "正在启动登录（如需填写企业域名/令牌等参数，请在下方输入框依次提交）…",
        _ => "正在启动网页登录（将自动打开系统浏览器；若未弹出，请点击下方「在浏览器打开」按钮）…",
    };

    let id = format!("lg-{}", rand_hex(6));
    let now = now_ms();
    let shared = Arc::new(Mutex::new(LoginState {
        id: id.clone(),
        provider: provider.clone(),
        method: method.clone(),
        method_type: method_type.clone(),
        status: "running".to_string(),
        urls: Vec::new(),
        log: String::new(),
        started_at: now,
        ended_at: None,
        message: init_msg.to_string(),
        awaiting: Value::Null,
        tail: String::new(),
        answered_log_len: 0,
        last_output_ms: now,
        asked_silent_key: false,
        auto_opened: None,
        cancelled: false,
        pid: None,
    }));

    // 控制 map 体积：超过 32 条时清最早的已结束任务
    {
        let mut map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 32 {
            let done_ids: Vec<String> = map.iter().filter(|(_, t)| t.lock().unwrap_or_else(|e| e.into_inner()).status != "running").map(|(k, _)| k.clone()).take(16).collect();
            for k in done_ids {
                login_ios().lock().unwrap_or_else(|e| e.into_inner()).remove(&k);
                map.remove(&k);
            }
        }
        map.insert(id.clone(), shared.clone());
    }

    let id_for_task = id.clone();
    let method_for_task = method.clone();
    tokio::spawn(async move {
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.args(["plugin", "login", &provider, &method_for_task])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let mut st = shared.lock().unwrap_or_else(|x| x.into_inner());
                st.status = "failed".to_string();
                st.message = format!("启动登录子进程失败: {e}");
                st.ended_at = Some(now_ms());
                return;
            }
        };
        let pid = child.id();
        if let Some(s) = child.stdin.take() {
            let io = Arc::new(tokio::sync::Mutex::new(LoginIo { stdin: s, first_answer: String::new() }));
            login_ios().lock().unwrap_or_else(|e| e.into_inner()).insert(id_for_task.clone(), io);
        }
        {
            let mut st = shared.lock().unwrap_or_else(|x| x.into_inner());
            st.pid = pid;
        }

        let stdout_reader = spawn_pump(child.stdout.take(), shared.clone());
        let stderr_reader = spawn_pump(child.stderr.take(), shared.clone());

        let mut ticker = tokio::time::interval(Duration::from_millis(400));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
        let timeout_sleep = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout_sleep);
        let wait_fut = child.wait();
        tokio::pin!(wait_fut);

        let mut exit_code: Option<i32> = None;
        let exit_kind: Option<&'static str> = loop {
            tokio::select! {
                res = &mut wait_fut => {
                    break match res {
                        Ok(s) if s.success() => Some("done"),
                        Ok(s) => { exit_code = s.code(); Some("failed") }
                        Err(_) => Some("failed"),
                    };
                }
                _ = &mut timeout_sleep => {
                    break Some("timeout");
                }
                _ = ticker.tick() => {
                    check_interactive_prompt(&shared, &method_type, method_keyless, &provider);
                }
            }
        };

        if matches!(exit_kind, Some("timeout")) {
            let mut st = shared.lock().unwrap_or_else(|x| x.into_inner());
            st.status = "timeout".to_string();
        }
        if let Some(p) = pid {
            let need_kill = exit_kind == Some("timeout");
            if need_kill {
                kill_pid_tree(p).await;
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), async { let _ = stdout_reader.await; let _ = stderr_reader.await; }).await;
        login_ios().lock().unwrap_or_else(|e| e.into_inner()).remove(&id_for_task);

        {
            let mut st = shared.lock().unwrap_or_else(|x| x.into_inner());
            if st.cancelled {
                st.status = "cancelled".to_string();
                st.message = "已手动取消登录".to_string();
            } else if exit_kind == Some("done") {
                st.status = "done".to_string();
                st.message = format!("{provider} 登录成功，登录态已保存");
            } else if exit_kind == Some("timeout") {
                st.status = "timeout".to_string();
                st.message = "登录超过 600 秒未完成，已自动取消；若已在网页完成授权可点刷新确认，或重新发起登录".to_string();
            } else {
                st.status = "failed".to_string();
                // 把插件真实报错尾部带给用户（例如「未检测到本机 JoyClaw 客户端登录态…」）
                let tail_log: String = {
                    let clean_tail: String = st.log.chars().rev().take(600).collect::<String>().chars().rev().collect();
                    clean_tail
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty() && !l.starts_with("Sign in") && !l.starts_with("http"))
                        .last()
                        .unwrap_or("")
                        .chars()
                        .take(260)
                        .collect()
                };
                st.message = if !tail_log.is_empty() {
                    format!("登录未完成（退出码 {:?}）：{tail_log}", exit_code)
                } else {
                    format!("登录未完成（退出码 {:?}）。可展开下方日志查看原因后重试", exit_code)
                };
            }
            st.awaiting = Value::Null;
            st.ended_at = Some(now_ms());
        }
        tokio::spawn(async {
            invalidate_list_cache().await;
        });
    });

    json_resp(stream, 200, json!({"ok": true, "taskId": id, "method": method})).await
}

fn spawn_pump<R: AsyncRead + Unpin + Send + 'static>(r: Option<R>, st_arc: Arc<Mutex<LoginState>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(mut r) = r else { return };
        let mut buf = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    let mut clean_total = String::new();
                    loop {
                        match std::str::from_utf8(&pending) {
                            Ok(s) => {
                                clean_total.push_str(s);
                                pending.clear();
                                break;
                            }
                            Err(e) => {
                                let valid = e.valid_up_to();
                                if valid > 0 {
                                    if let Ok(s) = std::str::from_utf8(&pending[..valid]) {
                                        clean_total.push_str(s);
                                    }
                                    pending.drain(..valid);
                                }
                                match e.error_len() {
                                    Some(bad_len) => {
                                        clean_total.push('�');
                                        if bad_len <= pending.len() {
                                            pending.drain(..bad_len);
                                        } else {
                                            pending.clear();
                                            break;
                                        }
                                    }
                                    None => break,
                                }
                            }
                        }
                    }
                    if clean_total.is_empty() {
                        continue;
                    }
                    let clean = strip_ansi(&clean_total);
                    let mut new_urls: Vec<String> = Vec::new();
                    let mut msg_note: Option<String> = None;
                    let mut open_target: Option<String> = None;
                    {
                        let mut st = st_arc.lock().unwrap_or_else(|x| x.into_inner());
                        extract_urls(&clean, &mut st.urls);
                        for line in clean.split(['\n', '\r']) {
                            if !line.contains("http") {
                                continue;
                            }
                            let mut lurls: Vec<String> = Vec::new();
                            extract_urls(line, &mut lurls);
                            for u in lurls {
                                if !new_urls.contains(&u) {
                                    new_urls.push(u.clone());
                                }
                                // 若 Magpie 自身标记 opened=true 未弹窗（或浏览器被拦截），仅对明确的登录链接兜底打开一次。
                                if st.auto_opened.is_none()
                                    && looks_like_login_url(&u, line)
                                    && (line.to_ascii_lowercase().contains("go to") || line.to_ascii_lowercase().contains("open this"))
                                {
                                    st.auto_opened = Some(u.clone());
                                    open_target = Some(u.clone());
                                    msg_note = Some("已为你打开系统默认浏览器（如未看到浏览器窗口，也可点击下方链接/按钮）".to_string());
                                }
                            }
                        }
                        st.log.push_str(&clean);
                        if st.log.len() > 14_000 {
                            let keep: String = st.log.chars().rev().take(11_000).collect::<String>().chars().rev().collect();
                            st.log = keep;
                        }
                        st.tail.push_str(&clean);
                        if let Some(pos) = st.tail.rfind(['\n', '\r']) {
                            st.tail = st.tail[pos + 1..].to_string();
                        }
                        if st.tail.chars().count() > 320 {
                            st.tail = st.tail.chars().rev().take(320).collect::<String>().chars().rev().collect();
                        }
                        st.last_output_ms = now_ms();
                        if let Some(m) = msg_note {
                            st.message = m;
                        }
                    }
                    if let Some(u) = open_target {
                        let _ = open_url_in_browser(&u);
                    }
                }
            }
        }
    })
}

/// 空闲 1s 左右时从输出尾段推断 CLI 正在等待的 stdin 输入，转成面板表单。
fn check_interactive_prompt(st_arc: &Arc<Mutex<LoginState>>, method_type: &str, method_keyless: bool, provider: &str) {
    let mut st = st_arc.lock().unwrap_or_else(|x| x.into_inner());
    if st.status != "running" || st.cancelled || !st.awaiting.is_null() {
        return;
    }
    let now = now_ms();
    let quiet_ms = now.saturating_sub(st.last_output_ms);
    if quiet_ms < 1100 {
        return;
    }
    let tail_trim = st.tail.trim().to_string();
    let tail_low = tail_trim.to_ascii_lowercase();
    if tail_low.ends_with("code:") {
        st.awaiting = json!({
            "kind": "code",
            "prompt": "粘贴浏览器页面显示的授权码（Code）后提交",
            "secret": false,
            "hint": "授权码只在本次登录有效；提交后无需按回车，直接点「提交」",
        });
        return;
    }
    if !tail_trim.is_empty() {
        // 排除 spinner / 纯状态提示残留：只认本任务开始后或上次作答后有新输出的尾段
        let has_new_output = st.log.len() != st.answered_log_len;
        if !has_new_output || tail_trim.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)) {
            return;
        }
        // 过滤纯提示说明（如 instructions 尾段）误判为提问：必须像提示语（不以句号结尾的完整句也可作为 label）
        let looks_secret = tail_low.contains("key")
            || tail_low.contains("token")
            || tail_low.contains("password")
            || tail_low.contains("secret")
            || tail_low.contains("pat")
            || tail_low.contains("ptkey")
            || tail_trim.contains("密钥")
            || tail_trim.contains("密码")
            || tail_trim.contains("令牌");
        st.awaiting = json!({
            "kind": "text",
            "prompt": tail_trim.chars().take(220).collect::<String>(),
            "secret": looks_secret,
            "hint": "按提示输入后点「提交」（支持多行 JSON/密钥，会自动合并为单行）",
        });
        return;
    }
    // api 类型在非 keyless 下，所有 prompts 之后会静默调用 secret("key") 读一行（无提示输出）
    if method_type == "api" && !method_keyless && !st.asked_silent_key {
        if now.saturating_sub(st.started_at) >= 2500 && quiet_ms >= 1600 {
            st.asked_silent_key = true;
            st.awaiting = json!({
                "kind": "key",
                "prompt": format!("{provider} · API Key 密钥提交确认"),
                "secret": true,
                "hint": "若上一步已填过 API Key，留空直接点「提交」即可沿用上一项；否则请填入该渠道的 API Key",
            });
        }
    }
}

/// POST /api/magpie-plugins/login-input {id, input} → 向登录子进程 stdin 写入一行答案。
pub(crate) async fn magpie_plugins_login_input(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await,
    };
    let id = req.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let raw_input = req.get("input").and_then(Value::as_str).unwrap_or("");
    if raw_input.chars().count() > 80_000 {
        return json_resp(stream, 400, bad_request("输入内容过长（上限 80000 字符）", Some("input"))).await;
    }
    let (task, io) = {
        let map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        let io_map = login_ios().lock().unwrap_or_else(|e| e.into_inner());
        (map.get(&id).cloned(), io_map.get(&id).cloned())
    };
    let (Some(task), Some(io)) = (task, io) else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "登录任务已结束或不存在，请重新发起登录"}})).await;
    };
    let not_running = {
        let st = task.lock().unwrap_or_else(|e| e.into_inner());
        if st.status != "running" { Some(st.status.clone()) } else { None }
    };
    if let Some(st_status) = not_running {
        return json_resp(stream, 409, bad_request(format!("登录任务当前状态为 {st_status}，无法继续输入"), None)).await;
    }
    let mut io_guard = io.lock().await;
    let kind = task.lock().unwrap_or_else(|e| e.into_inner()).awaiting.get("kind").and_then(Value::as_str).unwrap_or("text").to_string();
    let mut value = sanitize_login_input(raw_input);
    if kind == "key" && value.is_empty() {
        if !io_guard.first_answer.is_empty() {
            value = io_guard.first_answer.clone();
        } else {
            value = task.lock().unwrap_or_else(|e| e.into_inner()).method.clone();
        }
    }
    let write_res = async {
        io_guard.stdin.write_all(value.as_bytes()).await?;
        io_guard.stdin.write_all(b"\n").await?;
        io_guard.stdin.flush().await
    }
    .await;
    if let Err(e) = write_res {
        return json_resp(stream, 500, bad_request(format!("写入登录输入失败（子进程可能已退出）：{e}"), None)).await;
    }
    if io_guard.first_answer.is_empty() && !value.is_empty() {
        io_guard.first_answer = value.chars().take(4000).collect();
    }
    drop(io_guard);

    {
        let mut st = task.lock().unwrap_or_else(|e| e.into_inner());
        st.tail.clear();
        st.log.push_str("\n[已提交一项输入]\n");
        st.answered_log_len = st.log.len();
        st.last_output_ms = now_ms();
        st.awaiting = Value::Null;
        st.message = "已提交输入，正在处理（若校验未通过会在下方日志显示原因并重新询问）…".to_string();
    }
    json_resp(stream, 200, json!({"ok": true})).await
}

/// POST /api/magpie-plugins/login-open {id?, url?} → 用系统默认浏览器打开登录页。
pub(crate) async fn magpie_plugins_login_open(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let mut url = req.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if url.is_empty() {
        let id = req.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = map.get(&id) {
            let st = t.lock().unwrap_or_else(|e| e.into_inner());
            url = st.urls.first().cloned().unwrap_or_default();
        }
    }
    match open_url_in_browser(&url) {
        Ok(()) => json_resp(stream, 200, json!({"ok": true})).await,
        Err(e) => json_resp(stream, 400, bad_request(e, Some("url"))).await,
    }
}

/// POST /api/magpie-plugins/login-cancel {id} → 终止后台登录任务并清理子进程树。
pub(crate) async fn magpie_plugins_login_cancel(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let id = req.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let task = login_tasks().lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned();
    let Some(task) = task else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "登录任务不存在"}})).await;
    };
    let pid = {
        let mut st = task.lock().unwrap_or_else(|e| e.into_inner());
        st.cancelled = true;
        st.awaiting = Value::Null;
        st.pid
    };
    login_ios().lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    if let Some(p) = pid {
        kill_pid_tree(p).await;
    }
    {
        let mut st = task.lock().unwrap_or_else(|e| e.into_inner());
        if st.status == "running" {
            st.status = "cancelled".to_string();
            st.message = "已手动取消登录".to_string();
            st.ended_at = Some(now_ms());
        }
    }
    json_resp(stream, 200, json!({"ok": true})).await
}

/// GET /api/magpie-plugins/login-status?id=... 或 ?provider=...
pub(crate) async fn magpie_plugins_login_status(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let q = parse_query(query);
    let id = q.get("id").cloned().unwrap_or_default();
    let provider_q = q.get("provider").cloned().unwrap_or_default();
    let task = {
        let map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        if !id.is_empty() {
            map.get(&id).cloned()
        } else if !provider_q.is_empty() {
            let mut running: Option<(u64, Arc<Mutex<LoginState>>)> = None;
            let mut latest: Option<(u64, Arc<Mutex<LoginState>>)> = None;
            for t in map.values() {
                let (p, st_status, started) = {
                    let st = t.lock().unwrap_or_else(|e| e.into_inner());
                    (st.provider.clone(), st.status.clone(), st.started_at)
                };
                if p == provider_q {
                    if latest.as_ref().map(|(ts, _)| started >= *ts).unwrap_or(true) {
                        latest = Some((started, t.clone()));
                    }
                    if st_status == "running" && running.as_ref().map(|(ts, _)| started >= *ts).unwrap_or(true) {
                        running = Some((started, t.clone()));
                    }
                }
            }
            running.or(latest).map(|(_, t)| t)
        } else {
            None
        }
    };
    match task {
        Some(t) => {
            let body = {
                let st = t.lock().unwrap_or_else(|e| e.into_inner());
                let log_tail: String = st.log.chars().rev().take(5000).collect::<String>().chars().rev().collect();
                json!({
                    "ok": true,
                    "id": st.id,
                    "provider": st.provider,
                    "method": st.method,
                    "methodType": st.method_type,
                    "status": st.status,
                    "urls": st.urls,
                    "message": st.message,
                    "log": log_tail,
                    "awaiting": st.awaiting,
                    "autoOpenedUrl": st.auto_opened,
                    "startedAt": st.started_at,
                    "endedAt": st.ended_at,
                })
            };
            json_resp(stream, 200, body).await
        }
        None => json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "登录任务不存在或已清理"}})).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkg_key_parsing() {
        assert_eq!(pkg_key_of_spec("@magpie-community/opencode-zcode-auth@latest"), "@magpie-community/opencode-zcode-auth");
        assert_eq!(pkg_key_of_spec("@scope/pkg@0.1.0"), "@scope/pkg");
        assert_eq!(pkg_key_of_spec("officeace-auth@1.2.3"), "officeace-auth");
        assert_eq!(pkg_key_of_spec("officeace-auth"), "officeace-auth");
        assert_eq!(pkg_key_of_spec("npm:magpie-modelscope-hub"), "magpie-modelscope-hub");
    }

    #[test]
    fn pkg_input_validation_blocks_flags_and_injection() {
        assert!(valid_pkg_input("@magpie-community/opencode-zcode-auth"));
        assert!(valid_pkg_input("magpie-modelscope-hub"));
        assert!(valid_pkg_input("npm:officeace-auth"));
        assert!(!valid_pkg_input("-y"));
        assert!(!valid_pkg_input("--registry=http://evil"));
        assert!(!valid_pkg_input("foo && whoami"));
        assert!(!valid_pkg_input("foo; rm -rf /"));
        assert!(!valid_pkg_input("foo bar"));
        assert!(!valid_pkg_input(""));
        assert!(!valid_pkg_input("foo;echo"));
    }

    #[test]
    fn provider_and_method_guards() {
        assert!(valid_provider_id("trae-cn"));
        assert!(!valid_provider_id("Trae_CN"));
        assert!(!valid_provider_id("-bad"));
        let p = json!({
            "methods": [
                {"label": "API key", "type": "api", "placeholder": "sk-..."},
                {"label": "WorkBuddy account (browser)", "type": "oauth"}
            ]
        });
        assert_eq!(pick_method(&p, None).unwrap(), "WorkBuddy account (browser)");
        // 密钥类方式现在也支持面板交互输入，允许显式指定
        assert_eq!(pick_method(&p, Some("API key")).unwrap(), "API key");
        assert_eq!(method_kind(&json!({"label": "API key", "type": "api"})), "api");

        // JoyClaw 形态：无 browser 方法，默认不选本机导入（避免误以为没弹网页），且允许指定 API Key 方式
        let joy = json!({
            "methods": [
                {"label": "从本机 JoyClaw 客户端导入（推荐）", "type": "oauth"},
                {"label": "粘贴 ptKey / 上传配置文件登录", "type": "api"},
                {"label": "粘贴 JoyClaw API Key（免客户端）", "type": "api"}
            ]
        });
        assert_eq!(method_kind(&joy["methods"][0]), "local-import");
        assert_eq!(pick_method(&joy, None).unwrap(), "粘贴 ptKey / 上传配置文件登录");
        assert_eq!(pick_method(&joy, Some("粘贴 JoyClaw API Key（免客户端）")).unwrap(), "粘贴 JoyClaw API Key（免客户端）");
        assert!(pick_method(&joy, Some("--evil")).is_err());
        assert!(pick_method(&joy, Some("不存在的方式")).is_err());
    }

    #[test]
    fn input_and_url_helpers() {
        assert_eq!(sanitize_login_input("  {\n  \"ptKey\": \"abc\"\n}\n"), "{   \"ptKey\": \"abc\" }");
        assert_eq!(sanitize_login_input("abc\0def"), "abcdef");
        assert!(looks_like_login_url("https://passport.jd.com/oauth?x=1", ""));
        assert!(looks_like_login_url("https://example.com/abc123", "Sign in in your browser, go to:"));
        assert!(!looks_like_login_url("file:///C:/evil.exe", ""));
        assert!(!looks_like_login_url("https://agentrs.jd.com/api/config", "错误：请求接口失败"));
    }

    #[test]
    fn ansi_and_url_extract() {
        let raw = "\x1b[32mOpen https://zcode.z.ai/auth?token=abc123.\x1b[0m\nnext";
        let clean = strip_ansi(raw);
        assert_eq!(clean, "Open https://zcode.z.ai/auth?token=abc123.\nnext");
        let mut urls = Vec::new();
        extract_urls(&clean, &mut urls);
        assert_eq!(urls, vec!["https://zcode.z.ai/auth?token=abc123"]);
    }
}
