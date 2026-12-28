//! Git worktree 全生命周期管理（/api/worktrees*）。
//! 仅使用已有依赖：tokio / serde_json / agent_kernel_kernel；git 一律 argv 直调不经 shell。

use agent_kernel_kernel::Kernel;
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use super::ext_util;

const DIFF_MAX_BYTES: usize = 200 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawWorktree {
    path: String,
    head: String,
    branch_ref: Option<String>,
    detached: bool,
    bare: bool,
    is_main: bool,
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

async fn git(repo: &Path, args: &[String], timeout: u64) -> ext_util::ProcOut {
    ext_util::run_proc("git", args, Some(repo), &[], timeout).await
}

fn clean_canon(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        let s = c.to_string_lossy();
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        return PathBuf::from(s);
    }
    p.to_path_buf()
}

/// 路径归一比较键（Windows 大小写不敏感，统一 `/` 分隔与正斜杠形式）。
fn path_key(p: &str) -> String {
    let s = p.trim().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let s = s.trim_end_matches('/');
    #[cfg(windows)]
    {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.to_string()
    }
}

fn same_path(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && path_key(a) == path_key(b)
}

fn unquote_git_value(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        t.to_string()
    }
}

fn parse_porcelain(text: &str) -> Vec<RawWorktree> {
    let mut out: Vec<RawWorktree> = Vec::new();
    let mut cur: Option<RawWorktree> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            let is_main = out.is_empty();
            cur = Some(RawWorktree {
                path: unquote_git_value(rest),
                head: String::new(),
                branch_ref: None,
                detached: false,
                bare: false,
                is_main,
            });
        } else if let Some(w) = cur.as_mut() {
            if let Some(h) = line.strip_prefix("HEAD ") {
                w.head = h.trim().to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                let r = b.trim();
                w.branch_ref = Some(r.to_string());
            } else if line == "detached" {
                w.detached = true;
            } else if line == "bare" {
                w.bare = true;
            }
        }
    }
    if let Some(w) = cur.take() {
        out.push(w);
    }
    for (i, w) in out.iter_mut().enumerate() {
        w.is_main = i == 0;
    }
    out
}

fn short_branch(w: &RawWorktree) -> String {
    if let Some(r) = &w.branch_ref {
        return r.strip_prefix("refs/heads/").unwrap_or(r).to_string();
    }
    if w.bare {
        return "(bare)".into();
    }
    "(detached)".into()
}

/// Git 分支名安全校验（防选项注入与非法 ref 名）。
fn valid_branch(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("分支名不能为空".into());
    }
    if name.len() > 200 {
        return Err("分支名过长（最多 200 字节）".into());
    }
    if name.starts_with('-') {
        return Err("分支名不得以 - 开头（防 git 选项注入）".into());
    }
    if name.starts_with('/') || name.ends_with('/') || name.ends_with('.') || name.starts_with('.') {
        return Err("分支名不得以 / 或 . 开头，也不得以 / 或 . 结尾".into());
    }
    if name.contains("..") || name.contains("//") || name.contains("@{") || name.contains(".lock") {
        return Err("分支名包含非法序列（..、//、@{ 或 .lock）".into());
    }
    for c in name.chars() {
        if c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\') {
            return Err(format!("分支名包含非法字符 {c:?}"));
        }
    }
    Ok(())
}

fn valid_refish(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn slugify_branch(branch: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in branch.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out = "wt".into();
    }
    out.chars().take(60).collect::<String>().trim_matches('-').to_string()
}

fn default_instance_name(branch: &str) -> String {
    let slug = slugify_branch(branch);
    let base: String = format!("wt-{slug}").chars().take(32).collect();
    let trimmed = base.trim_end_matches(['-', '.']);
    if trimmed.len() >= 4 {
        trimmed.to_string()
    } else {
        format!("wt-{}", ext_util::rand_hex(4))
    }
}

fn default_worktree_path(repo: &Path, branch: &str) -> PathBuf {
    let repo_abs = clean_canon(repo);
    let repo_name = repo_abs
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "repo".into());
    let slug = slugify_branch(branch);
    match repo_abs.parent() {
        Some(parent) => parent.join(format!("{repo_name}-worktrees")).join(slug),
        None => repo_abs
            .parent()
            .unwrap_or(&repo_abs)
            .join(format!("{repo_name}-worktrees-{slug}")),
    }
}

fn strip_quotes_trim(s: &str) -> String {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 2 && ((b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'')) {
        return t[1..t.len() - 1].trim().to_string();
    }
    t.to_string()
}

/// 解析 .worktreeinclude 单行：返回仓库内安全相对路径，非法/注释/空行/逃逸项返回 None。
fn sanitize_include_rel(raw: &str) -> Option<PathBuf> {
    let s = strip_quotes_trim(raw);
    if s.is_empty() || s.starts_with('#') {
        return None;
    }
    if s.chars().any(|c| c.is_control() || c == '\0') {
        return None;
    }
    let norm = s.replace('\\', "/");
    if norm.starts_with('/') || norm.starts_with('~') {
        return None;
    }
    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        if seg.eq_ignore_ascii_case(".git") {
            return None;
        }
        if seg.contains(':') || seg.contains('*') || seg.contains('?') {
            return None;
        }
        out.push(seg);
    }
    if out.components().all(|c| matches!(c, Component::Normal(_))) && !out.as_os_str().is_empty() {
        Some(out)
    } else {
        None
    }
}

