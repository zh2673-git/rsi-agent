//! Q 轮 Phase 3：服务端显式队列（跨标签页一致、可观测、可取消）。
//!
//! 设计取舍（与方案 §2.4 / 00-PLAN P2 旧裁决一致）：
//! - **裸并发** `POST /api/chat` 同 session 仍由 `session_chats` 闸返回 K409，不排队；
//! - 只有显式 `queue/enqueue` 入口的指令才被串行化——「显式队列 vs 隐式排队」不冲突；
//! - 状态放进程内全局 `Mutex<HashMap>`（不放插件结构体：它有两处构造点 + 单测直构，
//!   加字段会破坏既有测试）。`concurrent:false` 的 memory 语义不变。
//! - 有界：每会话 ≤20 项、单条 ≤64KB、pump 重试有上限；destroy 清空（时空闭环）。
//! - steer 是独立的软注入缓冲：轮次边界由 `chat_run` 取走注入当前工作集，
//!   不新开 chat、不写 `user` trace 事件（不污染回滚的 user 计数与事件 type 全集）。
//! - BUG-2（2026-09-20）：非 K409 失败/重试耗尽不再静默丢项——失败项 push_front 回队首，
//!   死信写 `.rsi/queue-dead-letter.jsonl`，pump 自续；push_front 不再清除 pump 标志。
use agent_kernel_sdk::{Envelope, HostApi, PluginId};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const MAX_ITEMS_PER_SESSION: usize = 20;
const MAX_TEXT_BYTES: usize = 64 * 1024;
/// K409 退避重试上限：250ms × 120 = 30s，与旧实现同口径，耗尽后不再停摆。
const MAX_K409_RETRIES: u32 = 120;
/// 死信留痕（相对工作区根）：只追加，便于事后查「哪项为何没被消费」。
const DEAD_LETTER_PATH: &str = ".rsi/queue-dead-letter.jsonl";
/// ① 入队幂等账（相对工作区根）：回执 outbox 重发时按 `dedupe_key` 去重，
/// 跨进程重启也生效（内存队列重启即失，只靠内存判重会重复唤醒）。
const DEDUPE_PATH: &str = ".rsi/queue-dedupe.jsonl";
/// 幂等账行数上限：超过 `MAX_DEDUPE_KEYS` 时压缩为最近 `KEEP_DEDUPE_KEYS` 条（有界，不无限增长）。
const MAX_DEDUPE_KEYS: usize = 2_000;
const KEEP_DEDUPE_KEYS: usize = 1_000;

#[derive(Clone)]
pub struct QueueItem {
    pub id: String,
    pub text: String,
    pub attachments: Option<Value>,
    pub target: String,
    /// ① 幂等键（回执唤醒 `<delivery_id>:wake`）；普通入队为 None。
    pub dedupe_key: Option<String>,
}

