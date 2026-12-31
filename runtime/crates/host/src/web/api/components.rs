//! 组件中心 API（P1）：`/api/components` 一读三写。
//!
//! - `GET  /api/components`               → 注册表合并 + 探测结果 + state
//! - `POST /api/components/<id>/install`  → 按 `install.strategy` 落地
//! - `POST /api/components/<id>/uninstall`→ 幂等删除（bundled 拒绝）
//! - `POST /api/components/<id>/verify`   → 只重探一次，不改盘
//!
//! 错误一律结构化（K400 入参 / K404 组件不存在 / K425 安装失败），
//! 联网类失败带 `net::classify_error()` 的四类 reason 与截尾 detail。
use super::super::{bad_request, json_resp};
use super::super::components as comp_reg;
use crate::net;
use serde_json::{json, Value};
use tokio::net::TcpStream;

/// 详情/错误里 detail 的截尾长度：整段 stderr 没人看，也塞进不了 UI 卡片。
const DETAIL_MAX: usize = 400;

fn trim_detail(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= DETAIL_MAX {
        return t.to_string();
    }
    let cut: String = t.chars().take(DETAIL_MAX).collect();
    format!("{cut}…（已截尾）")
}

/// 平台键（`win-x64` / `linux-x64` / …），注册表的 urls/sha256 按它取。
pub fn platform_key() -> String {
    let os = if cfg!(target_os = "windows") {
        "win"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    format!("{os}-{arch}")
}

/// K425 安装失败的统一形状（K425 = 动作失败，K400/404/409 都不合适）。
/// `kind` 用来区分「没网 / 包坏了 / 环境缺」三类，前端按它给下一步。
fn err_k425(id: &str, kind: &str, message: impl Into<String>, detail: &str) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": "K425",
            "message": message.into(),
            "component": id,
            "kind": kind,
            "detail": trim_detail(detail),
            "fix": "install",
        }
    })
}

/// 联网失败的分类：复用 `net::classify_error()`，落到 4 类 reason。
fn net_reason(raw: &str) -> &'static str {
    let c = net::classify_error(raw);
    // classify_error 给的是 dns / tls / http404 / timeout / other 之类；
    // 对用户只保留四类：网络不通 / 证书 / 超时 / 远端拒绝。
    if c.contains("dns") || c.contains("resolve") {
        "dns"
    } else if c.contains("tls") || c.contains("cert") || c.contains("ssl") {
        "tls"
    } else if c.contains("timeout") {
        "timeout"
    } else {
        "other"
    }
}

fn url_for(comp: &Value) -> Option<String> {
    let plat = platform_key();
    comp.get("install")
        .and_then(|i| i.get("urls"))
        .and_then(|u| u.get(&plat))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

fn sha_for(comp: &Value) -> Option<String> {
    let plat = platform_key();
    comp.get("install")
        .and_then(|i| i.get("sha256"))
        .and_then(|u| u.get(&plat))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 注册表里找不到 → K404。
fn not_found(id: &str) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": "K404",
            "message": format!("组件不存在: {id}"),
            "component": id,
        }
    })
}

/// GET /api/components：一次返回全表（合并后的注册表 + 实时探测）。
pub(crate) async fn get_components(stream: &mut TcpStream) -> anyhow::Result<()> {
    let mut view = comp_reg::list_view();
    view["platform"] = json!(platform_key());
    view["components_dir"] = json!(comp_reg::components_home().to_string_lossy());
    json_resp(stream, 200, view).await
}

/// POST /api/components/<id>/verify：只重探，不碰盘。
pub(crate) async fn post_component_verify(stream: &mut TcpStream, id: &str) -> anyhow::Result<()> {
    let Some(comp) = comp_reg::find_component(id) else {
        return json_resp(stream, 404, not_found(id)).await;
    };
    let view = comp_reg::component_view(&comp);
    json_resp(
        stream,
        200,
        json!({ "ok": true, "component": view, "platform": platform_key() }),
    )
    .await
}