fn copy_entry_recursive(src: &Path, dst: &Path, depth: usize) -> Result<u64, String> {
    if depth > 48 {
        return Err(format!("目录层级过深，停止复制: {}", src.display()));
    }
    let meta = std::fs::symlink_metadata(src).map_err(|e| format!("读取 {} 失败: {e}", src.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(0); // 跳过软链接，防指向仓库外或循环
    }
    if meta.is_dir() {
        if src.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case(".git")).unwrap_or(false) {
            return Ok(0);
        }
        ext_util::ensure_dir(dst)?;
        let mut count = 0u64;
        let rd = std::fs::read_dir(src).map_err(|e| format!("遍历 {} 失败: {e}", src.display()))?;
        for entry in rd.flatten() {
            if entry.file_name().to_string_lossy().eq_ignore_ascii_case(".git") {
                continue;
            }
            count += copy_entry_recursive(&entry.path(), &dst.join(entry.file_name()), depth + 1)?;
        }
        Ok(count)
    } else if meta.is_file() {
        if let Some(p) = dst.parent() {
            ext_util::ensure_dir(p)?;
        }
        std::fs::copy(src, dst).map_err(|e| format!("复制 {} -> {} 失败: {e}", src.display(), dst.display()))?;
        Ok(1)
    } else {
        Ok(0)
    }
}

fn copy_worktree_include(repo: &Path, dest: &Path) -> (Vec<String>, Vec<String>) {
    let mut copied = Vec::new();
    let mut warnings = Vec::new();
    let file = repo.join(".worktreeinclude");
    let Ok(content) = std::fs::read_to_string(&file) else {
        return (copied, warnings);
    };
    let repo_canon = clean_canon(repo);
    let dest_canon = clean_canon(dest);
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rel) = sanitize_include_rel(trimmed) else {
            warnings.push(format!("第 {} 行条目不安全或不受支持，已跳过: {}", idx + 1, trimmed));
            continue;
        };
        let src = repo_canon.join(&rel);
        if !src.exists() {
            warnings.push(format!("条目不存在，已跳过: {}", rel.display()));
            continue;
        }
        let src_real = clean_canon(&src);
        if !src_real.starts_with(&repo_canon) {
            warnings.push(format!("条目解析后越出仓库边界，已跳过: {}", rel.display()));
            continue;
        }
        let dst = dest_canon.join(&rel);
        if !dst.starts_with(&dest_canon) {
            warnings.push(format!("目标路径越界，已跳过: {}", rel.display()));
            continue;
        }
        match copy_entry_recursive(&src_real, &dst, 0) {
            Ok(n) if n > 0 => copied.push(format!("{}（{} 个文件）", rel.display(), n)),
            Ok(_) => warnings.push(format!("条目未复制到任何文件（可能为空目录或软链接）: {}", rel.display())),
            Err(e) => warnings.push(e),
        }
    }
    (copied, warnings)
}

fn meta_file() -> PathBuf {
    ext_util::data_root().join("worktrees.json")
}

async fn load_meta_root() -> Value {
    let _g = ext_util::global_lock().lock().await;
    ext_util::read_json(&meta_file())
}

async fn with_meta_entry<F>(key: &str, f: F) -> Result<(), String>
where
    F: FnOnce(&mut Map<String, Value>),
{
    let _g = ext_util::global_lock().lock().await;
    let mut root = ext_util::read_json(&meta_file());
    if !root.is_object() {
        root = json!({"items": {}});
    }
    if root.get("items").and_then(Value::as_object).is_none() {
        root["items"] = json!({});
    }
    let mut entry = root["items"]
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    entry.entry("note".to_string()).or_insert(json!(""));
    entry.entry("sleeping".to_string()).or_insert(json!(false));
    entry.entry("archived".to_string()).or_insert(json!(false));
    entry.entry("created_at".to_string()).or_insert(json!(ext_util::now_ms()));
    f(&mut entry);
    root["items"][key] = Value::Object(entry);
    ext_util::write_json(&meta_file(), &root)
}

async fn remove_meta_entry(key: &str) {
    let _g = ext_util::global_lock().lock().await;
    let mut root = ext_util::read_json(&meta_file());
    if let Some(items) = root.get_mut("items").and_then(Value::as_object_mut) {
        items.remove(key);
        let _ = ext_util::write_json(&meta_file(), &root);
    }
}

fn meta_str<'a>(m: Option<&'a Value>, k: &str, default: &'a str) -> String {
    m.and_then(|v| v.get(k)).and_then(Value::as_str).unwrap_or(default).to_string()
}

fn meta_bool(m: Option<&Value>, k: &str) -> bool {
    m.and_then(|v| v.get(k)).and_then(Value::as_bool).unwrap_or(false)
}

fn body_json(body: &[u8]) -> Result<Value, (u16, Value)> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(body)
        .map_err(|e| (400, ext_util::err("K400_JSON", format!("请求体不是合法 JSON: {e}"))))
}

fn vstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

