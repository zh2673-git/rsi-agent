//! 子话题（旁聊 /side、分叉 fork）与扩展会话元数据登记。

use super::ext_util::{bot_prompt_extra, data_root, dispatch, err, now_ms, rand_hex, read_json, valid_session_id, write_json};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

static RUNNING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn running_set() -> &'static Mutex<HashSet<String>> {
    RUNNING.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn mark_running(session_id: &str, running: bool) {
    let mut set = running_set().lock().unwrap_or_else(|e| e.into_inner());
    if running {
        set.insert(session_id.to_string());
    } else {
        set.remove(session_id);
    }
}

pub fn is_running(session_id: &str) -> bool {
    running_set().lock().unwrap_or_else(|e| e.into_inner()).contains(session_id)
}

fn meta_file() -> PathBuf {
    data_root().join("session-meta.json")
}

fn read_map() -> HashMap<String, Value> {
    let v = read_json(&meta_file());
    v.get("sessions")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

fn write_map(map: &HashMap<String, Value>) -> Result<(), String> {
    let obj: Map<String, Value> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    write_json(&meta_file(), &json!({"sessions": obj}))
}

pub fn get_meta(session_id: &str) -> Value {
    if let Some(v) = read_map().get(session_id) {
        return v.clone();
    }
    json!({"id": session_id, "kind": "chat", "closed": false, "archived": false})
}

pub fn record_session(session_id: &str, patch: &Value) -> Value {
    let mut map = read_map();
    let mut entry = map.get(session_id).cloned().unwrap_or_else(|| {
        json!({"id": session_id, "kind": "chat", "closed": false, "archived": false, "created_at": now_ms()})
    });
    if let Some(obj) = patch.as_object() {
        for key in [
            "title", "kind", "parent", "bot_id", "context_brief", "closed", "archived", "pinned", "origin", "mode",
        ] {
            if let Some(v) = obj.get(key) {
                entry[key] = v.clone();
            }
        }
    }
    entry["updated_at"] = json!(now_ms());
    map.insert(session_id.to_string(), entry.clone());
    let _ = write_map(&map);
    entry
}

/// 每轮注入的 system_extra：Bot SOUL/MEMORY/skills + 旁聊父话题背景摘要。
pub fn session_extra(session_id: &str) -> Option<String> {
    let meta = get_meta(session_id);
    let mut parts = Vec::new();
    let bot_id_owned = meta
        .get("bot_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| super::bots::bot_id_for_session(session_id));
    if let Some(bot_id) = bot_id_owned.as_deref() {
        if let Some(bot_part) = bot_prompt_extra(bot_id) {
            parts.push(bot_part);
        }
    }
    if let Some(brief) = meta.get("context_brief").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("# 旁聊背景（来自父话题的上下文摘要，仅供背景参考）\n\n{brief}\n\n说明：这是一个拥有独立上下文窗口的旁聊子话题，讨论结论默认不回流主话题，除非用户显式要求。"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

pub async fn route(kernel: &Arc<Kernel>, method: &str, route: &str, query: &str, body: &[u8]) -> Option<(u16, Value)> {
    let _ = query;
    let k = kernel.clone();
    match (method, route) {
        ("GET", "/api/topics") | ("GET", "/api/topics/list") => {
            let map = read_map();
            let running: Vec<String> = running_set().lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
            Some((200, json!({"ok": true, "sessions": map, "running": running})))
        }
        ("POST", "/api/topics/fork") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let src = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_session_id(&src) {
                return Some((400, err("K400", "session_id 不合法")));
            }
            let dst = format!("fork-{}", rand_hex(5));
            let src_meta = get_meta(&src);
            let base_title = src_meta.get("title").and_then(Value::as_str).unwrap_or("对话");
            let title = req.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("分叉 · {}", base_title.chars().take(28).collect::<String>()));
            let mut payload = json!({"op": "fork", "session_id": dst, "from_session_id": src, "title": title});
            if let Some(mt) = req.get("max_user_turns").and_then(Value::as_u64).filter(|n| *n > 0) {
                payload["max_user_turns"] = json!(mt);
            }
            let resp = dispatch(&k, "memory", payload).await;
            if resp.get("ok") != Some(&json!(true)) {
                return Some((502, resp));
            }
            let meta = record_session(&dst, &json!({
                "title": title, "kind": "fork", "parent": src, "origin": src,
            }));
            Some((200, json!({"ok": true, "session_id": dst, "title": title, "meta": meta})))
        }
        ("POST", "/api/topics/side") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let src = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_session_id(&src) {
                return Some((400, err("K400", "session_id 不合法")));
            }
            let dst = format!("side-{}", rand_hex(5));
            let focus = req.get("message").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let title = req.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if focus.is_empty() {
                        "旁聊子话题".to_string()
                    } else {
                        format!("旁聊 · {}", focus.chars().take(24).collect::<String>())
                    }
                });
            // 从源会话最近工作集抽取背景摘要（确定性，无额外 LLM 调用开销）。
            let mem = dispatch(&k, "memory", json!({"op": "get", "session_id": src, "limit": 30})).await;
            let mut brief = String::new();
            if let Some(msgs) = mem.get("messages").and_then(Value::as_array) {
                for m in msgs {
                    let role = m.get("role").and_then(Value::as_str).unwrap_or("");
                    if role != "user" && role != "assistant" {
                        continue;
                    }
                    let text = m.get("content").and_then(Value::as_str).unwrap_or("").trim();
                    if text.is_empty() {
                        continue;
                    }
                    let snippet: String = text.chars().take(500).collect();
                    brief.push_str(&format!("{}：{}\n", if role == "user" { "用户" } else { "助手" }, snippet));
                }
            }
            if brief.len() > 4000 {
                brief = brief.chars().skip(brief.chars().count().saturating_sub(2200)).collect();
            }
            if !focus.is_empty() {
                brief.push_str(&format!("\n用户发起此旁聊时的焦点：{focus}"));
            }
            let meta = record_session(&dst, &json!({
                "title": title, "kind": "side", "parent": src, "origin": src, "context_brief": brief,
            }));
            Some((200, json!({"ok": true, "session_id": dst, "title": title, "meta": meta})))
        }
        ("POST", "/api/topics/update") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_session_id(&sid) {
                return Some((400, err("K400", "session_id 不合法")));
            }
            if let Some(t) = req.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                let _ = dispatch(&k, "memory", json!({"op": "rename", "session_id": sid, "title": t})).await;
            }
            let meta = record_session(&sid, &req);
            Some((200, json!({"ok": true, "meta": meta})))
        }
        ("POST", "/api/topics/delete") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_session_id(&sid) {
                return Some((400, err("K400", "session_id 不合法")));
            }
            let resp = dispatch(&k, "memory", json!({"op": "archive", "session_id": sid})).await;
            record_session(&sid, &json!({"archived": true, "closed": true}));
            Some((if resp.get("ok") == Some(&json!(true)) { 200 } else { 502 }, resp))
        }
        _ => None,
    }
}
