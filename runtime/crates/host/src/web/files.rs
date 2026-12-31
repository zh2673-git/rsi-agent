//! `/files` 工作区文件服务（W10 自 frontend.rs 拆分）：按 mime 服务工作区内文件，
//! 与文件工具同一越界纪律（realpath ⊆ WORKSPACE_ROOT）。
use super::{bad_request, json_resp, parse_query, percent_decode};
use crate::config;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// 工具源码目录（内置 9 件 + 动态装载池）：PLUGINS_DIR/tools，缺省 <workspace>/plugins/tools。
pub(super) fn tools_dir() -> std::path::PathBuf {
    std::env::var_os("PLUGINS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| config::workspace_dir().join("plugins"))
        .join("tools")
}

/// GET /api/tree?limit=：工作区文件清单（W14 文件树数据源）。递归遍历 WORKSPACE_ROOT
/// （跳过噪音目录 .git/node_modules/target/__pycache__/.venv/venv/dist/build/.idea/.stream
/// 与点目录），返回扁平相对路径数组（正斜杠 + size），目录/文件排序（目录在前）。
/// 上限保护：max_depth=6、max_entries（默认 3000，≤20000），超限标 truncated。
/// 只读清单不涉及越界写；路径口径与 /files 一致（同一 WORKSPACE_ROOT 基准）。
pub(super) async fn list_workspace_tree(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    const MAX_DEPTH: usize = 6;
    const NOISE: &[&str] = &[
        ".git", "node_modules", "target", "__pycache__", ".venv", "venv", "dist", "build",
        ".idea", ".stream", ".trae", ".vscode",
    ];
    let ws_base = std::env::var_os("WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config::workspace_dir);
    let ws = std::fs::canonicalize(&ws_base).unwrap_or_else(|_| ws_base);
    let limit = parse_query(query)
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map(|v| v.clamp(1, 20_000))
        .unwrap_or(3_000);

    // 深度优先收集（迭代栈实现，避免递归）；剪枝噪音/点目录；symlink 不跟随（walkdir 语义）
    let mut files: Vec<(String, u64)> = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(std::path::PathBuf, String, usize)> = vec![(ws.clone(), String::new(), 0)];
    while let Some((dir, rel_prefix, depth)) = stack.pop() {
        let mut entries: Vec<(std::path::PathBuf, bool, u64)> = Vec::new();
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || NOISE.contains(&name.as_str()) {
                continue;
            }
            let is_dir = ft.is_dir();
            let size = if is_dir { 0 } else { e.metadata().map(|m| m.len()).unwrap_or(0) };
            entries.push((e.path(), is_dir, size));
        }
        // 目录在前，各自按名排序
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.file_name().cmp(&b.0.file_name())));
        for (path, is_dir, size) in entries {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            let rel = if rel_prefix.is_empty() { name } else { format!("{rel_prefix}/{name}") };
            if is_dir {
                if depth + 1 < MAX_DEPTH {
                    stack.push((path.clone(), rel, depth + 1));
                }
            } else {
                if files.len() >= limit {
                    truncated = true;
                    break;
                }
                files.push((rel, size));
            }
        }
        if truncated {
            break;
        }
    }
    // 栈遍历顺序非全局有序 → 最终按路径排序稳定输出（目录前缀天然聚簇）
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let payload = json!({
        "ok": true,
        "root": ws.to_string_lossy(),
        "count": files.len(),
        "truncated": truncated,
        "files": files.iter().map(|(p, s)| json!({"path": p, "size": s})).collect::<Vec<_>>(),
    });
    json_resp(stream, 200, payload).await
}

