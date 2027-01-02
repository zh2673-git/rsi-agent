//! v0.2.17：调度台 ↔ 任务 agent 的**人话视图**（纯只读）。
//!
//! 两个端点：
//! - `GET /api/dispatch/transcript?task_id=&delivery_id=&after=&limit=` →
//!   交接单 / 回执正文（读 `.rsi/dispatch-transcript.jsonl`，由 `dispatch.rs` 在受理与收尾时追加）。
//! - `GET /api/dispatch/activity?task_id=&delivery_id=&limit=` →
//!   任务 agent **此刻在干嘛**：把 task_id 解析成 delivery → session_id，再到主 traces 目录 /
//!   `.instances/*/memory/traces/` 找该会话 trace，尾读派生当前轮次、最近工具调用、文件改动、
//!   最后活动时间；同时回传尾部原始事件供前端折叠查看。
//!
//! 纪律：**纯只读**——不写盘、不建目录、不改状态、不触发投递或唤醒。

use super::super::{bad_request, json_resp};
use super::trace::{read_tail_items, resolve_trace_path};
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::net::TcpStream;

const TRANSCRIPT_LIMIT_DEFAULT: usize = 200;
const TRANSCRIPT_LIMIT_MAX: usize = 1000;
const ACTIVITY_LIMIT_DEFAULT: usize = 40;
const ACTIVITY_LIMIT_MAX: usize = 300;
/// 活动判定阈值（与 dispatch.rs::stale_ms 缺省 30s 同口径）。
const STALE_MS: u64 = 30_000;
/// 派生摘要时尾读的最大事件数（只读尾部，不整文件载入）。
const ACTIVITY_SCAN: usize = 400;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 数据根：与 `dispatch.rs::persist_delivery` / `append_transcript` 同一口径（WORKSPACE_ROOT）。
fn rsi_root() -> PathBuf {
    match std::env::var("WORKSPACE_ROOT") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => std::env::current_dir().unwrap_or_default(),
    }
}

/// 极简 URL 解码（与 trace.rs 同款：%XX 与 +）。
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

fn qmap(query: &str) -> std::collections::HashMap<String, String> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            Some((k.to_string(), url_decode(v)))
        })
        .collect()
}

fn param(q: &std::collections::HashMap<String, String>, key: &str) -> String {
    q.get(key).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn parse_limit(q: &std::collections::HashMap<String, String>, default: usize, max: usize) -> usize {
    q.get("limit")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(max))
        .unwrap_or(default)
}

/// 读人话交接账（`.rsi/dispatch-transcript.jsonl`）；坏行/空行跳过。
fn read_transcript_lines() -> Vec<Value> {
    let path = rsi_root().join(".rsi").join("dispatch-transcript.jsonl");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() {
                None
            } else {
                serde_json::from_str::<Value>(l).ok()
            }
        })
        .collect()
}

fn entry_matches(v: &Value, task_id: &str, delivery_id: &str) -> bool {
    if !task_id.is_empty() && v.get("task_id").and_then(Value::as_str) != Some(task_id) {
        return false;
    }
    if !delivery_id.is_empty()
        && v.get("delivery_id").and_then(Value::as_str) != Some(delivery_id)
    {
        return false;
    }
    true
}