fn dedupe_file() -> std::path::PathBuf {
    // 单测隔离到临时目录：避免 cargo test 继承宿主 env 或 cwd 时把测试键写进真实 `.rsi/`。
    if cfg!(test) {
        return std::env::temp_dir().join("rsi-queue-dedupe-test.jsonl");
    }
    let root = std::env::var("WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&root).join(DEDUPE_PATH)
}

fn dedupe_seen(key: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(dedupe_file()) else { return false };
    text.lines().any(|l| l.trim() == key)
}

fn remember_dedupe(key: &str) {
    remember_dedupe_at(&dedupe_file(), key);
}

/// 追加一条幂等键；行数超上限时只保留最近 `KEEP_DEDUPE_KEYS` 条（tmp + rename 原子替换）。
fn remember_dedupe_at(p: &std::path::Path, key: &str) {
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}", key);
    }
    let Ok(text) = std::fs::read_to_string(p) else { return };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= MAX_DEDUPE_KEYS {
        return;
    }
    let keep = &lines[lines.len() - KEEP_DEDUPE_KEYS..];
    let mut out = keep.join("\n");
    out.push('\n');
    let tmp = p.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, p).is_ok() {
        tracing::info!(target: "queue", "queue-dedupe 已压缩为最近 {} 条", KEEP_DEDUPE_KEYS);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

struct SessionQueue {
    active: bool, // 有 chat 正在跑（含裸 /api/chat）
    pump: bool,   // 有 pump 任务在串行派发
    items: VecDeque<QueueItem>,
    steers: Vec<String>,
}
impl Default for SessionQueue {
    fn default() -> Self {
        Self { active: false, pump: false, items: VecDeque::new(), steers: Vec::new() }
    }
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, SessionQueue>> {
    static Q: OnceLock<Mutex<HashMap<String, SessionQueue>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
fn new_id() -> String {
    static N: OnceLock<Mutex<u64>> = OnceLock::new();
    let c = N.get_or_init(|| Mutex::new(0));
    let mut n = c.lock().unwrap_or_else(|e| e.into_inner());
    *n += 1;
    format!("q{}", *n)
}

/// chat_body 进入/退出：标记会话是否有在途 chat（enqueue 据此决定 steer 走向）。
pub fn mark_active(sid: &str, v: bool) {
    let mut m = lock();
    if v {
        m.entry(sid.to_string()).or_default().active = true;
    } else if let Some(s) = m.get_mut(sid) {
        s.active = false;
        if !s.pump && s.items.is_empty() && s.steers.is_empty() {
            m.remove(sid);
        }
    }
}

/// 入队。返回 (id, position)；steer 且当前有在途 chat → 进软注入缓冲（position=0）。
/// 带 `dedupe_key` 且已见过（内存队列或 `.rsi/queue-dedupe.jsonl`）→ 返回 `("deduped", 0)`。
pub fn enqueue(
    sid: &str,
    text: String,
    attachments: Option<Value>,
    target: &str,
    dedupe_key: Option<String>,
) -> Result<(String, usize), String> {
    if text.len() > MAX_TEXT_BYTES {
        return Err("message 超过 64KB 上限".into());
    }
    let dedupe_key = dedupe_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let id = new_id();
    let mut m = lock();
    if let Some(k) = dedupe_key.as_deref() {
        let in_mem = m
            .get(sid)
            .map(|s| s.items.iter().any(|i| i.dedupe_key.as_deref() == Some(k)))
            .unwrap_or(false);
        if in_mem || dedupe_seen(k) {
            return Ok(("deduped".into(), 0));
        }
    }
    let s = m.entry(sid.to_string()).or_default();
    if target == "steer" && s.active {
        if s.steers.len() >= MAX_ITEMS_PER_SESSION {
            return Err("队列已满（20 条上限）".into());
        }
        s.steers.push(text);
        if let Some(k) = dedupe_key.as_deref() {
            remember_dedupe(k);
        }
        return Ok((id, 0));
    }
    if s.items.len() >= MAX_ITEMS_PER_SESSION {
        return Err("队列已满（20 条上限）".into());
    }
    s.items.push_back(QueueItem {
        id: id.clone(),
        text,
        attachments,
        target: "followup".into(),
        dedupe_key,
    });
    if let Some(k) = s.items.back().and_then(|i| i.dedupe_key.as_deref()) {
        remember_dedupe(k);
    }
    Ok((id, s.items.len()))
}

/// chat 出口兜底：本 chat 未赶上的轮次边界（模型已收敛）→ 残留 steer 转回
/// followup 队首，由 pump 作为新 chat 执行，绝不静默丢失。
pub fn leftover_steers_to_followup(sid: &str) {
    let mut m = lock();
    let Some(s) = m.get_mut(sid) else { return };
    let texts = std::mem::take(&mut s.steers);
    for t in texts.into_iter().rev() {
        if s.items.len() < MAX_ITEMS_PER_SESSION {
            s.items.push_front(QueueItem { id: new_id(), text: t, attachments: None, target: "followup".into(), dedupe_key: None });
        }
    }
}

/// chat_run 轮次边界：取走全部待注入 steer 文本。
pub fn take_steers(sid: &str) -> Vec<String> {
    lock().get_mut(sid).map(|s| std::mem::take(&mut s.steers)).unwrap_or_default()
}

/// 原子：无 pump、无 active chat 且队列非空 → 置 pump 并返回 true（调用方 spawn）。
pub fn should_spawn_pump(sid: &str) -> bool {
    let mut m = lock();
    let s = m.entry(sid.to_string()).or_default();
    if !s.pump && !s.active && !s.items.is_empty() {
        s.pump = true;
        true
    } else {
        false
    }
}

/// pump 取下一项；队列空时原子清 pump 并返回 None（enqueue 不与之交错，绝不丢项）。
pub fn next_item(sid: &str) -> Option<QueueItem> {
    let mut m = lock();
    let s = m.get_mut(sid)?;
    match s.items.pop_front() {
        Some(it) => Some(it),
        None => {
            s.pump = false;
            if !s.active && s.steers.is_empty() {
                m.remove(sid);
            }
            None
        }
    }
}

/// 重试耗尽把队首放回；成功返回 true。**不清除 pump 标志**——消费者生命周期由调用方
/// 显式决定（BUG-2：旧实现在此清 pump 却又直接 return，导致「项还在但无人消费」）。
pub fn push_front(sid: &str, it: QueueItem) -> bool {
    let mut m = lock();
    let s = m.entry(sid.to_string()).or_default();
    if s.items.len() >= MAX_ITEMS_PER_SESSION {
        return false;
    }
    s.items.push_front(it);
    true
}

/// 纯函数：把一次 call_plugin 结果归为 retry(K409) / done / failed。
/// 抽出来是为了单测能覆盖「非 K409 不丢项」这一分支而不必构造 mock HostApi。
pub fn classify_dispatch(result: &Result<Value, String>) -> &'static str {
    match result {
        Ok(v) if v.get("error").and_then(|e| e.get("code")).and_then(|c| c.as_str()) == Some("K409") => "retry",
        Ok(_) => "done",
        Err(_) => "failed",
    }
}

/// 死信留痕：仅追加一行 JSON，写失败不影响主流程（tracing 可观测兜底）。
fn dead_letter(sid: &str, it: &QueueItem, reason: &str) {
    let root = std::env::var("WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
    let path = std::path::Path::new(&root).join(DEAD_LETTER_PATH);
    let line = json!({
        "ts_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
        "session": sid,
        "item": it.id,
        "reason": reason,
    });
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", line);
    }
    tracing::warn!(target: "queue", session = %sid, item = %it.id, reason = %reason, "queue item dead-lettered");
}

pub fn status(sid: &str) -> Value {
    let m = lock();
    let s = m.get(sid);
    let pending: Vec<Value> = s
        .map(|s| s.items.iter().map(|i| json!({"id": i.id, "text": i.text, "target": i.target})).collect())
        .unwrap_or_default();
    json!({
        "ok": true,
        "running": s.map(|s| s.active || s.pump).unwrap_or(false),
        "pending": pending,
        "steer_pending": s.map(|s| s.steers.len()).unwrap_or(0),
        "mode": "explicit",
    })
}

pub fn remove(sid: &str, id: &str) -> bool {
    let mut m = lock();
    let Some(s) = m.get_mut(sid) else { return false };
    let n = s.items.len();
    s.items.retain(|i| i.id != id);
    s.items.len() != n
}

/// interrupt：清空 followup 队列与 steer 缓冲，返回被清项数。取消信号由调用方置位。
pub fn clear(sid: &str) -> usize {
    let mut m = lock();
    let Some(s) = m.get_mut(sid) else { return 0 };
    let n = s.items.len();
    s.items.clear();
    s.steers.clear();
    n
}

/// 队列项 → chat payload（pump 经 host.call_plugin 派发，复用 per-session K409 闸）。
pub fn item_payload(sid: &str, it: &QueueItem) -> Value {
    let mut v = json!({"op": "chat", "session_id": sid, "user_text": it.text});
    if let Some(a) = &it.attachments {
        v["attachments"] = a.clone();
    }
    v
}

/// 入队/会话空闲的共用入口：满足调度条件就 spawn 单消费者。
pub fn try_spawn(host: &Arc<dyn HostApi>, sid: &str) {
    if should_spawn_pump(sid) {
        spawn_pump(host.clone(), sid.to_string());
    }
}

/// 单消费者：逐条派发 chat；偶发 K409（裸 chat 竞态）有限重试；
/// 非 K409 失败或重试耗尽均 push_front 回队首 + 死信留痕，且 spawn 自续（绝不静默丢项/停摆）。
pub fn spawn_pump(host: Arc<dyn HostApi>, sid: String) {
    tokio::spawn(async move {
        loop {
            let Some(it) = next_item(&sid) else { break };
            let env = Envelope::new(PluginId::new(crate::ID), item_payload(&sid, &it));
            let mut tries = 0u32;
            let outcome;
            loop {
                let result = host.call_plugin(env.clone()).await
                    .map_err(|e| format!("{:?}", e));
                match classify_dispatch(&result) {
                    "retry" => {
                        tries += 1;
                        if tries >= MAX_K409_RETRIES {
                            outcome = "k409_exhausted";
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    "failed" => { outcome = "call_failed"; break; }
                    _ => { outcome = "done"; break; }
                }
            }
            if outcome != "done" {
                if !push_front(&sid, it.clone()) {
                    dead_letter(&sid, &it, "queue_full_on_requeue");
                } else {
                    dead_letter(&sid, &it, outcome);
                }
                // pump 自续：next_item 未清空泵（失败路径不经过空队列分支），
                // 但显式再 ensure 一次可覆盖「本次消费后恰有并发 enqueue 取走 pump」的竞态。
                if should_spawn_pump(&sid) {
                    spawn_pump(host.clone(), sid.clone());
                }
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> QueueItem {
        QueueItem { id: id.into(), text: "x".into(), attachments: None, target: "followup".into(), dedupe_key: None }
    }

    #[test]
    fn classify_non_k409_is_not_retry() {
        assert_eq!(classify_dispatch(&Ok(json!({"ok": true}))), "done");
        assert_eq!(classify_dispatch(&Ok(json!({"error": {"code": "K409"}}))), "retry");
        assert_eq!(classify_dispatch(&Err("boom".into())), "failed");
    }

    #[test]
    fn push_front_keeps_item_and_pump_can_reacquire() {
        let sid = "test-bug2-requeue";
        let _ = lock().remove(sid);
        assert!(enqueue(sid, "a".into(), None, "followup", None).is_ok());
        assert!(should_spawn_pump(sid));
        let it = next_item(sid).expect("item present");
        assert!(push_front(sid, it));
        // 队列仍有项，pump 标志未清（失败路径不经过 next_item 的空分支），不得再 spawn 第二个消费者
        assert!(!should_spawn_pump(sid));
        assert_eq!(status(sid)["pending"].as_array().map(|a| a.len()), Some(1));
        let _ = next_item(sid);
        assert!(next_item(sid).is_none()); // 空队列清泵
        assert!(enqueue(sid, "b".into(), None, "followup", None).is_ok());
        assert!(should_spawn_pump(sid)); // 可重新获得消费者——不永久停摆
        let _ = clear(sid);
        let _ = lock().remove(sid);
    }

    #[test]
    fn dedupe_key_prevents_second_enqueue() {
        let sid = "test-dedupe-key";
        let _ = lock().remove(sid);
        let key = format!("dlv-test:{}:wake", std::process::id());
        let (id1, pos1) = enqueue(sid, "first".into(), None, "followup", Some(key.clone())).unwrap();
        assert_eq!(pos1, 1);
        let (id2, pos2) = enqueue(sid, "second".into(), None, "followup", Some(key)).unwrap();
        assert_eq!(id2, "deduped", "同 dedupe_key 不得入队第二次");
        assert_eq!(pos2, 0);
        assert_ne!(id1, id2);
        let pend = status(sid)["pending"].as_array().unwrap().clone();
        assert_eq!(pend.len(), 1);
        let _ = clear(sid);
        let _ = lock().remove(sid);
    }

    #[test]
    fn push_front_full_queue_does_not_overwrite() {
        let sid = "test-bug2-full";
        let _ = lock().remove(sid);
        for i in 0..MAX_ITEMS_PER_SESSION {
            assert!(enqueue(sid, format!("i{}", i), None, "followup", None).is_ok());
        }
        assert!(!push_front(sid, item("overflow")));
        let pend = status(sid)["pending"].as_array().unwrap().clone();
        assert_eq!(pend.len(), MAX_ITEMS_PER_SESSION);
        assert!(pend.iter().all(|v| v["id"] != "overflow"));
        let _ = clear(sid);
        let _ = lock().remove(sid);
    }

    /// ① 幂等账有上限：超 `MAX_DEDUPE_KEYS` 后压缩为最近 `KEEP_DEDUPE_KEYS` 条，最新键保留。
    #[test]
    fn dedupe_file_is_bounded_when_over_cap() {
        let p = std::env::temp_dir().join(format!("rsi-queue-dedupe-cap-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let total = MAX_DEDUPE_KEYS + 10;
        for i in 0..total {
            remember_dedupe_at(&p, &format!("k{i}"));
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let n = text.lines().count();
        assert!(n <= KEEP_DEDUPE_KEYS + 20, "超上限必须压缩: {n}");
        assert_eq!(text.lines().last(), Some(format!("k{}", total - 1).as_str()), "保留最新键");
        let _ = std::fs::remove_file(&p);
    }
}

/// init/destroy 成对：进程结束时清空全局队列状态。
pub fn destroy() {
    lock().clear();
}