/// 变更快照目录（R15 回滚撤销 + 双侧 diff）：MEMORY_DATA_DIR/undo，缺省
/// <workspace>/plugins/memory/data/undo——与 files.py `_undo_dir` 同一口径。
pub(super) fn undo_dir() -> std::path::PathBuf {
    let base = std::env::var_os("MEMORY_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| config::workspace_dir().join("plugins").join("memory").join("data"));
    base.join("undo")
}

/// GET /api/fc-snapshot?id=&side=before|after：取一次文件变更的前/后快照原始字节
/// （前端 diff 视图数据源）。id 形如 `{13位毫秒}-{8位hex}`（files.py 生成），严格校验
/// 防穿越；快照目录在工作区外，此端点是前端唯一取用通道。
pub(super) async fn serve_undo_snapshot(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let q = parse_query(query);
    let id = q.get("id").map(String::as_str).unwrap_or("");
    let side = q.get("side").map(String::as_str).unwrap_or("");
    let valid_id = match id.split_once('-') {
        Some((ts, hex)) => {
            ts.len() == 13
                && ts.bytes().all(|b| b.is_ascii_digit())
                && hex.len() == 8
                && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        None => false,
    };
    if !valid_id || !matches!(side, "before" | "after") {
        return json_resp(stream, 400, bad_request("非法 id 或 side", Some("id"))).await;
    }
    let path = undo_dir().join(format!("{id}.{side}"));
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => {
            return json_resp(
                stream,
                404,
                json!({"ok": false, "error": {"code": "K404", "message": "快照不存在（超限或无快照的变更无 undo 数据）"}}),
            )
            .await
        }
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

/// 回滚前收集待撤销变更：读会话 trace（R2 物理截断**之前**），从第 `upto_user_index`
/// 条 user 事件（0 基）起至文件尾的区间内收集带 undo 引用的 file_change 事件。
/// session 严格校验（文件名拼接防穿越）；无 trace 文件（纯 memory 会话）→ 空清单。
pub(super) fn collect_undo_items(session: &str, upto_user_index: u64) -> Vec<Value> {
    if session.is_empty() || session.contains(['/', '\\']) || session.contains("..") {
        return Vec::new();
    }
    let Some(traces) = undo_dir().parent().map(|p| p.join("traces")) else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(traces.join(format!("{session}.jsonl"))) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let (mut user_idx, mut in_region) = (0u64, false);
    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if !in_region && v.get("type").and_then(Value::as_str) == Some("user") {
            if user_idx == upto_user_index {
                in_region = true;
            }
            user_idx += 1;
        }
        if in_region
            && v.get("type").and_then(Value::as_str) == Some("file_change")
            && v.get("undo").and_then(|u| u.get("id")).and_then(Value::as_str).is_some()
        {
            items.push(json!({"path": v.get("path"), "op": v.get("op"), "undo": v.get("undo")}));
        }
    }
    items
}

/// 执行文件撤销（回滚截断后调用）：倒序逐条恢复。安全纪律：
/// - 冲突检测：当前文件字节必须与该次变更的 after 快照完全一致才撤销——agent 写完后
///   人又改过 → 跳过并报告，绝不硬覆盖用户改动；
/// - created（新建文件）→ 删除；deleted（W16 bash 删除）→ 文件须仍不存在（被重建则
///   跳过），还原 before 快照字节；覆盖/编辑 → 还原 before 快照原始字节；
/// - 路径走 /files 同款 realpath 工作区边界校验；成功后删除快照对。
/// 返回 (已撤销路径, 跳过明细)。
pub(super) fn undo_file_changes(items: &[Value]) -> (Vec<String>, Vec<Value>) {
    let ws_base = std::env::var_os("WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config::workspace_dir);
    let ws = std::fs::canonicalize(&ws_base).unwrap_or_else(|_| ws_base);
    let ws_s = os_normcase(&ws);
    let (mut undone, mut skipped) = (Vec::new(), Vec::new());
    for it in items.iter().rev() {
        let Some(path) = it.get("path").and_then(Value::as_str) else { continue };
        let Some(id) = it.get("undo").and_then(|u| u.get("id")).and_then(Value::as_str) else { continue };
        let meta = it.get("undo").cloned().unwrap_or(json!({}));
        let created = meta.get("created").and_then(Value::as_bool).unwrap_or(false);
        let deleted = meta.get("deleted").and_then(Value::as_bool).unwrap_or(false);
        let rel = path.replace('\\', "/");
        if rel.is_empty() || rel.split('/').any(|seg| seg == "..") {
            skipped.push(json!({"path": path, "reason": "非法路径"}));
            continue;
        }
        let real = std::fs::canonicalize(ws.join(&rel)).ok();
        if let Some(r) = &real {
            let rs = os_normcase(r);
            if !(rs == ws_s
                || rs.starts_with(&format!("{ws_s}{}", std::path::MAIN_SEPARATOR_STR))
                || rs.starts_with(&format!("{ws_s}\\")))
            {
                skipped.push(json!({"path": path, "reason": "路径越界"}));
                continue;
            }
        }
        let (after_p, before_p) = (undo_dir().join(format!("{id}.after")), undo_dir().join(format!("{id}.before")));
        let restored = if deleted {
            // W16 删除恢复：文件当前必须不存在（被重建 → 跳过，不覆盖重建内容）
            if real.is_some() {
                skipped.push(json!({"path": path, "reason": "文件在删除后又被重建，跳过恢复"}));
                continue;
            }
            match std::fs::read(&before_p) {
                Ok(b) => std::fs::write(ws.join(&rel), b).is_ok(),
                Err(_) => false,
            }
        } else {
            let Some(r) = real else {
                skipped.push(json!({"path": path, "reason": "文件不存在"}));
                continue;
            };
            // 冲突检测：当前文件必须与该次变更写入的 after 快照逐字节一致才撤销
            match (std::fs::read(&r), std::fs::read(&after_p)) {
                (Ok(cur), Ok(after)) if cur == after => {}
                (Ok(_), Ok(_)) => {
                    skipped.push(json!({"path": path, "reason": "变更后文件又被修改，跳过撤销"}));
                    continue;
                }
                _ => {
                    skipped.push(json!({"path": path, "reason": "快照缺失或不可读"}));
                    continue;
                }
            }
            if created {
                std::fs::remove_file(&r).is_ok()
            } else {
                match std::fs::read(&before_p) {
                    Ok(b) => std::fs::write(&r, b).is_ok(),
                    Err(_) => false,
                }
            }
        };
        if !restored {
            skipped.push(json!({"path": path, "reason": "撤销写入失败"}));
            continue;
        }
        let _ = std::fs::remove_file(&after_p);
        let _ = std::fs::remove_file(&before_p);
        undone.push(path.to_string());
    }
    (undone, skipped)
}

fn clean_canon_path(p: &std::path::Path) -> std::path::PathBuf {
    let s = p.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(stripped)
    } else {
        p.to_path_buf()
    }
}

/// 与 Python files.py::allowed_roots() 同口径：主工作区 + 用户授权额外目录（tools.extra_dirs）。
pub(super) fn file_allowed_roots() -> Vec<std::path::PathBuf> {
    let ws_base = std::env::var_os("WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config::workspace_dir);
    let ws = clean_canon_path(&std::fs::canonicalize(&ws_base).unwrap_or(ws_base));
    let mut out = vec![ws];
    if let Ok(raw) = std::env::var("WORKSPACE_EXTRA_DIRS") {
        if let Ok(arr) = serde_json::from_str::<Vec<String>>(&raw) {
            for s in arr {
                if let Ok(c) = std::fs::canonicalize(&s) {
                    let c = clean_canon_path(&c);
                    if !out.iter().any(|r| os_normcase(r) == os_normcase(&c)) {
                        out.push(c);
                    }
                }
            }
        }
    }
    // 工具侧自动授权落盘的 tools.extra_dirs：host env 未必同步刷新，这里现读配置合并，
    // 保证自动放行过的目录立刻可以在右侧并排预览（无需重启 host）。
    let cfg = config::load_config();
    if let Some(arr) = cfg.get("tools").and_then(|t| t.get("extra_dirs")).and_then(serde_json::Value::as_array) {
        for s in arr.iter().filter_map(serde_json::Value::as_str) {
            if let Ok(c) = std::fs::canonicalize(s.trim()) {
                let c = clean_canon_path(&c);
                if !out.iter().any(|r| os_normcase(r) == os_normcase(&c)) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn path_within(a: &std::path::Path, root: &std::path::Path) -> bool {
    let (sa, sb) = (os_normcase(a), os_normcase(root));
    sa == sb
        || sa.starts_with(&format!("{sb}{}", std::path::MAIN_SEPARATOR_STR))
        || sa.starts_with(&format!("{sb}\\"))
        || sa.starts_with(&format!("{sb}/"))
}

/// 解析单段 HTTP Range：Ok(None)=整文件；Ok(Some((start, end_inclusive)))=206；Err=416。
fn parse_single_range(hdr: Option<&str>, total: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(h) = hdr else { return Ok(None) };
    let Some(spec) = h.trim().strip_prefix("bytes=") else { return Err(()) };
    let spec = spec.split(',').next().unwrap_or("").trim();
    let Some((a, b)) = spec.split_once('-') else { return Err(()) };
    let (a, b) = (a.trim(), b.trim());
    if total == 0 {
        return Err(());
    }
    if a.is_empty() {
        // 后缀范围 bytes=-N：最后 N 字节
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        let start = total.saturating_sub(n);
        return Ok(Some((start, total - 1)));
    }
    let start: u64 = a.parse().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        let e: u64 = b.parse().map_err(|_| ())?;
        if e < start {
            return Err(());
        }
        e.min(total - 1)
    };
    Ok(Some((start, end)))
}

fn is_abs_like(rel: &str) -> bool {
    let pb = std::path::PathBuf::from(rel);
    if pb.is_absolute() {
        return true;
    }
    let b = rel.as_bytes();
    (b.len() >= 3 && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')) || rel.starts_with("//")
}

/// GET /files/{path}[?download=1]：按 mime 服务已授权根内的文件（主工作区 + tools.extra_dirs）。
/// 支持 HTTP Range（视频/音频边下边播与拖动进度条）；流式分块写出，不整文件读进内存。
pub(super) async fn serve_workspace_file(
    stream: &mut TcpStream,
    raw: &str,
    query: &str,
    range_hdr: Option<&str>,
) -> anyhow::Result<()> {
    const MAX_RANGE_CHUNK: u64 = 64 * 1024 * 1024;
    let roots = file_allowed_roots();
    let ws = roots.first().cloned().unwrap_or_else(|| clean_canon_path(&config::workspace_dir()));
    // 路径归一正斜杠（历史 artifact 可能含反斜杠/绝对前缀），穿越校验统一按 '/'
    let rel = percent_decode(raw.trim_end_matches('/')).replace('\\', "/");
    if rel.is_empty() || rel.contains('\0') || rel.split('/').any(|seg| seg == "..") {
        return json_resp(stream, 400, bad_request("非法路径", Some("path"))).await;
    }
    let is_abs = is_abs_like(&rel);
    let full = if is_abs {
        std::path::PathBuf::from(&rel)
    } else {
        ws.join(&rel)
    };
    let real = match std::fs::canonicalize(&full) {
        Ok(r) => clean_canon_path(&r),
        Err(_) => {
            let mut found: Option<std::path::PathBuf> = None;
            // 兜底 1：历史产物路径带「工作区目录名/」前缀 → 截前缀重试。
            let root_name = ws.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !is_abs && !root_name.is_empty() {
                if let Some((_, rest)) = rel.split_once(&format!("{root_name}/")) {
                    if let Ok(r) = std::fs::canonicalize(ws.join(rest)) {
                        found = Some(clean_canon_path(&r));
                    }
                }
            }
            // 兜底 2：相对路径在主工作区没有，但在某个已授权额外根内存在。
            if found.is_none() && !is_abs {
                for r in roots.iter().skip(1) {
                    if let Ok(c) = std::fs::canonicalize(r.join(&rel)) {
                        found = Some(clean_canon_path(&c));
                        break;
                    }
                }
            }
            match found {
                Some(r) => r,
                None => {
                    return json_resp(
                        stream,
                        404,
                        json!({"ok": false, "error": {"code": "K404", "message": format!("文件不存在: {rel}")}}),
                    )
                    .await
                }
            }
        }
    };
    if !roots.iter().any(|r| path_within(&real, r)) {
        return json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "message": "路径越界：不在已授权目录内"}}),
        )
        .await;
    }
    if !real.is_file() {
        return json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "message": "该路径不是文件（目录不支持预览）"}}),
        )
        .await;
    }
    let total = std::fs::metadata(&real)?.len();
    let (start, end, partial) = match parse_single_range(range_hdr, total) {
        Ok(None) => (0u64, total.saturating_sub(1), false),
        Ok(Some((s, e))) => {
            let capped_end = if MAX_RANGE_CHUNK > 0 { e.min(s.saturating_add(MAX_RANGE_CHUNK - 1)) } else { e };
            (s, capped_end, true)
        }
        Err(()) => {
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\ncontent-range: bytes */{total}\r\naccept-ranges: bytes\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await?;
            stream.flush().await?;
            return Ok(());
        }
    };
    let len = if total == 0 { 0 } else { end - start + 1 };
    let mime = mime_for(&real);
    let download = parse_query(query).contains_key("download");
    let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
    let disp = if download {
        format!("attachment; filename*=UTF-8''{}", percent_encode(&name))
    } else {
        "inline".to_string()
    };
    let mut head = format!(
        "HTTP/1.1 {}\r\ncontent-type: {mime}\r\ncontent-disposition: {disp}; filename=\"{}\"\r\ncache-control: no-store\r\naccept-ranges: bytes\r\n",
        if partial { "206 Partial Content" } else { "200 OK" },
        name.replace(['\\', '"', '\r', '\n'], "_"),
    );
    if partial {
        head.push_str(&format!("content-range: bytes {start}-{end}/{total}\r\n"));
    }
    head.push_str(&format!("content-length: {len}\r\nconnection: close\r\n\r\n"));
    stream.write_all(head.as_bytes()).await?;

    if len > 0 {
        let mut f = tokio::fs::File::open(&real).await?;
        f.seek(std::io::SeekFrom::Start(start)).await?;
        let mut remaining = len;
        let mut buf = vec![0u8; 128 * 1024];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = f.read(&mut buf[..want]).await?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n]).await?;
            remaining -= n as u64;
        }
    }
    stream.flush().await?;
    Ok(())
}