async fn list_raw_worktrees(repo: &Path) -> Result<Vec<RawWorktree>, String> {
    let out = git(repo, &svec(&["worktree", "list", "--porcelain"]), 20).await;
    if !out.ok {
        let msg = if out.timed_out {
            out.error.unwrap_or_else(|| "git worktree list 超时".into())
        } else if !out.stderr.trim().is_empty() {
            out.stderr.trim().to_string()
        } else if let Some(e) = &out.error {
            e.clone()
        } else {
            format!("git worktree list 失败（exit {}）", out.code)
        };
        return Err(msg);
    }
    Ok(parse_porcelain(&out.stdout))
}

async fn is_git_repo(repo: &Path) -> bool {
    if !repo.is_dir() {
        return false;
    }
    let out = git(repo, &svec(&["rev-parse", "--is-inside-work-tree"]), 10).await;
    out.ok && out.stdout.trim() == "true"
}

async fn list_branches(repo: &Path) -> Vec<String> {
    let out = git(repo, &svec(&["for-each-ref", "--format=%(refname:short)", "refs/heads"]), 15).await;
    if !out.ok {
        return Vec::new();
    }
    out.stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('-') && valid_branch(l).is_ok())
        .map(|s| s.to_string())
        .collect()
}

async fn current_branch(repo: &Path) -> String {
    let out = git(repo, &svec(&["rev-parse", "--abbrev-ref", "HEAD"]), 10).await;
    if !out.ok {
        return String::new();
    }
    let s = out.stdout.trim();
    if s == "HEAD" {
        String::new()
    } else {
        s.to_string()
    }
}

fn pick_base(current_branch: &str, branches: &[String], requested: Option<&str>, exclude: Option<&str>) -> String {
    if let Some(b) = requested.map(str::trim).filter(|b| !b.is_empty()) {
        if valid_refish(b) {
            return b.to_string();
        }
    }
    let ok_cand = |c: &str| valid_refish(c) && exclude != Some(c);
    if ok_cand(current_branch) {
        return current_branch.to_string();
    }
    for cand in ["main", "master"] {
        if branches.iter().any(|b| b == cand) && ok_cand(cand) {
            return cand.to_string();
        }
    }
    if ok_cand("HEAD") {
        "HEAD".into()
    } else {
        "main".into()
    }
}

async fn branch_exists(repo: &Path, branch: &str) -> bool {
    let out = git(
        repo,
        &[ "show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}") ].iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        10,
    )
    .await;
    out.ok
}

async fn is_merged(repo: &Path, branch: &str, base: &str) -> bool {
    if valid_branch(branch).is_err() || !valid_refish(base) || branch == base {
        return branch == base;
    }
    let args: Vec<String> = vec![
        "merge-base".into(),
        "--is-ancestor".into(),
        branch.to_string(),
        base.to_string(),
    ];
    git(repo, &args, 12).await.ok
}

async fn resolve_main_repo(cwd: &Path, repo_hint: Option<&str>) -> Option<PathBuf> {
    if let Some(r) = repo_hint.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(r));
    }
    if !cwd.is_dir() {
        return None;
    }
    match list_raw_worktrees(cwd).await {
        Ok(list) if !list.is_empty() => Some(PathBuf::from(&list[0].path)),
        _ => None,
    }
}

async fn collect_instances_on(wt_path: &str, all: Option<&[Value]>) -> Vec<Value> {
    let owned;
    let list: &[Value] = match all {
        Some(l) => l,
        None => {
            owned = tokio::task::spawn_blocking(crate::instances::list_instances)
                .await
                .unwrap_or_default();
            &owned
        }
    };
    list.iter()
        .filter(|m| {
            let ws = m.get("workspace").and_then(Value::as_str).unwrap_or("");
            let online = m.get("online").and_then(Value::as_bool).unwrap_or(false);
            same_path(ws, wt_path) && online
        })
        .map(|m| {
            json!({
                "name": m.get("name").and_then(Value::as_str).unwrap_or(""),
                "port": m.get("port").and_then(Value::as_u64).unwrap_or(0),
                "url": m.get("url").and_then(Value::as_str).map(|s| s.to_string()).unwrap_or_else(|| {
                    format!("http://127.0.0.1:{}", m.get("port").and_then(Value::as_u64).unwrap_or(0))
                })
            })
        })
        .collect()
}

async fn worktree_summary(w: &RawWorktree, repo: &Path, base: &str, meta_root: &Value, all_inst: Option<&[Value]>) -> Value {
    let key = path_key(&w.path);
    let m = meta_root.get("items").and_then(|i| i.get(&key));
    let branch = short_branch(w);
    let merged = if w.bare || branch.starts_with('(') {
        false
    } else {
        is_merged(repo, &branch, base).await
    };
    let dirty = if w.bare {
        false
    } else {
        let out = git(Path::new(&w.path), &svec(&["status", "--porcelain"]), 12).await;
        out.ok && !out.stdout.trim().is_empty()
    };
    let instances = collect_instances_on(&w.path, all_inst).await;
    let head_short: String = w.head.chars().take(10).collect();
    json!({
        "path": w.path,
        "branch": branch,
        "head": head_short,
        "full_head": w.head,
        "is_main": w.is_main,
        "detached": w.detached,
        "bare": w.bare,
        "sleeping": meta_bool(m, "sleeping"),
        "archived": meta_bool(m, "archived"),
        "note": meta_str(m, "note", ""),
        "created_at": m.and_then(|v| v.get("created_at")).and_then(Value::as_u64).unwrap_or(0),
        "merged": merged,
        "dirty": dirty,
        "base": base,
        "instances": instances,
    })
}

