//! 会话执行流水（trace）**只读**端点：`GET /api/trace?session=<key>&limit=<n>`。
//!
//! 为什么需要它（P1-B③，任务执行可视化 v3「打开黑盒」的数据面）：此前想按会话翻尾部
//! N 条原始流水没有任何只读出口——`/api/events` 是 SSE 增量重放（要 `after` 游标、
//! 连着长连接），`/api/board/link` 只回 `user` 事件里带 refs 的轮次。前端要展示
//! 「这个会话到底跑了哪些事件」，只能自己读盘，而 trace 在 `MEMORY_DATA_DIR` 下、
//! 可能上百 MB，浏览器也够不着。
//!
//! 纪律：**纯只读**。本模块没有一处写盘 / 建目录 / 改状态 / 触发唤醒或投递——
//! 不碰 board、不碰 dispatch、不 append 任何事件。
//! 语义三条：
//! 1. `session` 缺参（或名字不合法）→ 400 + 说明（K400，与 `/api/board/link` 同口径）；
//! 2. 会话不存在 / 流水文件不存在 → **200 + `count:0, items:[]`**，不是 500、也不补建空文件
//!    （纯 memory 会话、刚建的会话本来就还没落盘，那是正常态）；
//! 3. 返回**最后** `limit` 条，时间正序（trace 是追加写，行序即时间序）。

use super::super::{bad_request, json_resp};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::net::TcpStream;

/// `limit` 缺省 200（够看一屏）；上限 2000（防一次把几十 MB 的 trace 拉进内存/响应体）。
pub(super) const TRACE_LIMIT_DEFAULT: usize = 200;
pub(super) const TRACE_LIMIT_MAX: usize = 2000;

/// 流水目录：`MEMORY_DATA_DIR/traces`，缺省 `<workspace>/runtime/plugins/memory/data/traces`。
/// 与 `board.rs::get_board_link` **同一判定口径**（改一处必须同改，否则 UI 两个端点看到
/// 两份不同的流水——「同一事实两处口径」的漂移是本仓库最常见的一类怪症）。
fn traces_dir() -> PathBuf {
    match std::env::var("MEMORY_DATA_DIR") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()).join("traces"),
        _ => PathBuf::from(crate::config::workspace_root())
            .join("runtime")
            .join("plugins")
            .join("memory")
            .join("data")
            .join("traces"),
    }
}

/// 解析 query：`session`（必填）+ `limit`（可选；非法值/0 回落默认，不 panic）。
/// `Err(payload)` = 确定性 K400（缺参或 session 名不合法），调用方直接回 400。
fn parse_trace_query(query: &str) -> Result<(String, usize), Value> {
    let q: std::collections::HashMap<String, String> = query
        .split('&')
        .filter(|s| !s.is_empty())
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            Some((k.to_string(), url_decode(v)))
        })
        .collect();
    let session = q.get("session").cloned().unwrap_or_default().trim().to_string();
    if session.is_empty() {
        return Err(bad_request(
            "缺 session 参数（用法：GET /api/trace?session=<会话名>&limit=<n>）",
            Some("session"),
        ));
    }
    // session 会被拼进文件名：只允许字母/数字/连字符/下划线/#（与 `/api/board/link`
    // 同一份白名单），防路径穿越。
    if session.len() > 64
        || !session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '#'))
    {
        return Err(bad_request(
            "session 名不合法（只允许字母/数字/-/_/#，≤64 字符）",
            Some("session"),
        ));
    }
    // 非法 limit（非数字 / 0 / 负数）→ 回落默认值；过大 → 夹到上限。绝不 panic、绝不 400
    // ——limit 是翻页参数，用户手改 URL 打错一个字符不该让接口整个不可用。
    let limit = q
        .get("limit")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(TRACE_LIMIT_MAX))
        .unwrap_or(TRACE_LIMIT_DEFAULT);
    Ok((session, limit))
}

/// 从 jsonl 正文取**最后 `limit` 条**事件，保持时间正序（行序即时间序）。
///
/// 每条 item 透传原始事件的**全部字段**（不裁剪成只剩类型——UI 要正文、工具名、耗时），
/// 并补一个 `kind`（= 原始 `type`），让前端统一按 `kind` 渲染而不必知道落盘键叫 `type`。
/// 坏行跳过而不是整体失败：trace 尾部可能正被另一个进程追加写入，半行是常态。
fn tail_items(text: &str, limit: usize) -> Vec<Value> {
    let mut items: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .map(|mut ev| {
            if let Some(obj) = ev.as_object_mut() {
                if !obj.contains_key("kind") {
                    let kind = obj.get("type").cloned().unwrap_or(Value::Null);
                    obj.insert("kind".to_string(), kind);
                }
            }
            ev
        })
        .collect();
    let total = items.len();
    if total > limit {
        items = items.split_off(total - limit);
    }
    items
}

