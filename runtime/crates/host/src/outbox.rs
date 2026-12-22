//! 回执耐久投递（①）：outbox 落盘 + 指数退避重试 + 启动重放 + 幂等键。
//!
//! 此前 `dispatch::notify_origin` 是 fire-once：trace 写失败 / 队列写失败只 `warn`，
//! 丢了就只能靠看板轮询猜。这里把「交出回执」变成一条落盘待办：
//!
//! - 每一步（`body` 写对接会话 trace / `wake` 唤醒调度会话）各一条 outbox item，
//!   追加写 `.rsi/outbox.jsonl`（`enqueue` / `retry` / `sent` / `dead` 事件流）；
//! - `notify_origin` 入队后立即尝试一次（快路径），失败由后台 worker 每 2s 扫到期项
//!   指数退避重试（2s→60s，上限 30 次后记 `dead` 留审计）；
//! - 宿主重启后 worker 首次 flush 自动重放仍 `pending` 的项（`sent`/`dead` 跳过）；
//! - 每步带 `dedupe_key`（`<delivery_id>:body` / `<delivery_id>:wake`），消费侧
//!   （memory 的 trace.append / agent-loop 的 queue/enqueue）按 key 去重，
//!   崩溃窗口重发不会产生第二条气泡或第二次唤醒；
//! - 同一 `delivery_id` 的两步都 `sent` 后回调 `dispatch::record_delivered`，
//!   交接状态机推进到 `delivered`。
//!
//! 取舍：文件账本（jsonl）而非 SQLite——与 `.rsi/` 现有三本账同构，不引新依赖；
//! 每次 flush 读回全量折叠出状态。文件超 `COMPACT_BYTES` 时自动压缩（丢过期 sent/dead/unroutable，
//! 保留 pending 与窗口内审计，tmp + rename 原子替换），避免长期运行单调增长 + 全量读越来越慢。

use agent_kernel_sdk::{Envelope, HostApi, PluginId};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// outbox 事件账（相对台账根）。
const OUTBOX_PATH: &str = ".rsi/outbox.jsonl";
/// 后台 worker 扫描间隔。
const TICK_MS: u64 = 2_000;
/// 重试上限：约 2+4+8+16+32+60×25 ≈ 26 分钟后记 dead（不无限重试刷日志）。
const MAX_ATTEMPTS: u32 = 30;
/// 指数退避阶梯（ms），超过阶梯取末项。
const BACKOFF_MS: [u64; 6] = [2_000, 4_000, 8_000, 16_000, 32_000, 60_000];
/// outbox 文件超过该大小触发压缩。
const COMPACT_BYTES: u64 = 256 * 1024;
/// 已 sent 项保留窗口（7 天）：覆盖重启补账窗口即可，更老的靠消费侧 dedupe 防重。
const SENT_RETAIN_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// 死信保留窗口（30 天）：留审计，但不无限增长。
const DEAD_RETAIN_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// unroutable 审计行保留窗口（7 天）。
const UNROUTABLE_RETAIN_MS: u64 = 7 * 24 * 60 * 60 * 1000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn outbox_path() -> PathBuf {
    Path::new(&crate::dispatch::ledger_root()).join(OUTBOX_PATH)
}