async fn handle_list(query: &str) -> (u16, Value) {
    let q = ext_util::parse_query(query);
    let repo = q
        .get("repo")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(ext_util::workspace);
    let repo_str = repo.to_string_lossy().replace('\\', "/");
    if !is_git_repo(&repo).await {
        return (
            200,
            json!({
                "ok": true,
                "repo": repo_str,
                "is_git_repo": false,
                "branches": [],
                "current_branch": "",
                "worktrees": [],
                "has_worktreeinclude": repo.join(".worktreeinclude").is_file(),
                "message": format!("目录 {} 不是 Git 仓库（或 git 不可用）。可先在该目录执行 git init 初始化后再使用工作树。", repo_str),
            }),
        );
    }
    let raws = match list_raw_worktrees(&repo).await {
        Ok(r) => r,
        Err(e) => return (200, json!({"ok": true, "repo": repo_str, "is_git_repo": false, "branches": [], "current_branch": "", "worktrees": [], "has_worktreeinclude": false, "message": e})),
    };
    let branches = list_branches(&repo).await;
    let cur = current_branch(&repo).await;
    let base = pick_base(&cur, &branches, q.get("base").map(String::as_str), None);
    let meta_root = load_meta_root().await;
    let all_inst = tokio::task::spawn_blocking(crate::instances::list_instances)
        .await
        .unwrap_or_default();
    let mut items = Vec::with_capacity(raws.len());
    for w in &raws {
        items.push(worktree_summary(w, &repo, &base, &meta_root, Some(&all_inst)).await);
    }
    (
        200,
        json!({
            "ok": true,
            "repo": repo_str,
            "is_git_repo": true,
            "branches": branches,
            "current_branch": cur,
            "base": base,
            "worktrees": items,
            "has_worktreeinclude": repo.join(".worktreeinclude").is_file(),
        }),
    )
}