/// POST /api/components/<id>/uninstall：幂等；bundled 拒绝（K409）。
pub(crate) async fn post_component_uninstall(
    stream: &mut TcpStream,
    id: &str,
) -> anyhow::Result<()> {
    let Some(comp) = comp_reg::find_component(id) else {
        return json_resp(stream, 404, not_found(id)).await;
    };
    if comp.get("bundled").and_then(Value::as_bool) == Some(true) {
        return json_resp(
            stream,
            409,
            json!({
                "ok": false,
                "error": {
                    "code": "K409",
                    "message": "这是安装树自带的硬依赖，卸载后核心功能不可用",
                    "component": id,
                }
            }),
        )
        .await;
    }
    comp_reg::set_transient(id, Some("removing"));
    let home = comp_reg::components_home();
    let res = tokio::task::spawn_blocking(move || comp_reg::uninstall_at(&comp, &home)).await;
    comp_reg::set_transient(id, None);
    match res {
        Ok(Ok(())) => {
            let view = comp_reg::find_component(id).map(|c| comp_reg::component_view(&c));
            json_resp(stream, 200, json!({ "ok": true, "component": view })).await
        }
        Ok(Err(e)) => {
            // 卸载失败 = 文件被占用（进程还在跑）；不改 state，让用户先关进程。
            json_resp(
                stream,
                400,
                json!({
                    "ok": false,
                    "error": {
                        "code": "K425",
                        "message": "卸载失败（多半是该组件的进程还在运行）",
                        "component": id,
                        "kind": "locked",
                        "detail": trim_detail(&e),
                    }
                }),
            )
            .await
        }
        Err(e) => {
            json_resp(
                stream,
                500,
                json!({"ok": false, "error": {"code": "K500", "message": e.to_string()}}),
            )
            .await
        }
    }
}

