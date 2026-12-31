//! 网络地基：子进程代理环境与联网错误归类。
//!
//! 为什么要有这一层：宿主 spawn 的子进程（Magpie CLI / bun / npm 等）默认只继承宿主
//! 自身的环境变量，而 Windows 的系统代理（WinINet）对它们是隐形的——Node/bun 只读
//! `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`。用户装了加速器却「host 里下载还是超时」，
//! 根因就在这。故所有联网子进程统一从 [`proxy_env`] 取代理变量。
//!
//! 语义（config.json 的 `net` 段）：
//! - `proxy: "auto"`（缺省）：沿用进程环境里已有的 `HTTPS_PROXY`/`HTTP_PROXY`。
//!   今天没配代理就是没有——**默认不改变现有行为**。
//! - `proxy: "off"`：一条代理变量都不下发。
//! - `proxy: "http://..."`：手填地址，按该 URL 下发。
//! - `no_proxy`：显式配了就用配的，没配补 `127.0.0.1,localhost`（回环永远不该走代理）。

use serde_json::Value;

/// 默认回环白名单：本机回环流量走代理是纯浪费且常直接失败。
pub const DEFAULT_NO_PROXY: &str = "127.0.0.1,localhost";
/// 默认 npm 镜像（官方源；国内用户可换成 npmmirror）。
pub const DEFAULT_NPM_REGISTRY: &str = "https://registry.npmjs.org";
/// 默认联网超时（秒）。
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// `net` 段的默认值（config.json 缺这一段时生效的形态）。
pub fn net_defaults() -> Value {
    serde_json::json!({
        "proxy": "auto",
        "no_proxy": DEFAULT_NO_PROXY,
        "npm_registry": DEFAULT_NPM_REGISTRY,
        "timeout_secs": DEFAULT_TIMEOUT_SECS,
    })
}

fn net_field<'a>(cfg: &'a Value, key: &str) -> Option<&'a Value> {
    cfg.get("net").and_then(|n| n.get(key))
}

fn str_field(cfg: &Value, key: &str) -> Option<String> {
    net_field(cfg, key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 读 `net.npm_registry`（缺省回官方源）。
pub fn npm_registry() -> String {
    let cfg = crate::config::load_config();
    str_field(&cfg, "npm_registry").unwrap_or_else(|| DEFAULT_NPM_REGISTRY.to_string())
}

/// 读 `net.timeout_secs`（缺省 120，下限 1）。
pub fn timeout_secs() -> u64 {
    let cfg = crate::config::load_config();
    net_field(&cfg, "timeout_secs")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .map(|v| v.max(1))
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

/// 已有代理的来源判定（纯函数，便于单测）：`mode` 为 `auto` 时用进程 env，手填 URL 时原样用。
fn pick_proxy(mode: &str, env_proxy: Option<String>) -> Option<String> {
    let m = mode.trim().to_ascii_lowercase();
    match m.as_str() {
        "" | "auto" => env_proxy.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        "off" | "none" | "disabled" | "0" | "false" => None,
        other => Some(other.to_string()),
    }
}

/// 进程环境里已有的代理（`HTTPS_PROXY` 优先，其次 `HTTP_PROXY`/`ALL_PROXY`，大小写都认）。
fn env_proxy() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// 该下发给联网子进程的环境变量（代理 + NO_PROXY）。
///
/// `off` → 空（一条都不动）；`auto` 且进程没代理 → 空（与今天行为一致）；
/// 有代理 → `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` + `NO_PROXY`。
pub fn proxy_env() -> Vec<(String, String)> {
    let cfg = crate::config::load_config();
    let mode = str_field(&cfg, "proxy").unwrap_or_else(|| "auto".to_string());
    proxy_env_with(&mode, env_proxy(), str_field(&cfg, "no_proxy"))
}

fn proxy_env_with(mode: &str, env_proxy: Option<String>, no_proxy: Option<String>) -> Vec<(String, String)> {
    let Some(url) = pick_proxy(mode, env_proxy) else {
        return Vec::new();
    };
    let hosts = no_proxy.unwrap_or_else(|| DEFAULT_NO_PROXY.to_string());
    vec![
        ("HTTP_PROXY".to_string(), url.clone()),
        ("HTTPS_PROXY".to_string(), url.clone()),
        ("ALL_PROXY".to_string(), url),
        ("NO_PROXY".to_string(), hosts.clone()),
        ("no_proxy".to_string(), hosts),
    ]
}

/// npm 系（bun add / npm install）额外要的几个变量：镜像源 + 代理（npm 读小写 `npm_config_*`，
/// 且不认 `HTTP_PROXY` 之外还要自己这一份）。
pub fn npm_env() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let registry = npm_registry();
    out.push(("npm_config_registry".to_string(), registry));
    if let Some(url) = proxy_env().into_iter().find(|(k, _)| k == "HTTPS_PROXY").map(|(_, v)| v) {
        out.push(("npm_config_proxy".to_string(), url.clone()));
        out.push(("npm_config_https_proxy".to_string(), url));
    }
    out
}

/// 联网失败归类：`dns` | `tls` | `404` | `timeout` | `other`。
///
/// 判定顺序有讲究：先认 TLS/证书（常同时含 "not found" 之类的噪声词），再认 DNS，
/// 然后才认 404 与超时——否则「certificate not found」会被当成 404。
pub fn classify_error(raw: &str) -> &'static str {
    let s = raw.to_lowercase();
    if [
        "certificate",
        "self signed",
        "self-signed",
        "tls",
        "ssl",
        "handshake",
        "unable to verify",
        "cert_has_expired",
    ]
    .iter()
    .any(|k| s.contains(k))
    {
        return "tls";
    }
    if ["eai_again", "enotfound", "getaddrinfo", "dns", "name or service not known", "no such host"]
        .iter()
        .any(|k| s.contains(k))
    {
        return "dns";
    }
    if [" 404", "- 404", "404", "not found", "e404"].iter().any(|k| s.contains(k)) {
        return "404";
    }
    if ["etimedout", "timed out", "timeout", "esockettimedout", "econnreset", "econnrefused"]
        .iter()
        .any(|k| s.contains(k))
    {
        return "timeout";
    }
    "other"
}

/// 归类 → 给用户看的一句话（设置面板 / 插件安装失败提示直接用）。
pub fn reason_text(kind: &str) -> &'static str {
    match kind {
        "dns" => "域名解析失败：本机 DNS 解析不到该源地址（检查网络或代理/DNS 设置）",
        "tls" => "TLS/证书校验失败：多为系统时间、代理中间证书或企业 HTTPS 拦截",
        "404" => "源上找不到该包（404）：包名拼错，或当前 npm 镜像没有这个包",
        "timeout" => "连接超时：网络不通或需要代理（在「设置 → 网络」填代理地址）",
        _ => "联网下载失败（原因未归类，详见 detail）",
    }
}