fn append_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn append_event(path: &Path, ev: &Value) {
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _guard = append_lock().lock();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", ev);
    } else {
        tracing::warn!(target: "outbox", path = %path.display(), "outbox 落盘失败");
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ItemState {
    Pending,
    Sent,
    Dead,
}

#[derive(Clone, Debug)]
struct OutboxItem {
    id: String,
    delivery_id: String,
    step: String,
    plugin: String,
    payload: Value,
    attempts: u32,
    next_at: u64,
    state: ItemState,
    /// 最近一次事件时间（created_ms / next_at / sent_ms / dead_ms），压缩按它判过期。
    last_ms: u64,
}

/// 折叠事件流 → 每 id 的当前状态。坏行/未知事件跳过（账本尾部可能有并发半行）。
fn fold_events(text: &str) -> HashMap<String, OutboxItem> {
    let mut m: HashMap<String, OutboxItem> = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(id) = v.get("id").and_then(Value::as_str) else { continue };
        match v.get("event").and_then(Value::as_str) {
            Some("enqueue") => {
                m.insert(
                    id.to_string(),
                    OutboxItem {
                        id: id.to_string(),
                        delivery_id: v.get("delivery_id").and_then(Value::as_str).unwrap_or("").to_string(),
                        step: v.get("step").and_then(Value::as_str).unwrap_or("").to_string(),
                        plugin: v.get("plugin").and_then(Value::as_str).unwrap_or("").to_string(),
                        payload: v.get("payload").cloned().unwrap_or(Value::Null),
                        attempts: 0,
                        next_at: v.get("next_at").and_then(Value::as_u64).unwrap_or(0),
                        state: ItemState::Pending,
                        last_ms: v
                            .get("created_ms")
                            .and_then(Value::as_u64)
                            .or_else(|| v.get("next_at").and_then(Value::as_u64))
                            .unwrap_or(0),
                    },
                );
            }
            Some("retry") => {
                if let Some(it) = m.get_mut(id) {
                    it.attempts = v.get("attempts").and_then(Value::as_u64).unwrap_or(it.attempts as u64) as u32;
                    it.next_at = v.get("next_at").and_then(Value::as_u64).unwrap_or(it.next_at);
                    it.last_ms = v.get("next_at").and_then(Value::as_u64).unwrap_or(it.last_ms);
                }
            }
            Some("sent") => {
                if let Some(it) = m.get_mut(id) {
                    it.state = ItemState::Sent;
                    it.last_ms = v.get("sent_ms").and_then(Value::as_u64).unwrap_or(it.last_ms);
                }
            }
            Some("dead") => {
                if let Some(it) = m.get_mut(id) {
                    it.state = ItemState::Dead;
                    it.attempts = v.get("attempts").and_then(Value::as_u64).unwrap_or(it.attempts as u64) as u32;
                    it.last_ms = v.get("dead_ms").and_then(Value::as_u64).unwrap_or(it.last_ms);
                }
            }
            _ => {}
        }
    }
    m
}

fn backoff_ms(attempts: u32) -> u64 {
    let idx = (attempts.saturating_sub(1) as usize).min(BACKOFF_MS.len() - 1);
    BACKOFF_MS[idx]
}

#[derive(Debug, PartialEq)]
enum SendOutcome {
    Sent,
    Retry(String),
}

/// 发送结果分类：`Ok(v)` 且不是显式 `ok:false` → 成功；其余（内核错误 / ok:false）→ 重试。
/// 不把 `ok:false` 直接判死：队列满这类瞬时失败等下一轮重试就能成功。
fn classify_send(res: &Result<Value, String>) -> SendOutcome {
    match res {
        Ok(v) if v.get("ok") == Some(&json!(false)) => {
            let reason = v
                .get("error")
                .cloned()
                .unwrap_or_else(|| json!("plugin returned ok:false"))
                .to_string();
            SendOutcome::Retry(reason)
        }
        Ok(_) => SendOutcome::Sent,
        Err(e) => SendOutcome::Retry(e.clone()),
    }
}

/// 入队（幂等：同 id 已存在即跳过，不重置已 sent/dead 的项）。
fn enqueue_at(path: &Path, delivery_id: &str, step: &str, target_session: &str, plugin: &str, payload: Value) -> String {
    let id = format!("{delivery_id}:{step}");
    let now = now_ms();
    {
        let _guard = append_lock().lock();
        if let Ok(text) = std::fs::read_to_string(path) {
            if fold_events(&text).contains_key(&id) {
                return id;
            }
        }
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        use std::io::Write;
        let ev = json!({
            "event": "enqueue",
            "id": id,
            "delivery_id": delivery_id,
            "step": step,
            "target_session": target_session,
            "plugin": plugin,
            "payload": payload,
            "next_at": now,
            "created_ms": now,
        });
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", ev);
        } else {
            tracing::warn!(target: "outbox", path = %path.display(), "outbox enqueue 落盘失败");
        }
    }
    id
}