/// GET /api/dispatch/transcript?task_id=&delivery_id=&after=&limit=
pub(crate) async fn get_dispatch_transcript(
    stream: &mut TcpStream,
    query: &str,
) -> anyhow::Result<()> {
    let q = qmap(query);
    let task_id = param(&q, "task_id");
    let delivery_id = param(&q, "delivery_id");
    if task_id.is_empty() && delivery_id.is_empty() {
        return json_resp(
            stream,
            400,
            bad_request(
                "缺 task_id 或 delivery_id（用法：GET /api/dispatch/transcript?task_id=T-... 或 ?delivery_id=dlv-...）",
                Some("task_id"),
            ),
        )
        .await;
    }
    let after = q
        .get("after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let limit = parse_limit(&q, TRANSCRIPT_LIMIT_DEFAULT, TRANSCRIPT_LIMIT_MAX);
    let mut items: Vec<Value> = read_transcript_lines()
        .into_iter()
        .filter(|v| entry_matches(v, &task_id, &delivery_id))
        .filter(|v| {
            after == 0 || v.get("ts").and_then(Value::as_u64).unwrap_or(0) > after
        })
        .collect();
    let total = items.len();
    if total > limit {
        items = items.split_off(total - limit);
    }
    json_resp(
        stream,
        200,
        json!({
            "ok": true,
            "task_id": task_id,
            "delivery_id": delivery_id,
            "total": total,
            "count": items.len(),
            "items": items,
        }),
    )
    .await
}

/// 找这一单的派发记录：① 内存登记表（最新、带实时状态）② 终态账 jsonl（取最后一条匹配）。
fn find_delivery(task_id: &str, delivery_id: &str) -> Option<Value> {
    let hit = |v: &Value| -> bool {
        let did_ok = delivery_id.is_empty()
            || v.get("delivery_id").and_then(Value::as_str) == Some(delivery_id);
        let tid_ok =
            task_id.is_empty() || v.get("task_id").and_then(Value::as_str) == Some(task_id);
        did_ok && tid_ok
    };
    if let Some(v) = crate::dispatch::snapshot(None, 500)
        .into_iter()
        .find(|v| hit(v))
    {
        return Some(v);
    }
    let path = rsi_root().join(".rsi").join("dispatch-deliveries.jsonl");
    let mut from_file: Option<Value> = None;
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines().rev() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                if hit(&v) {
                    from_file = Some(v);
                    break;
                }
            }
        }
    }
    // 同一 task 可能派过多批：终态账里只有已收尾的旧批；在办批还没落终态账，
    // 只有交接账里有 handoff。按时间取更新的一份，否则会拿旧批的会话去读 trace。
    let handoff = handoff_delivery(task_id, delivery_id);
    match (from_file, handoff) {
        (Some(f), Some(h)) => {
            let fts = f.get("created_ms").and_then(Value::as_u64).unwrap_or(0);
            let hts = h.get("created_ms").and_then(Value::as_u64).unwrap_or(0);
            if hts > fts {
                Some(h)
            } else {
                Some(f)
            }
        }
        (Some(f), None) => Some(f),
        (None, Some(h)) => Some(h),
        (None, None) => None,
    }
}

/// 兜底：登记表/终态账都没有时，从人话交接账的 handoff 条目反推会话与工作区
/// （进程重启后内存登记表清空，但交接单仍在盘上）。
fn handoff_delivery(task_id: &str, delivery_id: &str) -> Option<Value> {
    let lines = read_transcript_lines();
    for v in lines.iter().rev() {
        if v.get("kind").and_then(Value::as_str) != Some("handoff") {
            continue;
        }
        if !entry_matches(v, task_id, delivery_id) {
            continue;
        }
        return Some(json!({
            "delivery_id": v.get("delivery_id").cloned().unwrap_or(Value::Null),
            "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
            "agent": v.get("to").cloned().unwrap_or(Value::Null),
            "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
            "workspace": v.get("workspace").cloned().unwrap_or(Value::Null),
            "status": "unknown",
            "created_ms": v.get("ts").cloned().unwrap_or(Value::Null),
        }));
    }
    None
}

fn tool_brief(name: &str, args: Option<&Value>) -> String {
    let Some(a) = args else {
        return String::new();
    };
    let pick = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
    let raw = match name {
        "bash" => pick("command").to_string(),
        "read_file" | "write_file" | "edit_file" => {
            let p = pick("path");
            let off = a.get("offset").and_then(Value::as_u64);
            let lim = a.get("limit").and_then(Value::as_u64);
            match (off, lim) {
                (Some(o), Some(l)) => format!("{p} (offset {o}, limit {l})"),
                _ => p.to_string(),
            }
        }
        "grep" | "glob" => {
            let p = pick("pattern");
            let s = pick("path");
            if s.is_empty() {
                p.to_string()
            } else {
                format!("{p} @ {s}")
            }
        }
        _ => a.to_string(),
    };
    raw.replace(['\r', '\n'], " ").chars().take(160).collect()
}