/// stderr 截尾：绝不把几百行原始输出甩给前端。
pub fn tail_for_detail(raw: &str, max_lines: usize, max_chars: usize) -> String {
    let kept: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = kept.len().saturating_sub(max_lines);
    let joined = kept[start..].join("\n");
    joined.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_dns_sample() {
        assert_eq!(classify_error("getaddrinfo EAI_AGAIN registry.npmjs.org"), "dns");
        assert_eq!(classify_error("error: ENOTFOUND registry.npmmirror.com"), "dns");
    }

    #[test]
    fn classify_tls_sample() {
        assert_eq!(
            classify_error("unable to verify the first certificate: self-signed certificate in chain"),
            "tls"
        );
        assert_eq!(classify_error("TLS handshake failed"), "tls");
    }

    #[test]
    fn classify_404_sample() {
        // 本机实测原文（bun add）：error: GET https://registry.npmmirror.com/<pkg> - 404
        assert_eq!(
            classify_error("error: GET https://registry.npmmirror.com/rsi-probe - 404"),
            "404"
        );
        assert_eq!(classify_error("npm ERR! 404 Not Found - GET https://registry.npmjs.org/x"), "404");
    }

    #[test]
    fn classify_timeout_sample() {
        assert_eq!(classify_error("ETIMEDOUT connecting to registry.npmjs.org"), "timeout");
        assert_eq!(classify_error("... request timed out"), "timeout");
    }

    #[test]
    fn classify_other_sample() {
        assert_eq!(classify_error("spawn npm ENOENT"), "other");
        assert_eq!(classify_error(""), "other");
    }

    #[test]
    fn proxy_mode_auto_follows_env_only() {
        assert!(pick_proxy("auto", None).is_none(), "auto 且无代理 = 不下发，行为不变");
        assert_eq!(pick_proxy("auto", Some("http://127.0.0.1:7890".into())).unwrap(), "http://127.0.0.1:7890");
    }

    #[test]
    fn proxy_mode_off_is_empty() {
        assert!(proxy_env_with("off", Some("http://127.0.0.1:7890".into()), None).is_empty());
    }

    #[test]
    fn proxy_mode_manual_url() {
        let env = proxy_env_with("http://127.0.0.1:7890", None, None);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("HTTPS_PROXY").unwrap(), "http://127.0.0.1:7890");
        assert_eq!(get("HTTP_PROXY").unwrap(), "http://127.0.0.1:7890");
        assert_eq!(get("NO_PROXY").unwrap(), DEFAULT_NO_PROXY);
    }

    #[test]
    fn proxy_no_proxy_prefers_explicit() {
        let env = proxy_env_with("http://p:1", None, Some("127.0.0.1,*.corp".into()));
        assert_eq!(
            env.iter().find(|(k, _)| k == "NO_PROXY").map(|(_, v)| v.as_str()),
            Some("127.0.0.1,*.corp")
        );
    }

    #[test]
    fn defaults_shape() {
        let d = net_defaults();
        assert_eq!(d["proxy"], "auto");
        assert_eq!(d["no_proxy"], DEFAULT_NO_PROXY);
        assert_eq!(d["npm_registry"], DEFAULT_NPM_REGISTRY);
        assert_eq!(d["timeout_secs"], DEFAULT_TIMEOUT_SECS);
    }

    #[test]
    fn tail_for_detail_caps_lines() {
        let raw: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        let t = tail_for_detail(&raw, 8, 300);
        assert_eq!(t.lines().count(), 8);
        assert!(t.lines().last().unwrap().contains("line 500"));
    }
}
