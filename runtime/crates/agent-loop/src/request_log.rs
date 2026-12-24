//! 请求快照日志：每次 LLM 调用向 `.rsi/requests/<safe_session>.jsonl` 追加一行摘要。
//!
//! 为什么需要：`chat.jsonl` + 压缩摘要重建不出「模型当时到底收到了什么」——动态 system
//! 每轮变化、压缩后原文只剩 digest、失败 attempt 不留痕（deepseek-harness 的事件溯源
//! 会话日志正是对照物）。这里用最小代价补上可核对性：
//! - 每行记录本次请求的 system 字符数/hash、前缀 hash（去掉末尾新增消息）、消息条数与
//!   角色分布、token 估算、工具清单 hash、最后一条用户消息预览、结果（ok/error 码）与耗时；
//! - 不落全文（体积可控），hash 用于回答「两次请求是不是同一份前缀」；
//! - 单文件超 8MB 轮转到 `.1`（保留上一份），不无限增长。

use super::config::workspace_root;
use super::contract::{MemoryMsg, ToolSpec};
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write;

/// 单会话请求日志上限字节（超过即轮转到 `.1`）。
const MAX_BYTES: u64 = 8 * 1024 * 1024;

fn hash_hex(s: &str) -> String {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    format!("{:016x}", h.finish())
}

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

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 追加一条请求快照。任何 IO 失败只 warn，不阻断主链。
pub(crate) fn record(
    session_id: &str,
    attempt: u32,
    messages: &[MemoryMsg],
    tools: Option<&[ToolSpec]>,
    outcome: &str,
    error_code: Option<&str>,
    elapsed_ms: u64,
    degraded: bool,
) {
    // system：取最后一条非空 system（与工作集规范化同口径）。
    let system = messages
        .iter()
        .rev()
        .find(|m| m.role == "system" && m.content.as_deref().map(|c| !c.trim().is_empty()).unwrap_or(false))
        .and_then(|m| m.content.as_deref())
        .unwrap_or("");
    let mut roles = serde_json::Map::new();
    for m in messages {
        let key = if m.role.is_empty() { "unknown" } else { m.role.as_str() };
        let n = roles.get(key).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        roles.insert(key.to_string(), json!(n));
    }
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.content.as_deref())
        .unwrap_or("");
    let last_user_preview: String = last_user.chars().take(120).collect();
    // P0 观测：prefix_hash = 去掉最后一条消息后的前缀 hash（下一轮请求若沿用同一前缀，
    // 该 hash 应保持一致——用于验证「缓存前缀稳定」是否真的生效）。
    let prefix_serialized = if messages.len() > 1 {
        serde_json::to_string(&messages[..messages.len() - 1]).unwrap_or_default()
    } else {
        String::new()
    };
    let (tools_count, tools_hash) = match tools {
        Some(list) if !list.is_empty() => {
            let serialized = serde_json::to_string(list).unwrap_or_default();
            (list.len(), hash_hex(&serialized))
        }
        _ => (0, hash_hex("")),
    };
    let entry = json!({
        "ts_ms": now_ms(),
        "session_id": session_id,
        "attempt": attempt,
        "degraded": degraded,
        "system_chars": system.chars().count(),
        "system_hash": hash_hex(system),
        "prefix_hash": hash_hex(&prefix_serialized),
        "messages_count": messages.len(),
        "roles": roles,
        "est_tokens": super::context::estimate_messages(messages),
        "tools_count": tools_count,
        "tools_hash": tools_hash,
        "last_user_preview": last_user_preview,
        "outcome": outcome,
        "error_code": error_code,
        "elapsed_ms": elapsed_ms,
    });
    let dir = workspace_root().join(".rsi").join("requests");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(target: crate::ID, "请求快照目录创建失败: {e}");
        return;
    }
    let path = dir.join(format!("{}.jsonl", safe_seg(session_id)));
    // 轮转：超过上限把当前文件挪到 `.1`（保留上一份，当前重新开始）。
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            let rotated = dir.join(format!("{}.jsonl.1", safe_seg(session_id)));
            let _ = std::fs::remove_file(&rotated);
            if let Err(e) = std::fs::rename(&path, &rotated) {
                tracing::warn!(target: crate::ID, "请求快照轮转失败: {e}");
            }
        }
    }
    let line = match serde_json::to_string(&entry) {
        Ok(s) => s,
        Err(_) => return,
    };
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(mut f) => {
            if let Err(e) = writeln!(f, "{line}") {
                tracing::warn!(target: crate::ID, "请求快照写入失败: {e}");
            }
        }
        Err(e) => tracing::warn!(target: crate::ID, "请求快照打开失败: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_writes_one_json_line_with_hashes_and_roles() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("rsi-reqlog-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let saved = std::env::var_os("WORKSPACE_ROOT");
        std::env::set_var("WORKSPACE_ROOT", &tmp);

        let msg = |role: &str, content: &str| MemoryMsg {
            role: role.into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
        };
        let msgs = vec![
            msg("system", "SYS"),
            msg("user", "你好，帮我看看"),
            msg("assistant", "好的"),
        ];
        record("sess:1", 0, &msgs, None, "ok", None, 12, false);
        let path = tmp.join(".rsi").join("requests").join("sess_1.jsonl");
        let text = std::fs::read_to_string(&path).expect("应写入请求快照");
        let v: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(v["system_chars"], json!(3));
        assert_eq!(v["messages_count"], json!(3));
        assert_eq!(v["roles"]["user"], json!(1));
        assert_eq!(v["outcome"], json!("ok"));
        assert!(v["system_hash"].as_str().unwrap().len() == 16);
        assert!(v["prefix_hash"].as_str().unwrap().len() == 16, "前缀 hash 必须记录");
        assert!(v["last_user_preview"].as_str().unwrap().contains("你好"));

        match saved {
            Some(v) => std::env::set_var("WORKSPACE_ROOT", v),
            None => std::env::remove_var("WORKSPACE_ROOT"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