async fn handle_create(body: &[u8]) -> (u16, Value) {
    let v = match body_json(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let repo = vstr(&v, "repo").map(PathBuf::from).unwrap_or_else(ext_util::workspace);
    if !is_git_repo(&repo).await {
        return (400, ext_util::err("K400_GIT", format!("{} 不是 Git 仓库，无法创建 worktree", repo.display())));
    }
    let Some(branch) = vstr(&v, "branch") else {
        return (400, ext_util::err("K400_BRANCH", "branch 不能为空"));
    };
    if let Err(e) = valid_branch(branch) {
        return (400, ext_util::err("K400_BRANCH", e));
    }
    let existing_branch = v.get("existing_branch").and_then(Value::as_bool).unwrap_or(false);
    let copy_include = v.get("copy_include").and_then(Value::as_bool).unwrap_or(true);
    let note = v.get("note").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let cur = current_branch(&repo).await;
    let branches = list_branches(&repo).await;
    let base = pick_base(&cur, &branches, vstr(&v, "base"), None);

    if existing_branch && !branch_exists(&repo, branch).await {
        return (400, ext_util::err("K400_BRANCH_MISSING", format!("本地分支 {branch} 不存在，无法按已存在分支复用（可取消勾选后新建）")));
    }

    let dest = match vstr(&v, "path") {
        Some(p) => {
            if p.starts_with('-') || p.chars().any(|c| c.is_control()) {
                return (400, ext_util::err("K400_PATH", "工作树路径非法（不得以 - 开头或含控制字符）"));
            }
            PathBuf::from(p)
        }
        None => default_worktree_path(&repo, branch),
    };
    let dest_str = dest.to_string_lossy().replace('\\', "/");

    let mut args = svec(&["worktree", "add", "--no-track"]);
    if !existing_branch {
        args.push("-b".into());
        args.push(branch.to_string());
    }
    args.push(dest_str.clone());
    if !existing_branch {
        if !valid_refish(&base) {
            return (400, ext_util::err("K400_BASE", "base 起点参数非法"));
        }
        args.push(base.clone());
    }

    let out = git(&repo, &args, 120).await;
    if !out.ok {
        let detail = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        let msg = if out.timed_out {
            format!("git worktree add 超时: {}", out.error.unwrap_or_default())
        } else if let Some(e) = &out.error {
            format!("{detail}\n{e}")
        } else {
            detail.to_string()
        };
        return (
            400,
            json!({
                "ok": false,
                "error": {"code": "K400_WORKTREE_ADD", "message": msg},
                "stderr": out.stderr,
                "stdout": out.stdout,
            }),
        );
    }

    let mut include_copied = Vec::new();
    let mut include_warnings = Vec::new();
    if copy_include && repo.join(".worktreeinclude").is_file() {
        let (c, w) = tokio::task::spawn_blocking({
            let repo = clean_canon(&repo);
            let dest = clean_canon(&dest);
            move || copy_worktree_include(&repo, &dest)
        })
        .await
        .unwrap_or_else(|e| (Vec::new(), vec![format!(".worktreeinclude 复制任务异常: {e}")]));
        include_copied = c;
        include_warnings = w;
    }

    let key = path_key(&dest_str);
    if let Err(e) = with_meta_entry(&key, |entry| {
        entry.insert("path".into(), json!(dest_str));
        entry.insert("branch".into(), json!(branch));
        entry.insert("note".into(), json!(note));
        entry.insert("sleeping".into(), json!(false));
        entry.insert("archived".into(), json!(false));
        entry.insert("created_at".into(), json!(ext_util::now_ms()));
    })
    .await
    {
        include_warnings.push(format!("元数据写入失败（工作树已创建）: {e}"));
    }

    let summary = worktree_summary(
        &RawWorktree {
            path: dest_str.clone(),
            head: out.stdout.trim().to_string(),
            branch_ref: Some(format!("refs/heads/{branch}")),
            detached: false,
            bare: false,
            is_main: false,
        },
        &repo,
        &base,
        &load_meta_root().await,
        None,
    )
    .await;
    let head_out = git(&dest, &svec(&["rev-parse", "HEAD"]), 10).await;
    let mut wt = summary;
    if head_out.ok {
        wt["head"] = json!(head_out.stdout.trim().chars().take(10).collect::<String>());
        wt["full_head"] = json!(head_out.stdout.trim().to_string());
    }

    (
        200,
        json!({
            "ok": true,
            "worktree": wt,
            "base": base,
            "existing_branch": existing_branch,
            "include_copied": include_copied,
            "include_warnings": include_warnings,
            "stdout": out.stdout,
            "stderr": out.stderr,
        }),
    )
}

async fn handle_open(body: &[u8]) -> (u16, Value) {
    let v = match body_json(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(path) = vstr(&v, "path") else {
        return (400, ext_util::err("K400_PATH", "path 不能为空"));
    };
    if path.starts_with('-') {
        return (400, ext_util::err("K400_PATH", "path 非法"));
    }
    let wt_path = clean_canon(Path::new(path));
    if !wt_path.is_dir() {
        return (404, ext_util::err("K404_DIR", format!("目录不存在或不是文件夹: {}", wt_path.display())));
    }
    let Some(repo) = resolve_main_repo(&wt_path, vstr(&v, "repo")).await else {
        return (400, ext_util::err("K400_NOT_WORKTREE", "无法识别该路径所属的 Git 仓库"));
    };
    let raws = match list_raw_worktrees(&repo).await {
        Ok(r) => r,
        Err(e) => return (400, ext_util::err("K400_WORKTREE_LIST", e)),
    };
    let matched = raws.iter().find(|w| same_path(&w.path, &wt_path.to_string_lossy()));
    if matched.is_none() {
        return (400, ext_util::err("K400_NOT_WORKTREE", format!("路径 {} 不在该仓库的 git worktree 列表中", wt_path.display())));
    }

    let req_name = vstr(&v, "name").map(str::to_string);
    if let Some(n) = &req_name {
        if let Err(e) = crate::instances::validate_name(n) {
            return (400, ext_util::err("K400_NAME", e));
        }
    }
    let ws_str = wt_path.to_string_lossy().to_string();
    let ws_for_meta = ws_str.clone();
    let key = path_key(&ws_str);
    let res = tokio::task::spawn_blocking(move || {
        crate::instances::create_instance_with_agent(req_name.as_deref(), &ws_str, None)
    })
    .await;
    match res {
        Ok(Ok(val)) => {
            let _ = with_meta_entry(&key, |entry| {
                entry.insert("path".into(), json!(ws_for_meta));
                entry.insert("sleeping".into(), json!(false));
            })
            .await;
            (200, val)
        }
        Ok(Err(e)) => (500, ext_util::err("K500_OPEN_INSTANCE", e)),
        Err(e) => (500, ext_util::err("K500_OPEN_TASK", format!("打开实例任务异常: {e}"))),
    }
}

async fn handle_action(body: &[u8]) -> (u16, Value) {
    let v = match body_json(body) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(path) = vstr(&v, "path") else {
        return (400, ext_util::err("K400_PATH", "path 不能为空"));
    };
    let Some(action) = vstr(&v, "action").map(|s| s.to_ascii_lowercase()) else {
        return (400, ext_util::err("K400_ACTION", "action 不能为空"));
    };
    if path.starts_with('-') {
        return (400, ext_util::err("K400_PATH", "path 不得以 - 开头"));
    }
    let target_dir = PathBuf::from(path);
    let Some(repo) = resolve_main_repo(&target_dir, vstr(&v, "repo")).await else {
        return (400, ext_util::err("K400_REPO", "无法确定仓库路径（repo 参数缺失且无法从 path 推断）"));
    };
    let raws = match list_raw_worktrees(&repo).await {
        Ok(r) => r,
        Err(e) => return (400, ext_util::err("K400_WORKTREE_LIST", e)),
    };
    let Some(wt) = raws.iter().find(|w| same_path(&w.path, path)).cloned() else {
        return (404, ext_util::err("K404_WORKTREE", format!("路径 {path} 不在 git worktree 列表中")));
    };
    let key = path_key(&wt.path);

    if wt.is_main && !matches!(action.as_str(), "diff" | "open") {
        return (
            403,
            ext_util::err("K403_MAIN_WORKTREE", format!("主工作树受保护，不允许执行 {action}（主工作树仅支持 diff / open）")),
        );
    }
    if matches!(action.as_str(), "open") {
        return handle_open(body).await;
    }
    if matches!(action.as_str(), "diff") {
        return handle_diff(Some(body), None).await;
    }

    match action.as_str() {
        "sleep" => {
            let all = tokio::task::spawn_blocking(crate::instances::list_instances)
                .await
                .unwrap_or_default();
            let names: Vec<String> = all
                .iter()
                .filter(|m| {
                    let ws = m.get("workspace").and_then(Value::as_str).unwrap_or("");
                    let stopped = m.get("stopped").and_then(Value::as_bool).unwrap_or(false);
                    same_path(ws, &wt.path) && !stopped
                })
                .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_string))
                .collect();
            let to_stop = names.clone();
            let stopped_res = tokio::task::spawn_blocking(move || {
                let mut ok_list = Vec::new();
                let mut errs = Vec::new();
                for n in to_stop {
                    match crate::instances::stop_instance(&n) {
                        Ok(_) => ok_list.push(n),
                        Err(e) => errs.push(format!("{n}: {e}")),
                    }
                }
                (ok_list, errs)
            })
            .await;
            let (stopped_list, errs) = stopped_res.unwrap_or_else(|_| (Vec::new(), vec!["停止任务异常".into()]));
            let _ = with_meta_entry(&key, |entry| {
                entry.insert("sleeping".into(), json!(true));
                entry.insert("path".into(), json!(wt.path));
            })
            .await;
            (
                200,
                json!({"ok": true, "action": "sleep", "sleeping": true, "stopped": stopped_list, "requested": names, "warnings": errs}),
            )
        }
        "wake" => match with_meta_entry(&key, |entry| {
            entry.insert("sleeping".into(), json!(false));
        })
        .await
        {
            Ok(()) => (200, json!({"ok": true, "action": "wake", "sleeping": false, "hint": "已标记唤醒，可点击「打开实例」启动或复用实例"})),
            Err(e) => (500, ext_util::err("K500_META", e)),
        },
        "archive" | "unarchive" => {
            let flag = action == "archive";
            match with_meta_entry(&key, |entry| {
                entry.insert("archived".into(), json!(flag));
            })
            .await
            {
                Ok(()) => (200, json!({"ok": true, "action": action, "archived": flag})),
                Err(e) => (500, ext_util::err("K500_META", e)),
            }
        }
        "remove" | "delete" => {
            let force = v.get("force").and_then(Value::as_bool).unwrap_or(false);
            let delete_branch = v.get("delete_branch").and_then(Value::as_bool).unwrap_or(false);
            let branch = wt.branch_ref.as_deref().and_then(|r| r.strip_prefix("refs/heads/")).map(str::to_string);
            let branches = list_branches(&repo).await;
            let cur = current_branch(&repo).await;
            let base = pick_base(&cur, &branches, vstr(&v, "base"), branch.as_deref());

            if delete_branch {
                let Some(b) = &branch else {
                    return (400, ext_util::err("K400_BRANCH", "该工作树处于 detached HEAD（或 bare），无分支可删除（可保留分支移除工作树）"));
                };
                if valid_branch(b).is_err() || !valid_refish(&base) {
                    return (400, ext_util::err("K400_BRANCH", "分支名或 base 校验失败，拒绝删除分支"));
                }
                let merged = is_merged(&repo, b, &base).await;
                if !merged && !force {
                    return (
                        409,
                        json!({
                            "ok": false,
                            "unmerged": true,
                            "branch": b,
                            "base": base,
                            "worktree_kept": true,
                            "error": {
                                "code": "K409_UNMERGED",
                                "message": format!("分支尚未合并到 {base}，已保留分支与工作树，绝不自动删除未合并分支。如确认放弃这些提交，请显式选择强制删除。")
                            }
                        }),
                    );
                }
            }

            let mut args = svec(&["worktree", "remove"]);
            if force {
                args.push("--force".into());
            }
            args.push(wt.path.clone());
            let out = git(&repo, &args, 60).await;
            if !out.ok {
                let detail = if !out.stderr.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
                return (
                    400,
                    json!({
                        "ok": false,
                        "dirty_or_locked": !force,
                        "stderr": out.stderr,
                        "stdout": out.stdout,
                        "error": {
                            "code": "K400_WORKTREE_REMOVE",
                            "message": format!("git worktree remove 失败（未删除任何分支）: {detail}\n提示：若工作区有未提交或未跟踪改动，git 会拒绝移除；确认放弃改动可勾选强制移除（force）。")
                        }
                    }),
                );
            }

            let mut branch_deleted = false;
            let mut branch_warning: Option<String> = None;
            if delete_branch {
                if let Some(b) = &branch {
                    if valid_branch(b).is_ok() {
                        let flag = if force { "-D" } else { "-d" };
                        let bout = git(&repo, &svec(&["branch", flag, b]), 30).await;
                        if bout.ok {
                            branch_deleted = true;
                        } else {
                            branch_warning = Some(format!(
                                "工作树已移除，但删除分支 {b} 失败（分支仍保留）: {}",
                                if !bout.stderr.trim().is_empty() { bout.stderr.trim() } else { bout.stdout.trim() }
                            ));
                        }
                    } else {
                        branch_warning = Some(format!("分支名 {b} 未通过安全校验，已跳过删分支（分支保留）"));
                    }
                }
            }
            remove_meta_entry(&key).await;
            (
                200,
                json!({
                    "ok": true,
                    "action": action,
                    "removed": true,
                    "path": wt.path,
                    "branch": branch,
                    "branch_deleted": branch_deleted,
                    "branch_warning": branch_warning,
                    "stderr": out.stderr,
                    "stdout": out.stdout,
                }),
            )
        }
        "merge" => {
            let Some(b) = wt.branch_ref.as_deref().and_then(|r| r.strip_prefix("refs/heads/")) else {
                return (400, ext_util::err("K400_BRANCH", "detached HEAD 工作树无分支可合并"));
            };
            if valid_branch(b).is_err() {
                return (400, ext_util::err("K400_BRANCH", "分支名未通过安全校验"));
            }
            let branches = list_branches(&repo).await;
            let cur = current_branch(&repo).await;
            let base = pick_base(&cur, &branches, vstr(&v, "base"), Some(b));
            if cur != base {
                return (
                    400,
                    json!({
                        "ok": false,
                        "current_branch": cur,
                        "base": base,
                        "error": {
                            "code": "K400_MERGE_BASE",
                            "message": format!("主仓库当前检出的分支是「{}」，不是目标 base「{base}」。请先在主工作树切换到 {base}（或指定 base 为 {cur}）后再执行合并。", if cur.is_empty() { "(detached)" } else { &cur })
                        }
                    }),
                );
            }
            let out = git(&repo, &svec(&["merge", "--no-ff", b]), 120).await;
            if !out.ok {
                let detail = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_string();
                return (
                    409,
                    json!({
                        "ok": false,
                        "conflict": true,
                        "branch": b,
                        "base": base,
                        "stdout": out.stdout,
                        "stderr": out.stderr,
                        "error": {"code": "K409_MERGE_CONFLICT", "message": format!("合并 {b} → {base} 未完成（可能存在冲突，请前往主工作树处理或 git merge --abort）:\n{detail}")}
                    }),
                );
            }
            (200, json!({"ok": true, "action": "merge", "branch": b, "base": base, "stdout": out.stdout, "stderr": out.stderr}))
        }
        other => (400, ext_util::err("K400_ACTION", format!("未知 action: {other}"))),
    }
}