/// POST /api/components/<id>/install：按 strategy 落地。耗时（下载+解包），
/// 走 spawn_blocking 避免堵住 tokio worker。
pub(crate) async fn post_component_install(
    stream: &mut TcpStream,
    id: &str,
) -> anyhow::Result<()> {
    let Some(comp) = comp_reg::find_component(id) else {
        return json_resp(stream, 404, not_found(id)).await;
    };
    let strategy = comp
        .get("install")
        .and_then(|i| i.get("strategy"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // bundled：安装树自带，装不了也卸不了——只做 verify（K409 比 K400 更准确：
    // 「状态冲突」而不是「参数错」）。
    if strategy == "bundled" || comp.get("bundled").and_then(Value::as_bool) == Some(true) {
        let view = comp_reg::component_view(&comp);
        if view["state"] == "bundled" {
            return json_resp(
                stream,
                200,
                json!({ "ok": true, "already": true, "component": view }),
            )
            .await;
        }
        return json_resp(
            stream,
            409,
            json!({
                "ok": false,
                "error": {
                    "code": "K409",
                    "message": "这是安装树硬依赖，不通过组件中心安装；请重新运行安装器",
                    "component": id,
                    "fix": "verify",
                }
            }),
        )
        .await;
    }

    // 已在位：幂等返回，不重复下载 67MB。
    if comp_reg::probe_component(&comp).map(|p| p.is_file()).unwrap_or(false) {
        let view = comp_reg::component_view(&comp);
        return json_resp(
            stream,
            200,
            json!({ "ok": true, "already": true, "component": view }),
        )
        .await;
    }

    let Some(url) = url_for(&comp) else {
        return json_resp(
            stream,
            400,
            json!({
                "ok": false,
                "error": {
                    "code": "K400",
                    "message": format!("组件 {id} 缺 {} 的下载地址（注册表 install.urls）", platform_key()),
                    "component": id,
                    "field": "install.urls",
                }
            }),
        )
        .await;
    };
    // 下载地址指向「外部站点」时要提醒：不要把任意 URL 当真（供应链面）。
    if !url.starts_with("https://") {
        return json_resp(
            stream,
            400,
            bad_request(format!("组件 {id} 的下载地址必须是 https: {url}"), Some("install.urls")),
        )
        .await;
    }
    if strategy != "zip_extract" && strategy != "npm_tgz" {
        return json_resp(
            stream,
            400,
            bad_request(
                format!("组件 {id} 的安装策略不支持: {strategy}（只认 zip_extract / npm_tgz）"),
                Some("install.strategy"),
            ),
        )
        .await;
    }

    comp_reg::set_transient(id, Some("installing"));
    let comp_mv = comp.clone();
    let id_owned = id.to_string();
    let url_mv = url.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<std::path::PathBuf, (String, String)> {
        let home = comp_reg::components_home();
        std::fs::create_dir_all(&home).map_err(|e| ("env".to_string(), format!("建目录失败: {e}")))?;
        // 下载件一律落 %LOCALAPPDATA%/rsi-agent/components/<id>/——绝不进安装树。
        let work = home.join(&id_owned);
        std::fs::create_dir_all(&work).map_err(|e| ("env".to_string(), format!("建目录失败: {e}")))?;
        let archive = work.join(format!(
            "{}.{}",
            if strategy == "npm_tgz" { "package" } else { "download" },
            if strategy == "npm_tgz" { "tgz" } else { "bin" }
        ));
        comp_reg::download(&url_mv, &archive).map_err(|e| ("net".to_string(), e))?;
        // sha256 声明了就核；没声明（多为 release 后补填）只提示不拦。
        if let Some(want) = sha_for(&comp_mv) {
            let got = sha256_file(&archive).unwrap_or_default();
            if !got.eq_ignore_ascii_case(&want) {
                let _ = std::fs::remove_file(&archive);
                return Err((
                    "checksum".to_string(),
                    format!("sha256 不符：期望 {want}，实得 {got}"),
                ));
            }
        }
        let landed = if strategy == "npm_tgz" {
            comp_reg::install_npm_tgz_at(&comp_mv, &home, &archive)
        } else {
            comp_reg::install_zip_at(&comp_mv, &home, &archive)
        }
        .map_err(|e| ("extract".to_string(), e))?;
        let _ = std::fs::remove_file(&archive);
        Ok(landed)
    })
    .await;

    match res {
        Ok(Ok(landed)) => {
            comp_reg::set_transient(id, None);
            let view = comp_reg::find_component(id).map(|c| comp_reg::component_view(&c));
            json_resp(
                stream,
                200,
                json!({ "ok": true, "component": view, "landed": landed.to_string_lossy() }),
            )
            .await
        }
        Ok(Err((kind, detail))) => {
            comp_reg::set_transient(id, Some("failed"));
            let err = match kind.as_str() {
                "net" => err_k425(
                    id,
                    net_reason(&detail),
                    format!("下载失败（{}）：{url}", net_reason(&detail)),
                    &detail,
                ),
                "checksum" => err_k425(id, "checksum", "下载到的文件校验不符，可能是镜像改包", &detail),
                "env" => err_k425(id, "env", "本地目录不可写", &detail),
                _ => err_k425(id, "extract", "解包/落位失败", &detail),
            };
            json_resp(stream, 400, err).await
        }
        Err(e) => {
            comp_reg::set_transient(id, Some("failed"));
            json_resp(
                stream,
                500,
                json!({"ok": false, "error": {"code": "K500", "message": e.to_string()}}),
            )
            .await
        }
    }
}

/// 文件 sha256（小写 hex）。
///
/// 刻意不引 `sha2` crate：宿主依赖表里没有它，为一个校验把整棵依赖树加进来不划算。
/// 用 Windows 自带的 `certutil -hashfile … SHA256`（非 Windows 试 `sha256sum`）。
fn sha256_file(p: &std::path::Path) -> Option<String> {
    let candidates: [(&str, Vec<String>); 2] = [
        (
            "certutil",
            vec!["-hashfile".into(), p.to_string_lossy().into_owned(), "SHA256".into()],
        ),
        ("sha256sum", vec![p.to_string_lossy().into_owned()]),
    ];
    for (prog, args) in candidates {
        let Ok(out) = std::process::Command::new(prog).args(&args).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        // certutil 输出中间那行是 64 位 hex（带空格分组）；sha256sum 行首即 hash。
        for line in text.lines() {
            let hex: String = line.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            if hex.len() == 64 {
                return Some(hex);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_key_has_os_and_arch() {
        let k = platform_key();
        assert!(k.starts_with("win-") || k.starts_with("linux-") || k.starts_with("osx-"));
        assert!(k.ends_with("-x64") || k.ends_with("-arm64"));
    }

    #[test]
    fn net_reason_maps_to_four_buckets() {
        for r in ["dns", "tls", "timeout", "other"] {
            assert!(matches!(net_reason(r), "dns" | "tls" | "timeout" | "other"));
        }
    }

    #[test]
    fn detail_is_trimmed_but_whole_short_text_kept() {
        assert_eq!(trim_detail("  abc  "), "abc");
        let long = "x".repeat(DETAIL_MAX + 50);
        let t = trim_detail(&long);
        assert!(t.ends_with("（已截尾）"));
        assert!(t.chars().count() < long.chars().count());
    }

    #[test]
    fn k425_shape_carries_component_and_reason() {
        let e = err_k425("cloudflared", "tls", "下载失败（tls）", "certificate verify failed");
        assert_eq!(e["error"]["code"], "K425");
        assert_eq!(e["error"]["component"], "cloudflared");
        assert_eq!(e["error"]["kind"], "tls");
        assert!(e["error"]["detail"].as_str().unwrap().contains("certificate"));
    }
}
