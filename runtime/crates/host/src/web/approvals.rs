//! 统一审批 / Needs You 中心：桌面与手机端共用同一来源。

use super::chat_core;
use super::ext_util::{err, now_ms, rand_hex};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::oneshot;

struct Entry {
    view: Value,
    session_id: String,
    kind: String,
    tx: Option<oneshot::Sender<String>>,
}

#[derive(Default)]
struct State {
    items: Vec<Entry>, // 新项 push 尾部；展示时倒序
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn make_view(id: &str, session_id: &str, kind: &str, title: &str, detail: Value, options: Value) -> Value {
    json!({
        "id": id,
        "session_id": session_id,
        "kind": kind,
        "title": title,
        "detail": detail,
        "options": options,
        "created_at": now_ms(),
    })
}

pub fn create_interactive(
    session_id: &str,
    kind: &str,
    title: &str,
    detail: Value,
    options: Value,
    tx: oneshot::Sender<String>,
) -> String {
    let id = format!("ap-{}", rand_hex(8));
    let view = make_view(&id, session_id, kind, title, detail, options);
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.items.push(Entry { view, session_id: session_id.into(), kind: kind.into(), tx: Some(tx) });
    if st.items.len() > 200 {
        let overflow = st.items.len() - 200;
        st.items.drain(0..overflow);
    }
    id
}

/// 本地原生 ask_user 暂停：相同 (session, turn, tool_call) 幂等更新，不重复堆积。
pub fn upsert_native(session_id: &str, turn_id: Option<&str>, tool_call_id: Option<&str>, question: &str) -> String {
    let seed = format!("{session_id}|{}|{}", turn_id.unwrap_or(""), tool_call_id.unwrap_or(""));
    let id = format!("apn-{:016x}", {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        seed.hash(&mut h);
        h.finish()
    });
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let opts = json!([
        {"id": "continue", "label": "允许 / 按建议继续"},
        {"id": "cancel", "label": "取消这一步"}
    ]);
    let view = make_view(
        &id,
        session_id,
        "native_ask",
        question,
        json!({"turn_id": turn_id, "tool_call_id": tool_call_id, "question": question}),
        opts,
    );
    if let Some(existing) = st.items.iter_mut().find(|e| e.view.get("id") == Some(&json!(id))) {
        existing.view = view;
        return id;
    }
    st.items.push(Entry { view, session_id: session_id.into(), kind: "native_ask".into(), tx: None });
    id
}

pub fn list(session_filter: Option<&str>) -> Vec<Value> {
    let st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.items
        .iter()
        .rev()
        .filter(|e| session_filter.map(|s| s.is_empty() || e.session_id == s).unwrap_or(true))
        .map(|e| e.view.clone())
        .collect()
}

pub fn needs_you_count() -> usize {
    state().lock().unwrap_or_else(|e| e.into_inner()).items.len()
}

/// 用户在该会话直接发了新消息（非 tool_reply）→ 清理旧的 native_ask 卡片。
pub fn clear_native_for_session(session_id: &str) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.items.retain(|e| !(e.session_id == session_id && e.kind == "native_ask"));
}

pub fn cancel_for_session(session_id: &str) -> usize {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut removed = 0;
    let mut keep = Vec::with_capacity(st.items.len());
    for mut e in st.items.drain(..) {
        if e.session_id == session_id {
            if let Some(tx) = e.tx.take() {
                let _ = tx.send("__cancel__".into());
            }
            removed += 1;
        } else {
            keep.push(e);
        }
    }
    st.items = keep;
    removed
}

pub async fn answer(kernel: &Arc<Kernel>, id: &str, answer_text: &str, dismiss: bool) -> Value {
    let (tx, kind, session_id, detail) = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        let pos = match st.items.iter().position(|e| e.view.get("id").and_then(Value::as_str) == Some(id)) {
            Some(p) => p,
            None => return err("K404", format!("审批项不存在或已处理: {id}")),
        };
        let mut entry = st.items.remove(pos);
        let tx = entry.tx.take();
        (tx, entry.kind, entry.session_id, entry.view.get("detail").cloned().unwrap_or(Value::Null))
    };
    if let Some(tx) = tx {
        let _ = tx.send(if dismiss { "__cancel__".into() } else { answer_text.to_string() });
        return json!({"ok": true, "id": id, "session_id": session_id});
    }
    if kind == "native_ask" {
        if dismiss {
            return json!({"ok": true, "dismissed": true, "id": id});
        }
        let turn_id = detail.get("turn_id").and_then(Value::as_str).map(str::to_string);
        let tcid = detail.get("tool_call_id").and_then(Value::as_str).unwrap_or("").to_string();
        let mut payload = json!({
            "session_id": session_id,
            "message": answer_text,
            "turn_id": turn_id,
        });
        if !tcid.is_empty() {
            payload["tool_reply"] = json!({"tool_call_id": tcid, "answer": answer_text});
        }
        return chat_core::execute_chat(kernel, &payload).await.1;
    }
    json!({"ok": true, "id": id})
}

pub async fn route(kernel: &Arc<Kernel>, method: &str, route: &str, query: &str, body: &[u8]) -> Option<(u16, Value)> {
    match (method, route) {
        ("GET", "/api/approvals") => {
            let q = super::ext_util::parse_query(query);
            let filter = q.get("session").map(String::as_str);
            let items = list(filter);
            Some((200, json!({"ok": true, "items": items, "count": items.len(), "needs_you": needs_you_count()})))
        }
        ("POST", "/api/approvals/answer") => {
            let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let id = req.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            if id.is_empty() {
                return Some((400, err("K400", "缺 id")));
            }
            let ans = req.get("answer").map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }).unwrap_or_default();
            let dismiss = req.get("dismiss").and_then(Value::as_bool) == Some(true);
            let k = kernel.clone();
            // 回答可能触发恢复回合（native_ask 最长几十秒），统一后台执行；前端轮询审批列表/会话 trace。
            tokio::spawn(async move {
                let _ = answer(&k, &id, &ans, dismiss).await;
            });
            Some((202, json!({"ok": true, "accepted": true})))
        }
        _ => None,
    }
}

/// 供外部模块在收到响应后检查 sender 是否已断开（超时清理用）。
pub fn cleanup_disconnected() -> usize {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let before = st.items.len();
    st.items.retain(|e| e.tx.as_ref().map(|tx| !tx.is_closed()).unwrap_or(true));
    before - st.items.len()
}
