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

/// v0.2.17：解析会话 trace 的真实路径——先主 traces 目录，再扫
/// `.instances/<实例>/memory/traces/`（多实例）。
///
/// 为什么必须扫实例目录（黑盒根因之一）：任务 agent 跑在**独立实例**里，它的 trace 落在
/// 实例自己的 `memory/traces/<session>.jsonl`；旧实现只查主目录，于是「对接会话」的流水
/// 永远返回空——不是没跑，是读错了地方。多实例同名会话取 mtime 最新的那一份。
/// `RSI_INSTANCES_ROOT` 可显式指定实例根（测试 / 非标准部署用）。
pub(super) fn resolve_trace_path(session: &str) -> Option<PathBuf> {
    let fname = format!("{session}.jsonl");
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(v) = std::env::var("RSI_INSTANCES_ROOT") {
        let v = v.trim();
        if !v.is_empty() {
            roots.push(PathBuf::from(v));
        }
    }
    roots.push(crate::instances::instances_root());
    // 候选：主 traces 目录 + 各实例 traces 目录。**不能主目录优先**：派发回执经
    // memory trace.append 写进主目录时会建出一个只有 1 条 dispatch_receipt 的 stub，
    // 而任务真正跑出来的 trace 在实例目录里（实测 365B vs 1.1MB）；主目录优先会
    // 永远读到 stub、看不到任务 agent 在干嘛。按「文件更大优先，其次更新优先」选。
    let mut cands: Vec<PathBuf> = Vec::new();
    let main = traces_dir().join(&fname);
    if main.is_file() {
        cands.push(main);
    }
    for root in roots {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for ent in rd.flatten() {
            let p = ent.path().join("memory").join("traces").join(&fname);
            if p.is_file() {
                cands.push(p);
            }
        }
    }
    cands.into_iter().max_by_key(|p| {
        let md = std::fs::metadata(p).ok();
        let size = md.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = md
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        (size, mtime)
    })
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

/// 单行事件解析：坏行/空行 → None；透传全部字段并补 `kind`（= 原始 `type`）。
fn parse_event_line(line: &str) -> Option<Value> {
    let l = line.trim();
    if l.is_empty() {
        return None;
    }
    let mut ev: Value = serde_json::from_str(l).ok()?;
    if let Some(obj) = ev.as_object_mut() {
        if !obj.contains_key("kind") {
            let kind = obj.get("type").cloned().unwrap_or(Value::Null);
            obj.insert("kind".to_string(), kind);
        }
    }
    Some(ev)
}

/// 从 jsonl 正文取**最后 `limit` 条**事件，保持时间正序（行序即时间序）。
///
/// 每条 item 透传原始事件的**全部字段**（不裁剪成只剩类型——UI 要正文、工具名、耗时），
/// 并补一个 `kind`（= 原始 `type`），让前端统一按 `kind` 渲染而不必知道落盘键叫 `type`。
/// 坏行跳过而不是整体失败：trace 尾部可能正被另一个进程追加写入，半行是常态。
#[cfg(test)]
fn tail_items(text: &str, limit: usize) -> Vec<Value> {
    let mut items: Vec<Value> = text.lines().filter_map(parse_event_line).collect();
    let total = items.len();
    if total > limit {
        items = items.split_off(total - limit);
    }
    items
}

/// 只读文件尾部取最后 `limit` 条有效事件（时间正序），不整文件载入。
///
/// 为什么不再 `read_to_string` 整份 trace（实测依据）：main.jsonl 已 144MB / 7.1 万条，
/// 每次打开黑盒（或前端刷新）都整文件读入 + 逐行 JSON.parse，实测约 0.6s 阻塞宿主工作
/// 线程且随文件线性增长；而 UI 只要最后 N 条（limit ≤ 2000）。从文件尾按 64KB 起倍增
/// 读窗口，够 limit 条就停——复杂度 O(limit × 行长)，与 trace 总大小无关。
/// 窗口未到文件头时首行可能是被切断的半行：丢弃到第一个换行之后；末行半行按坏行跳过。
pub(super) fn read_tail_items(path: &std::path::Path, limit: usize) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 || limit == 0 {
        return Vec::new();
    }
    let mut window: u64 = 64 * 1024;
    loop {
        let start = len.saturating_sub(window);
        let mut buf = vec![0u8; (len - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&buf);
        let body = if start == 0 {
            text.as_ref()
        } else {
            match text.find('\n') {
                Some(i) => &text[i + 1..],
                None => {
                    if window >= len {
                        return Vec::new();
                    }
                    window = window.saturating_mul(2).min(len);
                    continue;
                }
            }
        };
        let mut items: Vec<Value> = body.lines().filter_map(parse_event_line).collect();
        let total = items.len();
        if total > limit {
            return items.split_off(total - limit);
        }
        if start == 0 {
            return items;
        }
        window = window.saturating_mul(2).min(len);
    }
}

/// GET /api/trace?session=<key>&limit=<n>：只读该会话的事件流水尾部。
pub(crate) async fn get_trace(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let (session, limit) = match parse_trace_query(query) {
        Ok(v) => v,
        Err(payload) => return json_resp(stream, 400, payload).await,
    };
    // v0.2.17：主目录找不到时扫 `.instances/*/memory/traces/`（任务 agent 在独立实例里）。
    // 读不到（文件不存在 / 无权限）一律按「没有流水」处理：200 + 空列表。
    // 提速：只读尾部字节（旧实现 read_to_string 整份 trace，144MB 约 0.6s/次）。
    let items = match resolve_trace_path(&session) {
        Some(path) => read_tail_items(&path, limit),
        None => Vec::new(),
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

    /// 尾部读取与整文件 tail_items 结果一致（含窗口跨多块、末行半行、缺失文件）。
    #[test]
    fn read_tail_items_matches_full_scan_across_windows() {
        let dir = std::env::temp_dir().join(format!("rsi-trace-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("big.jsonl");
        let mut text = String::new();
        for i in 0..3000 {
            text.push_str(&format!(
                "{{\"type\":\"tool_result\",\"ts\":{i},\"text\":\"{}\"}}\n",
                "x".repeat(200)
            ));
        }
        // 末行半行（并发追加的瞬时态）应被跳过
        text.push_str("{\"type\":\"assistant\",\"ts\":9999");
        std::fs::write(&path, &text).expect("write");

        let got = read_tail_items(&path, 200);
        let want = tail_items(&text, 200);
        assert_eq!(got.len(), 200, "limit=200 必须回 200 条");
        assert_eq!(got, want, "尾部读取必须与整文件扫描逐字段一致");
        assert_eq!(got[0]["ts"], 2800, "取尾部：首条应为 ts=2800");
        assert_eq!(got[199]["ts"], 2999, "时间正序：末条 ts=2999");
        assert_eq!(got[199]["kind"], "tool_result");

        // limit 大于总条数：全给；缺失文件 → 空（不 panic）
        assert_eq!(read_tail_items(&path, 5000).len(), 3000);
        assert!(read_tail_items(&dir.join("missing.jsonl"), 10).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