/// 全量累计计数（P1 观测修复）：`summarize_activity` 只看尾部窗口（ACTIVITY_SCAN=400），
/// 长会话会把工具调用/压缩/文件改动次数严重低估（实测 b8：916→196、37→7~9）。
/// 这里流式扫一遍整文件，只做子串匹配（不反序列化），返回
/// `(tool_calls, file_changes, compactions)`。文件不存在/读失败 → 全 0（调用方保留尾读值）。
fn scan_trace_totals(path: &std::path::Path) -> (u64, u64, u64) {
    use std::io::{BufRead, BufReader};
    let Ok(f) = std::fs::File::open(path) else {
        return (0, 0, 0);
    };
    let (mut tc, mut fc, mut cp) = (0u64, 0u64, 0u64);
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        // trace 行由 serde_json::to_string / JSON.stringify 写出（紧凑无空格）；兼容带空格形态。
        if line.contains("\"type\":\"tool_call\"") || line.contains("\"type\": \"tool_call\"") {
            tc += 1;
        } else if line.contains("\"type\":\"file_change\"") || line.contains("\"type\": \"file_change\"") {
            fc += 1;
        } else if line.contains("\"type\":\"compaction\"") || line.contains("\"type\": \"compaction\"") {
            cp += 1;
        }
    }
    (tc, fc, cp)
}