/// GET /api/trace?session=<key>&limit=<n>：只读该会话的事件流水尾部。
pub(crate) async fn get_trace(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let (session, limit) = match parse_trace_query(query) {
        Ok(v) => v,
        Err(payload) => return json_resp(stream, 400, payload).await,
    };
    let path = traces_dir().join(format!("{session}.jsonl"));
    // 读不到（文件不存在 / 无权限 / 非 UTF-8）一律按「没有流水」处理：200 + 空列表。
    let items = match std::fs::read_to_string(&path) {
        Ok(text) => tail_items(&text, limit),
        Err(_) => Vec::new(),
    };
    json_resp(
        stream,
        200,
        json!({
            "ok": true,
            "session": session,
            "limit": limit,
            "count": items.len(),
            "items": items,
        }),
    )
    .await
}

/// 极简 URL 解码（只处理 %XX 与 +；session/limit 形状受限，不需要完整实现）。
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解析层：`limit` 截断**取尾部** N 条，且保持时间正序、字段透传 + 补 kind。
    /// 为什么盯「尾部」而不是「头部」：UI 打开黑盒时关心的是最近发生了什么；
    /// 取成头部会在长会话里永远只看得到第一轮，是个静默错。
    #[test]
    fn tail_items_keeps_last_n_in_ascending_order() {
        let text = concat!(
            r#"{"type":"user","ts":1,"text":"第一条"}"#,
            "\n",
            r#"{"type":"tool_call","ts":2,"name":"bash","args":{"command":"x"}}"#,
            "\n",
            r#"{"type":"assistant","ts":3,"text":"最后一条"}"#,
            "\n"
        );
        let items = tail_items(text, 2);
        assert_eq!(items.len(), 2, "limit=2 必须只回 2 条");
        assert_eq!(items[0]["ts"], 2, "取尾部：第一条应是 ts=2 而不是 ts=1");
        assert_eq!(items[1]["ts"], 3, "时间正序：末条是 ts=3");
        // 透传：原始字段一个不少，且补出 kind（= 原始 type）
        assert_eq!(items[0]["kind"], "tool_call");
        assert_eq!(items[0]["name"], "bash");
        assert_eq!(items[0]["args"]["command"], "x");
        assert_eq!(items[1]["kind"], "assistant");
        assert_eq!(items[1]["text"], "最后一条");
        // limit 大于总条数：全给，不 panic
        assert_eq!(tail_items(text, 200).len(), 3);
        // 坏行跳过（半行/空行），不影响其余事件
        let messy = format!("{text}{}", "{\"type\":\"user\",\"ts\":4");
        assert_eq!(tail_items(&messy, 200).len(), 3);
        assert!(tail_items("", 200).is_empty());
    }

    /// 缺 `session` → K400（不是 500、不是空列表）；顺带钉住 limit 的回落语义。
    #[test]
    fn missing_session_is_k400_and_bad_limit_falls_back() {
        let err = parse_trace_query("limit=5").expect_err("缺 session 必须报错");
        assert_eq!(err["ok"], false);
        assert_eq!(err["error"]["code"], "K400");
        assert_eq!(err["error"]["field"], "session");
        // session 名穿越/非法同样 400
        assert!(parse_trace_query("session=../evil").is_err());
        assert!(parse_trace_query("session=").is_err());

        // 合法 session：limit 缺省 200、非法值回落 200、超上限夹到 2000
        let (s, l) = parse_trace_query("session=main").expect("ok");
        assert_eq!((s.as_str(), l), ("main", TRACE_LIMIT_DEFAULT));
        assert_eq!(parse_trace_query("session=main&limit=abc").unwrap().1, TRACE_LIMIT_DEFAULT);
        assert_eq!(parse_trace_query("session=main&limit=0").unwrap().1, TRACE_LIMIT_DEFAULT);
        assert_eq!(parse_trace_query("session=main&limit=-3").unwrap().1, TRACE_LIMIT_DEFAULT);
        assert_eq!(parse_trace_query("session=main&limit=99999").unwrap().1, TRACE_LIMIT_MAX);
        assert_eq!(parse_trace_query("session=main&limit=7").unwrap().1, 7);
        // session 名允许的字符集（群会话带 # 前缀）
        assert_eq!(parse_trace_query("session=%23to-fake-worker").unwrap().0, "#to-fake-worker");
    }
}
