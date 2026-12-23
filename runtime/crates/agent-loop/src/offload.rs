//! 可寻址 offload：大工具结果完整落盘 + 回喂节选 + 路径标记。
//!
//! 背景：`tool_result_limit` 只做「截断丢弃」——旧工具结果被折叠成 400 字摘要后原文
//! 再也找不回来（deepagents 的虚拟文件系统式 offload 正是补这个洞）。
//!
//! 本模块的取舍：
//! - **落在真实工作区**（`.rsi/offload/<safe_session>/<safe_call_id>.txt`），不是虚拟 FS——
//!   现有 `read_file` 天然可读回（路径在工作区内，不触发越界闸），零新工具；
//! - **标记放在回喂文本开头**：`retrim_tool_results` / `truncate_chars` 都从尾部截断，
//!   标记在头部才不会被二次截断吃掉；`fold_old_tool_results` 取头部摘要时也自然带上；
//! - 落盘失败（无权限/磁盘满）→ 回退为纯截断并 warn，不阻断主链。

use super::config::workspace_root;
use super::tools_exec::truncate_chars;

/// 存盘标记前缀（context.rs 折叠摘要时据此识别并保留路径）。
pub(crate) const OFFLOAD_MARKER_PREFIX: &str = "[完整输出已存盘: ";

/// 路径段清洗：只留 `[A-Za-z0-9._-]`，去首尾点（防 `..`），空则占位。
fn safe_seg(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "x".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

/// 处理一次工具结果：超过 `threshold` 字符则完整落盘，返回带路径标记的节选。
///
/// `threshold == 0` 或未超阈值 → 与旧行为一致（只按 `feed_limit` 截断）。
pub(crate) fn offload_tool_result(
    session_id: &str,
    call_id: &str,
    tool: &str,
    full: &str,
    feed_limit: usize,
    threshold: usize,
) -> String {
    let total = full.chars().count();
    if threshold == 0 || total <= threshold {
        return truncate_chars(full, feed_limit);
    }
    let sess = safe_seg(session_id);
    let call = safe_seg(call_id);
    let rel = format!(".rsi/offload/{sess}/{call}.txt");
    let abs = workspace_root().join(".rsi").join("offload").join(&sess).join(format!("{call}.txt"));
    let saved = abs
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| std::fs::write(&abs, full.as_bytes()));
    match saved {
        Ok(()) => {
            let body = truncate_chars(full, feed_limit);
            format!(
                "{OFFLOAD_MARKER_PREFIX}{rel}（{total} 字符，工具 {tool}），需要完整内容时用 read_file 读回；以下为节选]\n{body}"
            )
        }
        Err(e) => {
            tracing::warn!(target: crate::ID, "工具结果 offload 落盘失败（回退纯截断）: {e}");
            truncate_chars(full, feed_limit)
        }
    }
}

/// 从已 offload 的工具结果文本里取存盘相对路径（无标记 → None）。
pub(crate) fn marker_path(content: &str) -> Option<&str> {
    let rest = content.strip_prefix(OFFLOAD_MARKER_PREFIX)?;
    rest.split('（').next().map(str::trim).filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_result_passthrough_without_marker() {
        let out = offload_tool_result("s1", "c1", "bash", "短结果", 8000, 8000);
        assert_eq!(out, "短结果");
        assert!(marker_path(&out).is_none());
    }

    #[test]
    fn large_result_is_spilled_and_marker_kept_at_head() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("rsi-offload-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let saved = std::env::var_os("WORKSPACE_ROOT");
        std::env::set_var("WORKSPACE_ROOT", &tmp);

        let full = "A".repeat(200);
        let out = offload_tool_result("sess/1", "call#2", "read_file", &full, 50, 100);
        assert!(out.starts_with(OFFLOAD_MARKER_PREFIX), "标记必须在头部: {out}");
        let rel = marker_path(&out).expect("应解析出存盘路径");
        assert!(rel.starts_with(".rsi/offload/"), "{rel}");
        let file = tmp.join(rel);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), full, "落盘必须是完整原文");
        // 标记在头部 → 再次按限额截断仍保留路径
        let again = truncate_chars(&out, 30);
        assert!(again.starts_with(OFFLOAD_MARKER_PREFIX));

        match saved {
            Some(v) => std::env::set_var("WORKSPACE_ROOT", v),
            None => std::env::remove_var("WORKSPACE_ROOT"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
