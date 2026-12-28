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
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;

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
    status: String, // running | done | failed | timeout
    urls: Vec<String>,
    log: String,
    started_at: u64,
    ended_at: Option<u64>,
    message: String,
}

static LOGIN_TASKS: OnceLock<Mutex<BTreeMap<String, Arc<Mutex<LoginState>>>>> = OnceLock::new();

fn list_cache() -> &'static ListCache {
    LIST_CACHE.get_or_init(|| tokio::sync::Mutex::new(None))
}

fn login_tasks() -> &'static Mutex<BTreeMap<String, Arc<Mutex<LoginState>>>> {
    LOGIN_TASKS.get_or_init(|| Mutex::new(BTreeMap::new()))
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
    run_proc(&exe.to_string_lossy(), &owned, None, &[], timeout_secs).await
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

fn method_usable(m: &Value) -> bool {
    let label = m.get("label").and_then(Value::as_str).unwrap_or("").trim();
    !label.is_empty() && m.get("placeholder").is_none() && !label.contains("输入")
}

fn pick_method(p: &Value, wanted: Option<&str>) -> Result<String, String> {
    let ms = p.get("methods").and_then(Value::as_array).cloned().unwrap_or_default();
    let usable: Vec<String> = ms
        .iter()
        .filter(|m| method_usable(m))
        .filter_map(|m| m.get("label").and_then(Value::as_str).map(|s| s.trim().to_string()))
        .collect();
    if let Some(w) = wanted.map(str::trim).filter(|s| !s.is_empty()) {
        if usable.iter().any(|u| u == w) {
            return Ok(w.to_string());
        }
        return Err(format!(
            "该登录方式不支持面板内自动完成（需要手动输入或不存在）: {w}。可在终端运行: magpie plugin login <provider>"
        ));
    }
    if let Some(b) = usable.iter().find(|l| l.contains("browser")) {
        return Ok(b.clone());
    }
    if let Some(b) = usable.iter().find(|l| l.contains("CLI's or")) {
        return Ok(b.clone());
    }
    usable
        .into_iter()
        .next()
        .ok_or_else(|| "该 provider 没有可在面板内自动完成的登录方式（可能需粘贴 API Key），请在终端运行 magpie plugin login <provider>".to_string())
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
        .map(|m| {
            json!({
                "label": m.get("label").and_then(Value::as_str).unwrap_or("").trim(),
                "type": m.get("type").and_then(Value::as_str).unwrap_or(""),
                "usable": method_usable(m),
            })
        })
        .filter(|m| m.get("label").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false))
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
    json!({
        "id": p.get("id").and_then(Value::as_str).unwrap_or(""),
        "name": p.get("name").and_then(Value::as_str).unwrap_or(""),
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

/// POST /api/magpie-plugins/login {provider, method?} → 后台任务，立即返回 task_id。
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
            let msg = e.replace("<provider>", &provider);
            return json_resp(stream, 400, bad_request(msg, Some("method"))).await;
        }
    };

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

    let id = format!("lg-{}", rand_hex(6));
    let shared = Arc::new(Mutex::new(LoginState {
        id: id.clone(),
        provider: provider.clone(),
        method: method.clone(),
        status: "running".to_string(),
        urls: Vec::new(),
        log: String::new(),
        started_at: now_ms(),
        ended_at: None,
        message: format!("正在启动登录（方式：{method}），浏览器会自动打开；若没弹出可点下方链接"),
    }));

    // 控制 map 体积：超过 32 条时清最早的已结束任务
    {
        let mut map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 32 {
            let done_ids: Vec<String> = map.iter().filter(|(_, t)| t.lock().unwrap_or_else(|e| e.into_inner()).status != "running").map(|(k, _)| k.clone()).take(16).collect();
            for k in done_ids {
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
            .stdin(std::process::Stdio::null())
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

        let spawn_reader = |r: Option<tokio::process::ChildStdout>, is_err: bool, st_arc: Arc<Mutex<LoginState>>| {
            tokio::spawn(async move {
                let Some(r) = r else { return };
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = strip_ansi(&line);
                    if clean.trim().is_empty() {
                        continue;
                    }
                    let mut st = st_arc.lock().unwrap_or_else(|x| x.into_inner());
                    extract_urls(&clean, &mut st.urls);
                    if st.log.len() < 6000 {
                        st.log.push_str(&clean);
                        st.log.push('\n');
                    }
                    let _ = is_err;
                }
            })
        };
        let stderr_reader = spawn_reader_stderr(child.stderr.take(), shared.clone());
        let stdout_reader = spawn_reader(child.stdout.take(), false, shared.clone());

        let waited = tokio::time::timeout(Duration::from_secs(180), child.wait()).await;
        let (status_str, msg) = match waited {
            Ok(Ok(s)) if s.success() => ("done", format!("{provider} 登录成功，登录态已保存")),
            Ok(Ok(s)) => ("failed", format!("登录未完成（退出码 {:?}）。若浏览器流程超时或被取消，可重新点登录", s.code())),
            Ok(Err(e)) => ("failed", format!("登录进程异常结束: {e}")),
            Err(_) => {
                if let Some(p) = pid {
                    kill_pid_tree(p).await;
                }
                ("timeout", "登录超过 180 秒未完成，已自动取消；如已扫码/授权成功可刷新列表确认".to_string())
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), async { let _ = stdout_reader.await; let _ = stderr_reader.await; }).await;
        {
            let mut st = shared.lock().unwrap_or_else(|x| x.into_inner());
            st.status = status_str.to_string();
            st.message = msg;
            st.ended_at = Some(now_ms());
        }
        let _ = id_for_task;
    });

    json_resp(stream, 200, json!({"ok": true, "taskId": id, "method": method})).await
}

fn spawn_reader_stderr(r: Option<tokio::process::ChildStderr>, st_arc: Arc<Mutex<LoginState>>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(r) = r else { return };
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let clean = strip_ansi(&line);
            if clean.trim().is_empty() {
                continue;
            }
            let mut st = st_arc.lock().unwrap_or_else(|x| x.into_inner());
            extract_urls(&clean, &mut st.urls);
            if st.log.len() < 6000 {
                st.log.push_str(&clean);
                st.log.push('\n');
            }
        }
    })
}

/// GET /api/magpie-plugins/login-status?id=...
pub(crate) async fn magpie_plugins_login_status(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let q = parse_query(query);
    let id = q.get("id").cloned().unwrap_or_default();
    let task = {
        let map = login_tasks().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&id).cloned()
    };
    match task {
        Some(t) => {
            let body = {
                let st = t.lock().unwrap_or_else(|e| e.into_inner());
                json!({
                    "ok": true,
                    "id": st.id,
                    "provider": st.provider,
                    "method": st.method,
                    "status": st.status,
                    "urls": st.urls,
                    "message": st.message,
                    "log": st.log.chars().take(1200).collect::<String>(),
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
                {"label": "API key", "placeholder": "sk-..."},
                {"label": "WorkBuddy account (browser)", "type": "oauth"}
            ]
        });
        assert_eq!(pick_method(&p, None).unwrap(), "WorkBuddy account (browser)");
        assert!(pick_method(&p, Some("API key")).is_err());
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