/// 入队一条回执投递项（写生产 outbox 文件）。
pub(crate) fn enqueue(delivery_id: &str, step: &str, target_session: &str, plugin: &str, payload: Value) -> String {
    enqueue_at(&outbox_path(), delivery_id, step, target_session, plugin, payload)
}

/// 记录一条无法投递的死信（如 `origin_session` 为空）：不再静默丢，留审计。
pub(crate) fn record_unroutable(delivery_id: &str, reason: &str) {
    append_event(
        &outbox_path(),
        &json!({
            "event": "unroutable",
            "delivery_id": delivery_id,
            "reason": reason,
            "ts": now_ms(),
        }),
    );
}

/// 单测专用：走同一把 `append_lock` 追加一条 `sent` 事件（直接 open 写会和并发测试写坏行）。
#[cfg(test)]
pub(crate) fn test_append_sent(delivery_id: &str, step: &str) {
    append_event(
        &outbox_path(),
        &json!({"event": "sent", "id": format!("{delivery_id}:{step}")}),
    );
}

/// 该 delivery 是否已有 outbox 项（pending / sent / dead 任一）。
pub(crate) fn has_items_for(delivery_id: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(outbox_path()) else { return false };
    fold_events(&text).values().any(|it| it.delivery_id == delivery_id)
}

/// 该 delivery 的 outbox 项是否全部 sent（且至少有一项）。
pub(crate) fn all_sent_for(delivery_id: &str) -> bool {
    all_steps_sent(&outbox_path(), delivery_id)
}

/// 同一 delivery 的所有 outbox 项是否都已 sent（且至少有一项）。
fn all_steps_sent(path: &Path, delivery_id: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    let items = fold_events(&text);
    let mine: Vec<&OutboxItem> = items.values().filter(|it| it.delivery_id == delivery_id).collect();
    !mine.is_empty() && mine.iter().all(|it| it.state == ItemState::Sent)
}

/// 并发 flush 互斥：两个 flush 同时跑会重复发送同一 pending 项（同步 AtomicBool 即可，
/// 因为发送本身在 async 里逐项 await，后到的直接跳过，下一 tick 会补上）。
static FLUSHING: OnceLock<AtomicBool> = OnceLock::new();

struct FlushGuard;
impl Drop for FlushGuard {
    fn drop(&mut self) {
        FLUSHING
            .get_or_init(|| AtomicBool::new(false))
            .store(false, Ordering::SeqCst);
    }
}

fn try_flush_guard() -> Option<FlushGuard> {
    let flag = FLUSHING.get_or_init(|| AtomicBool::new(false));
    if flag.swap(true, Ordering::SeqCst) {
        return None;
    }
    Some(FlushGuard)
}

async fn flush_path_with<F, Fut>(path: &Path, now: u64, send: F) -> usize
where
    F: Fn(String, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let Ok(text) = std::fs::read_to_string(path) else { return 0 };
    let items = fold_events(&text);
    let mut due: Vec<OutboxItem> = items
        .values()
        .filter(|it| it.state == ItemState::Pending && it.next_at <= now)
        .cloned()
        .collect();
    due.sort_by(|a, b| a.id.cmp(&b.id));
    let mut sent_n = 0usize;
    for it in due {
        let res = send(it.plugin.clone(), it.payload.clone()).await;
        match classify_send(&res) {
            SendOutcome::Sent => {
                append_event(
                    path,
                    &json!({
                        "event": "sent",
                        "id": it.id,
                        "delivery_id": it.delivery_id,
                        "step": it.step,
                        "sent_ms": now_ms(),
                    }),
                );
                sent_n += 1;
                if all_steps_sent(path, &it.delivery_id) {
                    crate::dispatch::record_delivered(&it.delivery_id);
                }
            }
            SendOutcome::Retry(reason) => {
                let attempts = it.attempts + 1;
                if attempts >= MAX_ATTEMPTS {
                    append_event(
                        path,
                        &json!({
                            "event": "dead",
                            "id": it.id,
                            "delivery_id": it.delivery_id,
                            "step": it.step,
                            "attempts": attempts,
                            "error": reason,
                            "dead_ms": now_ms(),
                        }),
                    );
                    tracing::warn!(
                        target: "outbox",
                        id = %it.id,
                        attempts,
                        error = %reason,
                        "outbox 重试耗尽，记死信"
                    );
                    crate::dispatch::record_delivery_dead(&it.delivery_id, &it.step);
                } else {
                    let delay = backoff_ms(attempts);
                    append_event(
                        path,
                        &json!({
                            "event": "retry",
                            "id": it.id,
                            "delivery_id": it.delivery_id,
                            "step": it.step,
                            "attempts": attempts,
                            "next_at": now_ms() + delay,
                            "error": reason,
                        }),
                    );
                }
            }
        }
    }
    sent_n
}