/// 把一段 trace 尾部事件压成「在干嘛」摘要（纯函数，便于单测）。
fn summarize_activity(items: &[Value], now: u64) -> Value {
    let mut round = 0u64;
    let mut tool_calls = 0u64;
    let mut file_changes = 0u64;
    let mut compactions = 0u64;
    let mut last_ts = 0u64;
    let mut last_tool: Option<Value> = None;
    let mut recent: Vec<Value> = Vec::new();
    for ev in items {
        let kind = ev
            .get("kind")
            .or_else(|| ev.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let ts = ev.get("ts").and_then(Value::as_u64).unwrap_or(0);
        if ts > last_ts {
            last_ts = ts;
        }
        if let Some(r) = ev.get("round").and_then(Value::as_u64) {
            if r > round {
                round = r;
            }
        }
        match kind {
            "tool_call" => {
                tool_calls += 1;
                let name = ev
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let brief = tool_brief(&name, ev.get("args"));
                last_tool = Some(json!({
                    "ts": ts,
                    "name": name,
                    "brief": brief,
                    "round": ev.get("round").cloned().unwrap_or(Value::Null),
                }));
                recent.push(json!({"ts": ts, "kind": "tool", "name": name, "text": brief}));
            }
            "file_change" => {
                file_changes += 1;
                let path = ev
                    .get("path")
                    .and_then(Value::as_str)
                    .or_else(|| ev.get("file").and_then(Value::as_str))
                    .unwrap_or("?");
                recent.push(json!({"ts": ts, "kind": "file", "text": path}));
            }
            "compaction" => {
                compactions += 1;
                recent.push(json!({"ts": ts, "kind": "compaction", "text": "上下文压缩"}));
            }
            "user" => {
                let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                let brief: String = text.chars().take(120).collect();
                recent.push(json!({"ts": ts, "kind": "user", "text": brief}));
            }
            _ => {}
        }
    }
    let total = recent.len();
    if total > 12 {
        recent = recent.split_off(total - 12);
    }
    json!({
        "round": round,
        "tool_calls": tool_calls,
        "file_changes": file_changes,
        "compactions": compactions,
        "last_event_ts": last_ts,
        "idle_ms": if last_ts > 0 { now.saturating_sub(last_ts) } else { 0 },
        "last_tool": last_tool,
        "recent": recent,
    })
}

/// GET /api/dispatch/activity?task_id=&delivery_id=&limit=
pub(crate) async fn get_dispatch_activity(
    stream: &mut TcpStream,
    query: &str,
) -> anyhow::Result<()> {
    let q = qmap(query);
    let task_id = param(&q, "task_id");
    let delivery_id = param(&q, "delivery_id");
    if task_id.is_empty() && delivery_id.is_empty() {
        return json_resp(
            stream,
            400,
            bad_request(
                "缺 task_id 或 delivery_id（用法：GET /api/dispatch/activity?task_id=T-...）",
                Some("task_id"),
            ),
        )
        .await;
    }
    let limit = parse_limit(&q, ACTIVITY_LIMIT_DEFAULT, ACTIVITY_LIMIT_MAX);
    let now = now_ms();
    let Some(dv) = find_delivery(&task_id, &delivery_id) else {
        return json_resp(
            stream,
            200,
            json!({
                "ok": true,
                "found": false,
                "task_id": task_id,
                "delivery_id": delivery_id,
                "note": "未找到派发记录（内存登记表与 .rsi/dispatch-deliveries.jsonl 都没有）",
                "items": [],
            }),
        )
        .await;
    };
    let session_id = dv
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let status = dv
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let open = matches!(status.as_str(), "pending" | "running" | "unknown");
    let elapsed_ms = dv.get("elapsed_ms").and_then(Value::as_u64).unwrap_or_else(|| {
        let started = dv.get("started_ms").and_then(Value::as_u64).unwrap_or(0);
        let created = dv.get("created_ms").and_then(Value::as_u64).unwrap_or(0);
        let base = if started > 0 { started } else { created };
        let end = if open {
            now
        } else {
            dv.get("finished_ms")
                .and_then(Value::as_u64)
                .unwrap_or(now)
        };
        if base > 0 {
            end.saturating_sub(base)
        } else {
            0
        }
    });
    let ui_state = dv
        .get("ui_state")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| match status.as_str() {
            "pending" => "queued".to_string(),
            "running" => "active".to_string(),
            other => other.to_string(),
        });
    let trace_path = if session_id.is_empty() {
        None
    } else {
        resolve_trace_path(&session_id)
    };
    let scan_limit = ACTIVITY_SCAN.max(limit);
    let all = match &trace_path {
        Some(p) => read_tail_items(p, scan_limit),
        None => Vec::new(),
    };
    let mut summary = summarize_activity(&all, now);
    // P1 观测修复：累计计数（tool_calls / file_changes / compactions）改为全文件扫描，
    // 最近事件（recent / last_tool）仍取尾读窗口。
    if let Some(p) = &trace_path {
        let (tc, fc, cp) = scan_trace_totals(p);
        summary["tool_calls"] = json!(tc);
        summary["file_changes"] = json!(fc);
        summary["compactions"] = json!(cp);
    }
    let last_ts = summary
        .get("last_event_ts")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let stale = dv
        .get("stale")
        .and_then(Value::as_bool)
        .unwrap_or(open && last_ts > 0 && now.saturating_sub(last_ts) > STALE_MS);
    let total = all.len();
    let items: Vec<Value> = if total > limit {
        all[total - limit..].to_vec()
    } else {
        all
    };
    // P0-6：只加「卡上看得见 kind」这一个派生位；计数逻辑（tool_calls/file_changes/
    // compactions）一字不动，file_changes 原样透传。
    let agent_kind = dv
        .get("agent")
        .and_then(Value::as_str)
        .map(|a| if a.starts_with("ext:") { "external" } else { "local" })
        .unwrap_or("local");
    json_resp(
        stream,
        200,
        json!({
            "ok": true,
            "found": true,
            "kind": agent_kind,
            "file_changes": summary.get("file_changes").cloned().unwrap_or(json!(0)),
            "task_id": dv.get("task_id").cloned().unwrap_or(json!(task_id)),
            "delivery_id": dv.get("delivery_id").cloned().unwrap_or(json!(delivery_id)),
            "agent": dv.get("agent").cloned().unwrap_or(Value::Null),
            "session_id": session_id,
            "workspace": dv.get("workspace").cloned().unwrap_or(Value::Null),
            "status": status,
            "ui_state": ui_state,
            "elapsed_ms": elapsed_ms,
            "stale": stale,
            "trace_found": trace_path.is_some(),
            "trace": trace_path.map(|p| p.display().to_string()),
            "activity": summary,
            "count": items.len(),
            "items": items,
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 摘要：轮次取最大 round、工具/文件/压缩分别计数、last_tool 取最后一条 tool_call、
    /// recent 只留最近 12 条、idle_ms 按最后活动时间算。
    #[test]
    fn summarize_activity_derives_round_and_last_tool() {
        let items = vec![
            json!({"kind": "user", "ts": 1000, "text": "开始"}),
            json!({"kind": "tool_call", "ts": 2000, "round": 1, "name": "read_file",
                   "args": {"path": "a.py", "offset": 1, "limit": 50}}),
            json!({"kind": "tool_result", "ts": 2100, "round": 1, "name": "read_file"}),
            json!({"kind": "file_change", "ts": 2500, "path": "b.py"}),
            json!({"kind": "tool_call", "ts": 3000, "round": 3, "name": "bash",
                   "args": {"command": "cargo test"}}),
            json!({"kind": "compaction", "ts": 3100}),
        ];
        let s = summarize_activity(&items, 4000);
        assert_eq!(s["round"], 3);
        assert_eq!(s["tool_calls"], 2);
        assert_eq!(s["file_changes"], 1);
        assert_eq!(s["compactions"], 1);
        assert_eq!(s["last_event_ts"], 3100);
        assert_eq!(s["idle_ms"], 900);
        assert_eq!(s["last_tool"]["name"], "bash");
        assert_eq!(s["last_tool"]["brief"], "cargo test");
        assert_eq!(s["recent"].as_array().unwrap().len(), 5);
        assert!(summarize_activity(&[], 5000)["last_tool"].is_null());
    }

    /// P1：全量扫描计数——尾读窗口之外的 tool_call / compaction / file_change 也要计入。
    #[test]
    fn scan_trace_totals_counts_full_file() {
        let p = std::env::temp_dir().join(format!("rsi-activity-scan-{}.jsonl", std::process::id()));
        let body = [
            r#"{"type":"tool_call","round":1,"name":"read_file"}"#,
            r#"{"type":"tool_result","round":1,"name":"read_file"}"#,
            r#"{"type":"compaction","gate":"token"}"#,
            r#"{"type":"tool_call","round":2,"name":"write_file"}"#,
            r#"{"type":"file_change","path":"a.py"}"#,
            r#"{"type":"tool_call","round":3,"name":"grep"}"#,
        ]
        .join("\n");
        std::fs::write(&p, body).unwrap();
        let (tc, fc, cp) = scan_trace_totals(&p);
        let _ = std::fs::remove_file(&p);
        assert_eq!((tc, fc, cp), (3, 1, 1), "应统计全文件而非尾部窗口");
        assert_eq!(
            scan_trace_totals(std::path::Path::new("Z:/definitely-missing-trace.jsonl")),
            (0, 0, 0)
        );
    }

    /// 缺 task_id 与 delivery_id → K400；否则按两者过滤交接账条目。
    #[test]
    fn transcript_filter_matches_task_or_delivery() {
        let a = json!({"task_id": "T-20261220-23", "delivery_id": "dlv-1", "kind": "handoff"});
        let b = json!({"task_id": null, "delivery_id": "dlv-2", "kind": "receipt"});
        assert!(entry_matches(&a, "T-20261220-23", ""));
        assert!(!entry_matches(&a, "T-20261220-24", ""));
        assert!(entry_matches(&a, "", "dlv-1"));
        assert!(entry_matches(&b, "", "dlv-2"));
        assert!(!entry_matches(&b, "T-20261220-23", ""));
    }
}