fn truncate_text(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    (s[..i].to_string(), true)
}

async fn handle_diff(body: Option<&[u8]>, query: Option<&str>) -> (u16, Value) {
    let mut v = json!({});
    if let Some(b) = body {
        match body_json(b) {
            Ok(bv) => v = bv,
            Err(e) => return e,
        }
    }
    let q = query.map(ext_util::parse_query).unwrap_or_default();
    let path_opt = vstr(&v, "path").map(str::to_string).or_else(|| q.get("path").cloned()).filter(|s| !s.trim().is_empty());
    let Some(path) = path_opt else {
        return (400, ext_util::err("K400_PATH", "path 不能为空"));
    };
    if path.starts_with('-') {
        return (400, ext_util::err("K400_PATH", "path 非法"));
    }
    let wt_dir = PathBuf::from(&path);
    if !wt_dir.is_dir() {
        return (404, ext_util::err("K404_DIR", format!("工作树目录不存在: {path}")));
    }
    let repo_hint = vstr(&v, "repo").map(str::to_string).or_else(|| q.get("repo").cloned());
    let repo = resolve_main_repo(&wt_dir, repo_hint.as_deref()).await.unwrap_or_else(|| wt_dir.clone());
    let raws = list_raw_worktrees(&repo).await.unwrap_or_default();
    let matched = raws.iter().find(|w| same_path(&w.path, &path));
    if !raws.is_empty() && matched.is_none() {
        return (400, ext_util::err("K400_NOT_WORKTREE", format!("路径 {path} 不属于该仓库的 worktree")));
    }

    let base_param = vstr(&v, "base").map(str::to_string).or_else(|| q.get("base").cloned()).filter(|s| !s.trim().is_empty());
    let base = match &base_param {
        Some(b) => {
            if !valid_refish(b) {
                return (400, ext_util::err("K400_BASE", "base 参数非法"));
            }
            b.clone()
        }
        None => {
            let branches = list_branches(&repo).await;
            let cur = current_branch(&repo).await;
            let branch = matched.map(short_branch).unwrap_or_default();
            pick_base(&cur, &branches, None, if branch.starts_with('(') { None } else { Some(branch.as_str()) })
        }
    };

    let stat_out = git(&wt_dir, &["diff".into(), "--stat".into(), base.clone()], 25).await;
    let diff_out = git(&wt_dir, &["diff".into(), "--no-color".into(), base.clone()], 35).await;
    let br_stat_out = git(&wt_dir, &["diff".into(), "--stat".into(), format!("{base}...HEAD")], 25).await;
    let untracked_out = git(&wt_dir, &svec(&["ls-files", "--others", "--exclude-standard"]), 20).await;

    if !diff_out.ok {
        let detail = if !diff_out.stderr.trim().is_empty() { diff_out.stderr.trim() } else { diff_out.stdout.trim() };
        return (
            400,
            json!({"ok": false, "error": {"code": "K400_DIFF", "message": format!("git diff 失败: {detail}"), "stderr": diff_out.stderr, "base": base}}),
        );
    }

    let (diff_text, truncated) = truncate_text(&diff_out.stdout, DIFF_MAX_BYTES);
    let untracked: Vec<String> = untracked_out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();

    (
        200,
        json!({
            "ok": true,
            "path": path,
            "base": base,
            "stat": stat_out.stdout,
            "diff": diff_text,
            "branch_stat": br_stat_out.stdout,
            "untracked": untracked,
            "truncated": truncated,
        }),
    )
}