/// 压缩 outbox 事件账：丢掉过期的 `sent` / `dead` / `unroutable` 行，保留全部 pending 与
/// 窗口内审计；若仍超阈值，再按时间从旧到新丢 `sent` 项。整份重写（tmp + rename 原子替换）。
fn compact_at(path: &Path, now: u64, threshold: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if meta.len() < threshold { return false; }
    let _guard = append_lock().lock();
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    let items = fold_events(&text);
    let mut kept: Vec<&str> = Vec::new();
    let mut changed = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            changed = true;
            continue;
        };
        let ev = v.get("event").and_then(Value::as_str).unwrap_or("");
        if ev == "unroutable" {
            let ts = v.get("ts").and_then(Value::as_u64).unwrap_or(0);
            if now.saturating_sub(ts) > UNROUTABLE_RETAIN_MS {
                changed = true;
                continue;
            }
            kept.push(line);
            continue;
        }
        let Some(id) = v.get("id").and_then(Value::as_str) else {
            changed = true;
            continue;
        };
        let Some(it) = items.get(id) else {
            changed = true;
            continue;
        };
        let expire = match it.state {
            ItemState::Pending => false,
            ItemState::Sent => now.saturating_sub(it.last_ms) > SENT_RETAIN_MS,
            ItemState::Dead => now.saturating_sub(it.last_ms) > DEAD_RETAIN_MS,
        };
        if expire {
            changed = true;
        } else {
            kept.push(line);
        }
    }
    let size_of = |ls: &[&str]| -> u64 { ls.iter().map(|l| l.len() as u64 + 1).sum() };
    if size_of(&kept) > threshold {
        let mut sent: Vec<(u64, String)> = items
            .iter()
            .filter(|(_, it)| it.state == ItemState::Sent)
            .map(|(id, it)| (it.last_ms, id.clone()))
            .collect();
        sent.sort();
        let mut drop: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cur = size_of(&kept);
        for (_, id) in sent {
            if cur <= threshold {
                break;
            }
            let bytes: u64 = kept
                .iter()
                .filter(|l| {
                    serde_json::from_str::<Value>(l)
                        .ok()
                        .and_then(|v| v.get("id").and_then(Value::as_str).map(|s| s == id))
                        .unwrap_or(false)
                })
                .map(|l| l.len() as u64 + 1)
                .sum();
            if bytes == 0 {
                continue;
            }
            drop.insert(id);
            cur = cur.saturating_sub(bytes);
            changed = true;
        }
        if !drop.is_empty() {
            kept.retain(|l| {
                serde_json::from_str::<Value>(l)
                    .ok()
                    .and_then(|v| v.get("id").and_then(Value::as_str).map(|s| !drop.contains(s)))
                    .unwrap_or(true)
            });
        }
    }
    if !changed {
        return false;
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        tracing::info!(target: "outbox", path = %path.display(), "outbox 已压缩");
        true
    } else {
        let _ = std::fs::remove_file(&tmp);
        false
    }
}

fn compact_if_needed(path: &Path, now: u64) -> bool {
    compact_at(path, now, COMPACT_BYTES)
}

/// 尝试投递所有到期 pending 项（`notify_origin` 快路径 + worker 周期调用）。
/// 已有一个 flush 在跑时直接返回 0（下一 tick 会补上）。
pub(crate) async fn flush_due(host: &Arc<dyn HostApi>) -> usize {
    let Some(_guard) = try_flush_guard() else { return 0 };
    let host = host.clone();
    let n = flush_path_with(&outbox_path(), now_ms(), move |plugin, payload| {
        let host = host.clone();
        async move {
            host.call_plugin(Envelope::new(PluginId::new(plugin), payload))
                .await
                .map_err(|e| format!("{e}"))
        }
    })
    .await;
    compact_if_needed(&outbox_path(), now_ms());
    n
}

