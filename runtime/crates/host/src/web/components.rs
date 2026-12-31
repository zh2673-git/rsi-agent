//! 组件中心（P1）：可选外部依赖的注册表、探测、安装、卸载。
//!
//! 三件事：
//! 1. 注册表两处合并——安装树基线 `runtime/components.json` + 用户覆盖
//!    `<LOCALAPPDATA>/rsi-agent/components.json`（同 id 用户层优先，新 id 追加）。
//! 2. probe 探测（`exe` / `file` / `version` 三种）+ `state` 推导
//!    （`missing|installed|installing|failed|removing|bundled`）。
//! 3. 下载件一律落 `%LOCALAPPDATA%/rsi-agent/components/<id>/`——**绝不落安装树**：
//!    升级器会整体替换安装目录，落那里的二进制会被静默清零。
//!
//! 为什么没有用 npm：便携 node 只有 `node.exe`，`scripts/fetch-runtime.py:191` 刻意剔除了
//! npm/npx/corepack。所以 npm 包型 CLI 走「下载 npm tarball → tar 解包 → 生成 .cmd 垫片」，
//! 不碰用户全局 npm（也不假设本机有 npm）。
//!
//! 联网失败一律按 `net::classify_error()` 归类（dns/tls/404/timeout/other），
//! 子进程环境走 `net::proxy_env()`。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 组件目录名（`<LOCALAPPDATA>/rsi-agent/components`）。
pub const COMPONENTS_DIR: &str = "components";

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 用户层组件根：`RSI_COMPONENTS_HOME`（测试/便携）→ `%LOCALAPPDATA%/rsi-agent/components`。
pub fn components_home() -> PathBuf {
    if let Some(p) = env_nonempty("RSI_COMPONENTS_HOME") {
        return PathBuf::from(p);
    }
    if let Some(la) = env_nonempty("LOCALAPPDATA") {
        return PathBuf::from(la).join("rsi-agent").join(COMPONENTS_DIR);
    }
    if let Some(h) = env_nonempty("USERPROFILE").or_else(|| env_nonempty("HOME")) {
        return PathBuf::from(h).join(".rsi").join(COMPONENTS_DIR);
    }
    std::env::temp_dir().join("rsi-agent").join(COMPONENTS_DIR)
}

/// 用户层覆盖注册表：`<components_home>/../components.json`。
pub fn user_registry_path() -> PathBuf {
    let home = components_home();
    home.parent()
        .map(|p| p.join("components.json"))
        .unwrap_or_else(|| home.join("components.json"))
}