fn os_normcase(p: &std::path::Path) -> String {
    #[cfg(target_os = "windows")]
    {
        p.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        p.to_string_lossy().into_owned()
    }
}

/// 按扩展名推 Content-Type（MVP 清单：产物卡片用到的 + 常见文本/图片）。
fn mime_for(p: &std::path::Path) -> &'static str {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "txt" | "log" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "opus" => "audio/opus",
        "py" | "rs" | "toml" | "sh" | "sql" | "ts" | "tsx" | "jsx" => "text/plain; charset=utf-8",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// 最小 percent-encode（RFC 5987 filename*）：非 unreserved 字节转 %XX。
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing_variants() {
        assert_eq!(parse_single_range(None, 100), Ok(None));
        assert_eq!(parse_single_range(Some("bytes=0-9"), 100), Ok(Some((0, 9))));
        assert_eq!(parse_single_range(Some("bytes=10-"), 100), Ok(Some((10, 99))));
        assert_eq!(parse_single_range(Some("bytes=-20"), 100), Ok(Some((80, 99))));
        assert_eq!(parse_single_range(Some("bytes=95-200"), 100), Ok(Some((95, 99))));
        assert_eq!(parse_single_range(Some("bytes=100-"), 100), Err(()));
        assert_eq!(parse_single_range(Some("bytes=20-10"), 100), Err(()));
        assert_eq!(parse_single_range(Some("bytes=abc"), 100), Err(()));
        assert_eq!(parse_single_range(Some("items=0-1"), 100), Err(()));
        assert_eq!(parse_single_range(Some("bytes=0-0"), 0), Err(()));
    }

    #[test]
    fn abs_like_detection() {
        assert!(is_abs_like("D:/work/a.mp4"));
        assert!(is_abs_like("d:/x"));
        assert!(!is_abs_like("outputs/report.html"));
        assert!(!is_abs_like("../escape.txt"));
    }

    #[tokio::test]
    async fn serve_extra_root_and_http_range() {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rsi-files-test-{}", std::process::id()));
        let ws = base.join("ws");
        let ext = base.join("ext");
        let out = base.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let payload: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let clip = ext.join("clip.mp4");
        std::fs::write(&clip, &payload).unwrap();
        std::fs::write(out.join("secret.txt"), b"nope").unwrap();

        let old_ws = std::env::var_os("WORKSPACE_ROOT");
        let old_ex = std::env::var_os("WORKSPACE_EXTRA_DIRS");
        let old_cfg = std::env::var_os("CONFIG_FILE");
        // 宿主机 CONFIG_FILE 可能指向真实实例配置，其中的 tools.extra_dirs（如 %TEMP%）会把
        // 本用例的 outside 目录一并授权成合法根，越界断言就被环境打穿。这里用用例自己的空配置
        // 覆盖 CONFIG_FILE，让「授权根」完全由本用例决定。
        let own_cfg = base.join("config.json");
        std::fs::write(&own_cfg, b"{\"tools\":{}}").unwrap();
        std::env::set_var("CONFIG_FILE", &own_cfg);
        std::env::set_var("WORKSPACE_ROOT", &ws);
        std::env::set_var("WORKSPACE_EXTRA_DIRS", serde_json::to_string(&vec![ext.to_string_lossy().replace('\\', "/")]).unwrap());

        async fn fetch_once(path: &str, range: Option<&str>) -> Vec<u8> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            serve_workspace_file(&mut server, path, "", range).await.unwrap();
            drop(server);
            let mut buf = Vec::new();
            client.read_to_end(&mut buf).await.unwrap();
            buf
        }

        let abs_rel = clip.to_string_lossy().replace('\\', "/");
        let resp_range = fetch_once(&abs_rel, Some("bytes=100-199")).await;
        let pos = resp_range.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&resp_range[..pos]).into_owned();
        assert!(head.starts_with("HTTP/1.1 206 Partial Content"), "{head}");
        assert!(head.to_ascii_lowercase().contains("content-type: video/mp4"), "{head}");
        assert!(head.to_ascii_lowercase().contains("content-range: bytes 100-199/1000"), "{head}");
        assert_eq!(&resp_range[pos + 4..], &payload[100..200]);

        let resp_full = fetch_once(&abs_rel, None).await;
        let pos = resp_full.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let body_full = &resp_full[pos + 4..];
        assert_eq!(body_full, &payload[..]);

        let outside_rel = out.join("secret.txt").to_string_lossy().replace('\\', "/");
        let resp_out = fetch_once(&outside_rel, None).await;
        assert!(String::from_utf8_lossy(&resp_out).starts_with("HTTP/1.1 400"), "outside must be rejected");

        match old_ws { Some(v) => std::env::set_var("WORKSPACE_ROOT", v), None => std::env::remove_var("WORKSPACE_ROOT") }
        match old_ex { Some(v) => std::env::set_var("WORKSPACE_EXTRA_DIRS", v), None => std::env::remove_var("WORKSPACE_EXTRA_DIRS") }
        match old_cfg { Some(v) => std::env::set_var("CONFIG_FILE", v), None => std::env::remove_var("CONFIG_FILE") }
        let _ = std::fs::remove_dir_all(&base);
    }
}