/// 起后台 worker：启动即重放一次（覆盖重启后的 pending），之后每 2s 扫到期项。
/// 由 `AgentsPlugin::init` 调用（与 `recover_inflight` 同处，宿主/实例各一份，各写各的账）。
pub(crate) fn spawn_worker(host: Arc<dyn HostApi>) {
    tokio::spawn(async move {
        let _ = flush_due(&host).await;
        let mut iv = tokio::time::interval(Duration::from_millis(TICK_MS));
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            iv.tick().await;
            let _ = flush_due(&host).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("rsi-outbox-test-{}-{}.jsonl", std::process::id(), name))
    }

    #[test]
    fn fold_events_tracks_state_transitions() {
        let text = r#"{"event":"enqueue","id":"d1:body","delivery_id":"d1","step":"body","plugin":"memory","payload":{"op":"trace.append"},"next_at":10}
{"event":"retry","id":"d1:body","attempts":1,"next_at":20}
{"event":"enqueue","id":"d1:wake","delivery_id":"d1","step":"wake","plugin":"agent-loop","payload":{},"next_at":10}
{"event":"sent","id":"d1:body"}
{"event":"dead","id":"d1:wake","attempts":30}
garbage line
{"event":"unknown","id":"d1:body"}"#;
        let m = fold_events(text);
        assert_eq!(m["d1:body"].state, ItemState::Sent);
        assert_eq!(m["d1:wake"].state, ItemState::Dead);
        assert_eq!(m["d1:wake"].attempts, 30);
    }

    #[test]
    fn backoff_is_monotonic_and_capped() {
        assert_eq!(backoff_ms(1), 2_000);
        assert_eq!(backoff_ms(2), 4_000);
        assert_eq!(backoff_ms(3), 8_000);
        assert_eq!(backoff_ms(6), 60_000);
        assert_eq!(backoff_ms(99), 60_000, "超过阶梯取上限，不溢出");
    }

    #[test]
    fn classify_send_retries_errors_and_ok_false() {
        assert_eq!(classify_send(&Ok(json!({"ok": true, "count": 1}))), SendOutcome::Sent);
        assert_eq!(classify_send(&Ok(json!({"ok": true}))), SendOutcome::Sent);
        match classify_send(&Ok(json!({"ok": false, "error": {"code": "K400", "message": "队列已满"}}))) {
            SendOutcome::Retry(r) => assert!(r.contains("队列已满"), "{r}"),
            other => panic!("ok:false 必须重试，而不是 {other:?}"),
        }
        match classify_send(&Err("K700 plugin down".into())) {
            SendOutcome::Retry(r) => assert!(r.contains("K700")),
            other => panic!("内核错误必须重试，而不是 {other:?}"),
        }
    }

    #[tokio::test]
    async fn enqueue_is_idempotent_and_retries_then_sends() {
        let path = tmp_path("retry-send");
        let _ = std::fs::remove_file(&path);
        // 同一 id 入队两次 → 只有一条（幂等）
        let id1 = enqueue_at(&path, "d-retry", "body", "s1", "memory", json!({"op": "trace.append"}));
        let id2 = enqueue_at(&path, "d-retry", "body", "s1", "memory", json!({"op": "trace.append"}));
        assert_eq!(id1, id2);
        enqueue_at(&path, "d-retry", "wake", "origin", "agent-loop", json!({"op": "queue/enqueue"}));
        assert_eq!(fold_events(&std::fs::read_to_string(&path).unwrap()).len(), 2);
        // enqueue 的 next_at 用的是真实 now_ms，测试基准取入队之后的当前时刻。
        let base = now_ms();

        // 第一次 flush（now=base）：发送端失败 → 两项都进 retry（next_at = now_ms + 2000 > base）
        let sent = flush_path_with(&path, base, |_p, _v| async { Err::<Value, String>("down".into()) }).await;
        assert_eq!(sent, 0);
        let items = fold_events(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(items["d-retry:body"].attempts, 1);
        assert_eq!(items["d-retry:body"].state, ItemState::Pending);
        let next_at = items.values().map(|it| it.next_at).max().unwrap_or(0);
        assert!(next_at > base, "退避必须把 next_at 推后");

        // 未到期（now 仍 base）→ 不重试
        let sent = flush_path_with(&path, base, |_p, _v| async { Ok::<Value, String>(json!({"ok": true})) }).await;
        assert_eq!(sent, 0);

        // 到期（now = next_at）→ 两项都成功
        let sent = flush_path_with(&path, next_at, |_p, _v| async { Ok::<Value, String>(json!({"ok": true})) }).await;
        assert_eq!(sent, 2);
        let items = fold_events(&std::fs::read_to_string(&path).unwrap());
        assert!(items.values().all(|it| it.state == ItemState::Sent));
        // 已 sent 的项不再被重发
        let sent = flush_path_with(&path, u64::MAX, |_p, _v| async { Ok::<Value, String>(json!({"ok": true})) }).await;
        assert_eq!(sent, 0);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn exhausted_attempts_become_dead() {
        let path = tmp_path("dead");
        let _ = std::fs::remove_file(&path);
        enqueue_at(&path, "d-dead", "body", "s1", "memory", json!({}));
        // 造出 attempts = MAX_ATTEMPTS-1 的 retry 事件，下一次失败即 dead。
        append_event(
            &path,
            &json!({"event":"retry","id":"d-dead:body","attempts":MAX_ATTEMPTS - 1,"next_at":0}),
        );
        let sent = flush_path_with(&path, 1_000, |_p, _v| async { Err::<Value, String>("still down".into()) }).await;
        assert_eq!(sent, 0);
        let items = fold_events(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(items["d-dead:body"].state, ItemState::Dead);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn compact_drops_expired_sent_and_garbage_keeps_pending() {
        let path = tmp_path("compact");
        let _ = std::fs::remove_file(&path);
        let now = 1_000_000_000_000u64;
        let old = now - SENT_RETAIN_MS - 1;
        let lines = [
            json!({"event":"enqueue","id":"d-old:body","delivery_id":"d-old","step":"body","plugin":"memory","payload":{},"next_at":old,"created_ms":old}).to_string(),
            json!({"event":"sent","id":"d-old:body","delivery_id":"d-old","step":"body","sent_ms":old}).to_string(),
            json!({"event":"enqueue","id":"d-new:body","delivery_id":"d-new","step":"body","plugin":"memory","payload":{},"next_at":now,"created_ms":now}).to_string(),
            json!({"event":"sent","id":"d-new:body","delivery_id":"d-new","step":"body","sent_ms":now}).to_string(),
            json!({"event":"enqueue","id":"d-pend:body","delivery_id":"d-pend","step":"body","plugin":"memory","payload":{"op":"trace.append"},"next_at":now,"created_ms":now}).to_string(),
            json!({"event":"enqueue","id":"d-dead:body","delivery_id":"d-dead","step":"body","plugin":"memory","payload":{},"next_at":old,"created_ms":old}).to_string(),
            json!({"event":"dead","id":"d-dead:body","delivery_id":"d-dead","step":"body","attempts":30,"dead_ms":now}).to_string(),
            "garbage".to_string(),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let threshold = std::fs::metadata(&path).unwrap().len() - 1;
        assert!(compact_at(&path, now, threshold), "超阈值且有可丢行 → 压缩");
        let after = std::fs::read_to_string(&path).unwrap();
        let items = fold_events(&after);
        assert!(items.get("d-old:body").is_none(), "过期 sent 必须被清掉: {after}");
        assert!(items.contains_key("d-new:body"), "窗口内 sent 保留: {after}");
        assert_eq!(items["d-pend:body"].state, ItemState::Pending, "pending 必须保留: {after}");
        assert_eq!(items["d-dead:body"].state, ItemState::Dead, "窗口内 dead 保留: {after}");
        assert!(!after.contains("garbage"), "坏行清掉: {after}");
        let _ = std::fs::remove_file(&path);
    }
}
