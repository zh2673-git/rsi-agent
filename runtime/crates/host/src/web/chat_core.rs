//! 统一 /api/chat 执行入口：原生 agent-loop、Bot 人格、子话题背景、外部 CLI、DSH 多模式与 ask_user 回复。

use super::{approvals, external, topics, dsh};
use super::ext_util::{dispatch, err, valid_session_id};
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::sync::Arc;

struct RunningGuard(String);
impl Drop for RunningGuard {
    fn drop(&mut self) {
        topics::mark_running(&self.0, false);
    }
}

pub async fn execute_chat(kernel: &Arc<Kernel>, req: &Value) -> (u16, Value) {
    let session = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if !valid_session_id(&session) {
        return (400, err("K400", "session_id 缺失或含非法字符（仅允许 A-Za-z0-9._#-，≤64 字）"));
    }
    let tool_reply = req.get("tool_reply").and_then(Value::as_object).and_then(|o| {
        let tcid = o.get("tool_call_id").and_then(Value::as_str)?.to_string();
        let ans = o.get("answer").and_then(Value::as_str).unwrap_or("").to_string();
        Some((tcid, ans))
    });
    let message = match req.get("message").and_then(Value::as_str) {
        Some(m) => m.to_string(),
        None => match &tool_reply {
            Some((_, a)) => a.clone(),
            None => return (400, err("K400", "缺 message")),
        },
    };

    topics::mark_running(&session, true);
    let _guard = RunningGuard(session.clone());

    if session.starts_with("ext-") {
        let mut r = req.clone();
        if r.get("message").is_none() {
            r["message"] = json!(message);
        }
        return (200, external::chat_external(kernel, &r).await);
    }
    if session.starts_with("dsh-") {
        let mut r = req.clone();
        if r.get("message").is_none() {
            r["message"] = json!(message);
        }
        return (200, dsh::chat_dsh(kernel, &r).await);
    }

    if tool_reply.is_none() {
        approvals::clear_native_for_session(&session);
    }

    // `@名字` 派活消歧：命中已注册 agent 改派 agents.call，失败回落本机并写明原因。
    let has_atts = req.get("attachments").and_then(Value::as_array).map(|a| !a.is_empty()).unwrap_or(false);
    let mut chat_message = message.clone();
    if !has_atts && tool_reply.is_none() {
        match crate::agents::resolve_at(&message) {
            crate::agents::AtDispatch::Agent { name, body } => {
                let body = if body.trim().is_empty() { message.clone() } else { body };
                let payload = json!({
                    "op": "call",
                    "name": name,
                    "message": body,
                    "session_id": format!("{session}#to-{name}"),
                });
                let resp = kernel
                    .dispatch(agent_kernel_sdk::Envelope::new(
                        agent_kernel_sdk::PluginId::new("agents"),
                        payload,
                    ))
                    .await
                    .unwrap_or_else(|e| err("K500", e.to_string()));
                if resp.get("ok") == Some(&json!(true)) {
                    let answer = resp.get("answer").cloned().unwrap_or(Value::Null);
                    let events = json!([
                        {"type": "user", "text": message, "dispatch_to": name},
                        {"type": "agent_call", "agent": name, "answer": answer,
                         "session_id": resp.get("session_id").cloned().unwrap_or(Value::Null),
                         "elapsed_ms": resp.get("elapsed_ms").cloned().unwrap_or(Value::Null)},
                    ]);
                    if let Err(e) = super::ext_util::trace_append(kernel, &session, events).await {
                        tracing::warn!(agent = %name, "派活成功但 trace 写入失败: {e}");
                    }
                    return (200, json!({"ok": true, "dispatched": true, "agent": name, "answer": answer}));
                }
                let why = resp
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("派活失败");
                chat_message = format!("{message}\n\n（@{name} 派活失败：{why}；本条已按本机对话处理）");
            }
            crate::agents::AtDispatch::Unknown { name } => {
                chat_message = format!(
                    "{message}\n\n（未找到名为 {name} 的 agent；本条按本机对话处理。可先新建该实例，或检查名字拼写）"
                );
            }
            crate::agents::AtDispatch::None => {}
        }
    }

    let mut chat_payload = json!({"op": "chat", "session_id": session, "user_text": chat_message});
    // 派活标记透传：dispatch / call_agent 写进 body 的 from_dispatch 必须到 agent-loop，
    // 否则对面（可能是调度人格窗）拿到明确派来的活还会继续往别处派（层层转派）。
    if req.get("from_dispatch").and_then(Value::as_bool) == Some(true) {
        chat_payload["from_dispatch"] = json!(true);
    }
    if req.get("resume").and_then(Value::as_bool) == Some(true) {
        chat_payload["resume"] = json!(true);
    }
    let ctx_mode = req.get("context_mode").and_then(Value::as_str).unwrap_or("");
    let ctx_off = matches!(
        ctx_mode.trim().to_ascii_lowercase().as_str(),
        "none" | "off" | "本轮" | "only" | "local"
    );
    if ctx_off {
        chat_payload["context_mode"] = json!("none");
        if crate::config::current_mode() == crate::config::MODE_DISPATCH {
            let note = crate::dispatch::minimal_state_note(&session);
            if !note.trim().is_empty() {
                chat_payload["context_note"] = json!(note);
            }
        }
    }
    if let Some(p) = req.get("agent_preset").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        chat_payload["agent_preset"] = json!(p);
    }
    if let Some(tp) = req.get("tool_presentation").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        chat_payload["tool_presentation"] = json!(tp);
    }
    if let Some(att) = req.get("attachments") {
        match super::api::validate_attachments(att) {
            Ok(Some(list)) => chat_payload["attachments"] = list,
            Ok(None) => {}
            Err(e) => return (400, e),
        }
    }
    if let Some((tcid, ans)) = tool_reply {
        chat_payload["tool_reply"] = json!({"tool_call_id": tcid, "answer": ans});
    }
    if let Some(tid) = req.get("turn_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        chat_payload["turn_id"] = json!(tid);
    }

    // 会话级人格/背景附加：Bot SOUL/MEMORY/skills + 子话题背景 + 调用方显式 extra。
    let mut extras: Vec<String> = Vec::new();
    if let Some(e) = topics::session_extra(&session) {
        extras.push(e);
    }
    for key in ["system_extra", "system_prompt_extra"] {
        if let Some(e) = req.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            extras.push(e.to_string());
        }
    }
    if !extras.is_empty() {
        chat_payload["system_extra"] = json!(extras.join("\n\n"));
    }

    // Bot 会话放开 solo 工具面：主窗处于 dispatch 调度模式时 AGENT_TOOLS_ALLOW 不含写工具，
    // 若沿用主窗白名单，Bot 对话与 Worker 一样只能看不能改。显式请求 tools_allow 优先。
    if let Some(ta) = req.get("tools_allow").and_then(Value::as_array) {
        chat_payload["tools_allow"] = json!(ta);
    } else if super::bots::bot_id_for_session(&session).is_some() {
        chat_payload["tools_allow"] = json!(crate::config::SOLO_TOOLS_ALLOW);
    }

    let resp = dispatch(kernel, "agent-loop", chat_payload).await;
    let paused = resp.get("paused").and_then(Value::as_bool) == Some(true)
        || resp.get("turn_status").and_then(Value::as_str) == Some("paused");
    if paused {
        let pend = resp.get("pending").cloned().unwrap_or(Value::Null);
        let q = pend
            .get("question")
            .and_then(Value::as_str)
            .or_else(|| resp.get("answer").and_then(Value::as_str))
            .unwrap_or("Agent 提问等待回答");
        let tcid = pend.get("tool_call_id").and_then(Value::as_str);
        let tid = resp.get("turn_id").and_then(Value::as_str).or_else(|| pend.get("turn_id").and_then(Value::as_str));
        approvals::upsert_native(&session, tid, tcid, q);
    }
    (200, resp)
}

pub async fn cancel_session(kernel: &Arc<Kernel>, session: &str) -> Value {
    approvals::cancel_for_session(session);
    if session.starts_with("ext-") {
        return external::cancel_external(session).await;
    }
    if session.starts_with("dsh-") {
        return dsh::cancel_dsh(session).await;
    }
    match dispatch(kernel, "agent-loop", json!({"op": "cancel", "session_id": session})).await {
        v if v.get("ok") == Some(&json!(true)) => {
            let _ = dispatch(kernel, "llm-adapter", json!({"op": "abort", "session_id": session})).await;
            json!({"ok": true, "session_id": session, "note": "取消信号已置位；流式生成中断或轮次边界收敛"})
        }
        e => e,
    }
}