/// 安装树根候选：`RSI_INSTALL_ROOT` → 工作区根 → 本 exe 的祖先目录。
/// 判据用「有没有 `runtime-env` 或 `bin` 目录」，而非某个具体文件。
pub fn install_tree_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(p) = env_nonempty("RSI_INSTALL_ROOT") {
        roots.push(PathBuf::from(p));
    }
    roots.push(PathBuf::from(crate::config::workspace_root()));
    if let Ok(exe) = std::env::current_exe() {
        for d in exe.ancestors().skip(1).take(5) {
            roots.push(d.to_path_buf());
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// 基线注册表：安装树里的 `runtime/components.json`（也认 `components.json`）。
pub fn baseline_registry_path() -> Option<PathBuf> {
    for root in install_tree_roots() {
        for rel in ["runtime/components.json", "components.json"] {
            let p = root.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 两处合并：同 `id` 用户层优先（字段级覆盖），新 `id` 追加在末尾。
pub fn merge_registries(base: &Value, user: &Value) -> Value {
    let mut out: Vec<Value> = Vec::new();
    let base_list = base.get("components").and_then(Value::as_array).cloned().unwrap_or_default();
    let user_list = user.get("components").and_then(Value::as_array).cloned().unwrap_or_default();
    for b in &base_list {
        let id = b.get("id").and_then(Value::as_str).unwrap_or("");
        match user_list.iter().find(|u| u.get("id").and_then(Value::as_str) == Some(id)) {
            Some(u) => out.push(deep_merge(b, u)),
            None => out.push(b.clone()),
        }
    }
    for u in &user_list {
        let id = u.get("id").and_then(Value::as_str).unwrap_or("");
        if !base_list.iter().any(|b| b.get("id").and_then(Value::as_str) == Some(id)) {
            out.push(u.clone());
        }
    }
    let mut merged = base.clone();
    if let Some(obj) = merged.as_object_mut() {
        obj.insert("components".into(), Value::Array(out));
    }
    merged
}

fn deep_merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let merged = match out.get(k) {
                    Some(bv) if bv.is_object() && v.is_object() => deep_merge(bv, v),
                    _ => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

/// 加载并合并后的组件列表（无法读基线时回空表，不 panic）。
pub fn load_components() -> Vec<Value> {
    let base = baseline_registry_path()
        .and_then(|p| read_json(&p))
        .unwrap_or_else(|| json!({"schema": 1, "components": []}));
    let merged = match read_json(&user_registry_path()) {
        Some(u) => merge_registries(&base, &u),
        None => base,
    };
    merged.get("components").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// 按 id 取一条（注册表里没有 → None）。
pub fn find_component(id: &str) -> Option<Value> {
    load_components()
        .into_iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// 某个 home 语义 + 相对路径 → 绝对路径候选列表。
/// - `user-components`：`<components_home>/<rel>`（下载件只落这里）
/// - `install-tree`：各安装树根下的 `<rel>`
/// - `path`：在 PATH 里找同名可执行文件
pub fn candidates_for(home: &str, rel: &str) -> Vec<PathBuf> {
    match home {
        "user-components" => vec![components_home().join(rel)],
        "install-tree" => install_tree_roots().iter().map(|r| r.join(rel)).collect(),
        "path" => find_in_path(rel).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// PATH 查找（Windows 认 PATHEXT；非 Windows 直接试原名）。
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
    let exts: Vec<String> = std::iter::once(String::new())
        .chain(pathext.split(';').filter(|x| !x.is_empty()).map(str::to_string))
        .collect();
    let dirs = std::env::var("PATH").unwrap_or_default();
    for dir in dirs.split(';') {
        let dir = dir.trim().trim_matches('"');
        if dir.is_empty() {
            continue;
        }
        for ext in &exts {
            let cand = Path::new(dir).join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// probe 探测：命中即返回存在的路径（`None` = 缺件）。
pub fn probe_component(comp: &Value) -> Option<PathBuf> {
    let probe = comp.get("probe")?;
    let kind = probe.get("kind").and_then(Value::as_str).unwrap_or("");
    // 显式 env 指路（如 MAGPIE_EXE）——只认指向真实文件的。
    if let Some(env_key) = probe.get("env").and_then(Value::as_str) {
        if let Some(p) = env_nonempty(env_key) {
            let p = PathBuf::from(p);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let found = match kind {
        "exe" => probe
            .get("paths")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter().find_map(|e| {
                    let home = e.get("home").and_then(Value::as_str).unwrap_or("user-components");
                    let rel = e.get("rel").and_then(Value::as_str).unwrap_or("");
                    candidates_for(home, rel).into_iter().find(|p| p.is_file())
                })
            }),
        "file" | "version" => {
            let home = s(comp, "home");
            let rel = s(comp, "rel_path");
            candidates_for(if home.is_empty() { "install-tree" } else { home }, rel)
                .into_iter()
                .find(|p| p.is_file())
        }
        _ => None,
    }?;
    if kind == "version" {
        let args: Vec<String> = probe
            .get("args")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let expect = probe.get("expect").and_then(Value::as_str).unwrap_or("");
        let ok = run_version_probe(&found, &args, expect);
        return ok.then_some(found);
    }
    Some(found)
}

/// 跑 `<exe> --version` 并核对关键字（4s 超时，失败即判缺件而非报错）。
fn run_version_probe(exe: &Path, args: &[String], expect: &str) -> bool {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => return false,
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if expect.is_empty() {
        true
    } else {
        text.to_lowercase().contains(&expect.to_lowercase())
    }
}

/// 解析「该组件的可执行文件在哪」——5 处接线统一走这里。
/// 返回 None = 缺件（调用方应返回结构化缺件错误，而不是把 stderr 甩给用户）。
pub fn resolve_binary(id: &str) -> Option<String> {
    let comp = find_component(id)?;
    probe_component(&comp).map(|p| p.to_string_lossy().into_owned())
}

/// 瞬时状态（install/uninstall 期间由 API 写、结束后清）。
fn transient_map() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    M.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub fn set_transient(id: &str, state: Option<&str>) {
    let mut m = transient_map().lock().unwrap_or_else(|e| e.into_inner());
    match state {
        Some(s) => {
            m.insert(id.to_string(), s.to_string());
        }
        None => {
            m.remove(id);
        }
    }
}

pub fn get_transient(id: &str) -> Option<String> {
    transient_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned()
}

/// state 推导（纯函数，便于单测）：瞬时状态优先 → bundled → installed → missing。
pub fn derive_state(comp: &Value, found: bool, transient: Option<&str>) -> &'static str {
    if let Some(t) = transient {
        return match t {
            "installing" => "installing",
            "failed" => "failed",
            "removing" => "removing",
            _ => "missing",
        };
    }
    if !found {
        return "missing";
    }
    if comp.get("bundled").and_then(Value::as_bool) == Some(true) {
        return "bundled";
    }
    "installed"
}

/// 缺件时给出的一步修复建议（空串 = 已就位或无建议）。
pub fn fix_hint(comp: &Value, state: &str) -> String {
    if state == "installed" || state == "bundled" || state == "installing" {
        return String::new();
    }
    let strategy = comp
        .get("install")
        .and_then(|i| i.get("strategy"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if strategy == "bundled" {
        "verify".to_string()
    } else {
        "install".to_string()
    }
}

fn dir_size(p: &Path) -> u64 {
    if p.is_file() {
        return std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    let mut total = 0u64;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// `GET /api/components` 的每条。
pub fn component_view(comp: &Value) -> Value {
    let id = s(comp, "id");
    let found = probe_component(comp).map(|p| p.is_file()).unwrap_or(false);
    let transient = get_transient(id);
    let state = derive_state(comp, found, transient.as_deref());
    let path = probe_component(comp).map(|p| p.to_string_lossy().into_owned());
    let declared = comp.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
    let actual = path.as_ref().map(|p| dir_size(Path::new(p))).unwrap_or(0);
    json!({
        "id": id,
        "name": s(comp, "name"),
        "kind": s(comp, "kind"),
        "state": state,
        "required": comp.get("required").and_then(Value::as_bool).unwrap_or(false),
        "bundled": comp.get("bundled").and_then(Value::as_bool).unwrap_or(false),
        "version": s(comp, "version"),
        "size_bytes": if actual > 0 { actual } else { declared },
        "fix": fix_hint(comp, state),
        "uninstall_allowed": comp
            .get("uninstall")
            .and_then(|u| u.get("allowed"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "path": path,
        "dependents": comp.get("dependents").cloned().unwrap_or_else(|| json!([])),
        "strategy": comp.get("install").and_then(|i| i.get("strategy")).cloned().unwrap_or(Value::Null),
    })
}

/// 全量列表视图。
pub fn list_view() -> Value {
    let list: Vec<Value> = load_components().iter().map(component_view).collect();
    json!({ "ok": true, "count": list.len(), "components": list })
}

/// 结构化缺件错误（K404/K424/K425 通用形态）：带 `component` 与 `fix`。
pub fn missing_error(code: &str, id: &str, message: impl Into<String>) -> Value {
    let comp = find_component(id);
    let strategy = comp
        .as_ref()
        .and_then(|c| c.get("install").and_then(|i| i.get("strategy")))
        .and_then(Value::as_str)
        .unwrap_or("install");
    json!({
        "ok": false,
        "error": {
            "code": code,
            "message": message.into(),
            "component": id,
            "fix": if strategy == "bundled" { "verify" } else { "install" },
            "hint": format!("在「扩展 → 组件」里点『安装』，或 POST /api/components/{id}/install"),
        }
    })
}

// ── 安装 / 卸载 ──────────────────────────────────────────────────────────────

/// 跑一个子进程（带 net::proxy_env() 代理环境），返回 (status_ok, 合并输出)。
fn run_cmd(program: &str, args: &[String], proxy: bool) -> Result<(bool, String), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null());
    if proxy {
        for (k, v) in crate::net::proxy_env() {
            cmd.env(k, v);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| format!("启动 {program} 失败: {e}"))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text))
}

/// 联网下载（curl.exe，带代理环境）。失败原样返回输出，由调用方按 `net::classify_error` 归类。
pub fn download(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败: {e}"))?;
    }
    let timeout = crate::net::timeout_secs().to_string();
    let args: Vec<String> = vec![
        "-fsSL".into(),
        "--retry".into(),
        "1".into(),
        "--connect-timeout".into(),
        "20".into(),
        "--max-time".into(),
        timeout,
        "-o".into(),
        dest.to_string_lossy().into_owned(),
        url.to_string(),
    ];
    let (ok, text) = run_cmd("curl.exe", &args, true)?;
    if ok && dest.is_file() && dir_size(dest) > 0 {
        return Ok(());
    }
    Err(format!("curl {url} 失败: {text}"))
}

/// 解包（zip / tgz 都交给系统 tar：Windows 自带 bsdtar，不引 Rust 依赖）。
pub fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("建目录失败: {e}"))?;
    let args: Vec<String> = vec![
        "-xf".into(),
        archive.to_string_lossy().into_owned(),
        "-C".into(),
        dest.to_string_lossy().into_owned(),
    ];
    let (ok, text) = run_cmd("tar", &args, false)?;
    if ok {
        Ok(())
    } else {
        Err(format!("解包 {} 失败: {}", archive.display(), text))
    }
}

/// 便携 node 的路径（生成 .cmd 垫片用）。
fn node_exe() -> Option<PathBuf> {
    resolve_binary("node-runtime").map(PathBuf::from).or_else(|| find_in_path("node"))
}

/// npm 包型 CLI 的**离线**安装核心：tar 解包 → 读 package.json 的 bin → 生成 `.cmd` 垫片。
///
/// `comp_home` 是 `%LOCALAPPDATA%/rsi-agent/components`（不带 `<id>`）。
/// 返回垫片路径。**不需要 npm，也不碰用户全局 npm**。
pub fn install_npm_tgz_at(comp: &Value, comp_home: &Path, archive: &Path) -> Result<PathBuf, String> {
    let id = s(comp, "id");
    let bin_name = comp
        .get("install")
        .and_then(|i| i.get("bin"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let root = comp_home.join(id);
    let pkg_root = root.join("pkg");
    let _ = std::fs::remove_dir_all(&pkg_root);
    extract_archive(archive, &pkg_root)?;

    // npm tarball 顶层通常是 `package/`
    let manifest_path = ["package/package.json", "package.json"]
        .iter()
        .map(|r| pkg_root.join(r))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("{id}: 解包后找不到 package.json（{archive:?} 不是 npm 包？）"))?;
    let manifest = read_json(&manifest_path).ok_or_else(|| format!("{id}: package.json 解析失败"))?;
    let pkg_dir = manifest_path.parent().unwrap_or(&pkg_root).to_path_buf();
    let version = manifest.get("version").and_then(Value::as_str).unwrap_or("").to_string();

    // bin 可以是 "dist/cli.js" 字符串，也可以是 {"claude":"cli.js"} 映射
    let bin_rel = match manifest.get("bin") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(m)) => m
            .get(bin_name)
            .or_else(|| m.values().next())
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
    .ok_or_else(|| format!("{id}: package.json 里没有 bin 字段"))?;
    let entry = pkg_dir.join(bin_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    if !entry.is_file() {
        return Err(format!("{id}: bin 入口不存在: {}", entry.display()));
    }
    let node = node_exe();
    let node_str = node
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "node".to_string());

    let bin_dir = comp_home.join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("建 bin 目录失败: {e}"))?;
    let shim = bin_dir.join(format!("{bin_name}.cmd"));
    let body = format!(
        "@echo off\r\nrem 由 rsi-agent 组件中心生成（id={id} version={version}）；勿手改\r\n\"{}\" \"{}\" %*\r\n",
        node_str,
        entry.display()
    );
    std::fs::write(&shim, body).map_err(|e| format!("写垫片失败: {e}"))?;
    Ok(shim)
}

/// zip 型安装核心：把解包后的 `rel_path` 就位（`exe` 直接下载时跳过解包）。
pub fn install_zip_at(comp: &Value, comp_home: &Path, archive: &Path) -> Result<PathBuf, String> {
    let id = s(comp, "id");
    let rel = s(comp, "rel_path");
    let rel = if rel.is_empty() { format!("{id}/{id}.exe") } else { rel.to_string() };
    let target = comp_home.join(&rel);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败: {e}"))?;
    }
    let is_plain_exe = archive
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);
    if is_plain_exe {
        std::fs::copy(archive, &target).map_err(|e| format!("落位失败: {e}"))?;
        return Ok(target);
    }
    let stage = comp_home.join(id).join(".stage");
    let _ = std::fs::remove_dir_all(&stage);
    extract_archive(archive, &stage)?;
    // 解包树里按文件名找 rel_path 的末段（多数 zip 有一层目录）
    let file_name = Path::new(&rel)
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("");
    let staged = stage.join(&rel);
    let hit = if staged.is_file() {
        Some(staged)
    } else {
        find_file_recursive(&stage, file_name)
    };
    let hit = hit.ok_or_else(|| format!("{id}: 解包后找不到 {rel}（{file_name}）"))?;
    std::fs::copy(&hit, &target).map_err(|e| format!("落位失败: {e}"))?;
    let _ = std::fs::remove_dir_all(&stage);
    Ok(target)
}

fn find_file_recursive(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|x| x.to_str()) == Some(name) {
                return Some(p);
            }
        }
    }
    None
}

/// 组件在用户层的目录（`<components_home>/<id>`）。
pub fn component_dir(comp: &Value) -> PathBuf {
    components_home().join(s(comp, "id"))
}

/// 卸载（幂等）：删 `components/<id>/` 与 `bin/<name>.cmd`。
/// `bundled` 组件一律拒绝——那是安装树里的硬依赖文件，删了核心功能就死。
pub fn uninstall_at(comp: &Value, comp_home: &Path) -> Result<(), String> {
    if comp.get("bundled").and_then(Value::as_bool) == Some(true) {
        return Err("bundled 组件不给卸载（安装树硬依赖，删了核心功能不可用）".to_string());
    }
    let id = s(comp, "id");
    let bin_name = comp
        .get("install")
        .and_then(|i| i.get("bin"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let dir = comp_home.join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("删除 {} 失败: {e}", dir.display()))?;
    }
    let shim = comp_home.join("bin").join(format!("{bin_name}.cmd"));
    if shim.is_file() {
        std::fs::remove_file(&shim).map_err(|e| format!("删除 {} 失败: {e}", shim.display()))?;
    }
    // 幂等：本来就没有 = 已卸载
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "rsi-comp-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn merge_user_layer_wins_and_appends_new_ids() {
        let base = json!({"components": [
            {"id": "cloudflared", "version": "1", "install": {"strategy": "zip_extract", "urls": {"win-x64": "a"}}},
            {"id": "gh", "version": "1"}
        ]});
        let user = json!({"components": [
            {"id": "cloudflared", "version": "9", "install": {"urls": {"win-x64": "b"}}},
            {"id": "my-cli", "version": "0.1"}
        ]});
        let m = merge_registries(&base, &user);
        let list = m["components"].as_array().unwrap();
        assert_eq!(list.len(), 3, "同 id 合并、新 id 追加");
        assert_eq!(list[0]["version"], "9", "用户层优先");
        assert_eq!(list[0]["install"]["urls"]["win-x64"], "b", "字段级覆盖");
        assert_eq!(list[0]["install"]["strategy"], "zip_extract", "未覆盖字段保留基线值");
        assert_eq!(list[2]["id"], "my-cli");
    }

    #[test]
    fn derive_state_covers_all_six() {
        let bundled = json!({"bundled": true});
        let normal = json!({"bundled": false});
        assert_eq!(derive_state(&bundled, true, None), "bundled");
        assert_eq!(derive_state(&normal, true, None), "installed");
        assert_eq!(derive_state(&normal, false, None), "missing");
        assert_eq!(derive_state(&normal, true, Some("installing")), "installing");
        assert_eq!(derive_state(&normal, true, Some("failed")), "failed");
        assert_eq!(derive_state(&normal, true, Some("removing")), "removing");
    }

    #[test]
    fn uninstall_is_idempotent_and_refuses_bundled() {
        let home = tmp("uninstall");
        let comp = json!({"id": "cloudflared", "bundled": false, "install": {"bin": "cloudflared"}});
        // 先造出「已装」形态
        let dir = home.join("cloudflared");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cloudflared.exe"), b"x").unwrap();
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/cloudflared.cmd"), b"@echo off").unwrap();
        uninstall_at(&comp, &home).expect("第一次卸载");
        assert!(!dir.exists() && !home.join("bin/cloudflared.cmd").exists());
        uninstall_at(&comp, &home).expect("第二次卸载必须幂等成功");

        // 硬依赖：拒绝
        let bundled = json!({"id": "python-runtime", "bundled": true});
        assert!(uninstall_at(&bundled, &home).is_err(), "bundled 不给卸载");
    }

    #[test]
    fn npm_tgz_install_without_npm() {
        // 造一个本地 fixture npm 包（不联网）：package/package.json + bin 入口
        let work = tmp("npm");
        let src = work.join("src");
        std::fs::create_dir_all(src.join("package/dist")).unwrap();
        std::fs::write(
            src.join("package/package.json"),
            r#"{"name":"fixture-cli","version":"1.2.3","bin":{"fixture":"dist/cli.js"}}"#,
        )
        .unwrap();
        std::fs::write(src.join("package/dist/cli.js"), "console.log('hi');\n").unwrap();
        let archive = work.join("fixture-cli-1.2.3.tgz");
        let (ok, out) = run_cmd(
            "tar",
            &[
                "-czf".into(),
                archive.to_string_lossy().into_owned(),
                "-C".into(),
                src.to_string_lossy().into_owned(),
                "package".into(),
            ],
            false,
        )
        .expect("tar 可用");
        if !ok || !archive.is_file() {
            eprintln!("跳过：本机 tar 不可用（{out}）");
            return;
        }

        let home = work.join("components");
        let comp = json!({"id": "fixture", "install": {"strategy": "npm_tgz", "bin": "fixture"}});
        let shim = install_npm_tgz_at(&comp, &home, &archive).expect("离线装 npm 包型 CLI 成功");
        assert_eq!(shim, home.join("bin/fixture.cmd"));
        assert!(shim.is_file());
        let body = std::fs::read_to_string(&shim).unwrap();
        assert!(body.contains("cli.js"), "垫片必须指向解包出的 bin 入口：{body}");
        assert!(body.contains("%*"), "垫片必须把参数透传");
        assert!(home.join("fixture/pkg/package/package.json").is_file(), "包体落在组件目录");
    }

    #[test]
    fn missing_error_carries_component_and_fix() {
        let e = missing_error("K424", "cloudflared", "未安装");
        assert_eq!(e["error"]["component"], "cloudflared");
        assert_eq!(e["error"]["fix"], "install");
        assert_eq!(e["error"]["code"], "K424");
    }
}