/// `/api/worktrees` 统一入口。
pub async fn route(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    let _ = kernel;
    if !route.starts_with("/api/worktrees") {
        return None;
    }
    let sub = route.trim_end_matches('/');
    let out = match (method.to_ascii_uppercase().as_str(), sub) {
        ("GET", "/api/worktrees") => handle_list(query).await,
        ("POST", "/api/worktrees/create") => handle_create(body).await,
        ("POST", "/api/worktrees/open") => handle_open(body).await,
        ("POST", "/api/worktrees/action") => handle_action(body).await,
        ("GET", "/api/worktrees/diff") => handle_diff(None, Some(query)).await,
        ("POST", "/api/worktrees/diff") => handle_diff(Some(body), Some(query)).await,
        (_, "/api/worktrees" | "/api/worktrees/create" | "/api/worktrees/open" | "/api/worktrees/action" | "/api/worktrees/diff") => {
            (405, ext_util::err("K405", "Method Not Allowed"))
        }
        _ => (404, ext_util::err("K404_WORKTREES_ROUTE", format!("未知的 worktrees 路由: {route}"))),
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_porcelain_variants() {
        let text = "\
worktree D:/dev/project
HEAD 0123456789abcdef0123456789abcdef01234567
branch refs/heads/main

worktree D:/dev/project-worktrees/feat-a
HEAD abcdef0123456789abcdef0123456789abcdef01
branch refs/heads/feat/a

worktree D:/dev/project-worktrees/detached-one
HEAD 1111111122222222333333334444444455555555
detached

worktree /srv/bare.git
bare
";
        let list = parse_porcelain(text);
        assert_eq!(list.len(), 4);
        assert!(list[0].is_main);
        assert_eq!(list[0].branch_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(short_branch(&list[0]), "main");
        assert_eq!(short_branch(&list[1]), "feat/a");
        assert!(!list[1].is_main);
        assert!(list[2].detached);
        assert_eq!(short_branch(&list[2]), "(detached)");
        assert!(list[3].bare);
        assert_eq!(list[3].path, "/srv/bare.git");
        assert!(parse_porcelain("").is_empty());
    }

    #[test]
    fn test_parse_porcelain_quoted_path() {
        let text = "worktree \"D:/dev/my\\\"repo\"\nHEAD 12345678\nbranch refs/heads/fix-1\n\n";
        let list = parse_porcelain(text);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, "D:/dev/my\"repo");
    }

    #[test]
    fn test_valid_branch_rules() {
        for ok in ["main", "feat/foo-bar_1.2", "fix-123", "v1.0/rc2"] {
            assert!(valid_branch(ok).is_ok(), "应当通过: {ok}");
        }
        for bad in [
            "", "-b", "-Dfoo", "--upload-pack=x", "foo bar", "foo\tbar", "a\nb", "a\x01b", "a..b",
            "a//b", "a@{b", "a:b", "a*b", "a?b", "a[b", "a~b", "a^b", "/foo", "foo/", "foo.", ".foo",
            "foo.lock", "a\\b",
        ] {
            assert!(valid_branch(bad).is_err(), "应当拒绝: {bad:?}");
        }
    }

    #[test]
    fn test_include_sanitize_safety() {
        assert_eq!(sanitize_include_rel(".env"), Some(PathBuf::from(".env")));
        assert_eq!(sanitize_include_rel("  \"config/dev key.json\"  "), Some(PathBuf::from("config/dev key.json")));
        assert_eq!(sanitize_include_rel("./local/secrets.toml"), Some(PathBuf::from("local/secrets.toml")));

        for bad in [
            "", "   ", "# comment", "#../foo", "../secret", "..\\secret", "a/../../b", "./../x",
            "/etc/passwd", "\\windows\\system32", "C:/Windows/win.ini", "C:\\Windows\\win.ini",
            "c:evil.txt", "//server/share", "~/.ssh/id_rsa", ".git/config", "sub/.git/hooks/x",
            "foo\0bar", "a\nb", "dir:stream",
        ] {
            assert!(sanitize_include_rel(bad).is_none(), "应当拒绝条目: {bad:?}");
        }
    }

    #[test]
    fn test_slugs_and_instance_names() {
        assert_eq!(slugify_branch("Feat/Add_OAuth"), "feat-add_oauth");
        let n = default_instance_name("feat/a-very-long-branch-name-that-would-overflow-limit");
        assert!(n.starts_with("wt-"));
        assert!(n.len() <= 32);
        assert!(crate::instances::validate_name(&n).is_ok());
        let p = default_worktree_path(Path::new("D:/repos/myproj"), "feat/login");
        let ps = p.to_string_lossy().replace('\\', "/");
        assert!(ps.contains("myproj-worktrees/feat-login"), "默认路径应在仓库同级而非内部: {ps}");
    }

    #[test]
    fn test_truncate_multibyte() {
        let s = "中文测试".repeat(100);
        let (out, trunc) = truncate_text(&s, 10);
        assert!(trunc);
        assert!(out.len() <= 10);
    }
}
