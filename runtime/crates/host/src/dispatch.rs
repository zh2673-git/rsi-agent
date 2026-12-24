//! 调度台（S 轮）：**在办登记表** + **异步投递** + **回执唤醒**。
//!
//! 解决的问题（PLAN.md §8.2 三条断链之二）：调度 agent 派活给任务 agent 后，
//! 对面这一轮跑完 / 出错，**只会发生在对面的 trace 里**——调度会话这边什么都不会发生。
//! 用户要的「各工作区任务/进展/完成情况自动回馈到本会话」就缺这一段。
//!
//! 本模块只做三件事，边界写死：
//!
//! 1. **登记**：`begin()` 落一条 `pending`，`set_status()` 推进到 `running/done/failed/timeout`。
//!    登记表是**进程内存**（`OnceLock<Mutex<HashMap>>`）——秒级状态，不落盘、不进看板
//!    （看板是人写的任务账，见 §8.5 最后一行）。
//! 2. **投递**：`start()` 起一个 `tokio::spawn`，里面 `spawn_blocking` 复用
//!    `agents::post_chat`（**同一个 TCP 实现，不抄第二份**——抄第二份就是第二个 bug 源，
//!    与 `instances::agent_target` 的取舍一致）。
//! 3. **回执**：投递结束后往**对接会话**（调度台↔任务 agent，`item.session_id`）的 trace
//!    写一条 `dispatch_receipt` **正文**事件；**发起方会话**只 `queue/enqueue`
//!    （`target: followup`）一条**一行指针**唤醒调度 agent（P1-A：正文不铺进主对话）。
//!
//! ★ 为什么回执之后**不能**直接发 `op:"chat"`：调度会话若正好有在途 chat，
//! `chat.rs::chat_body` 的 `session_chats.try_lock` 必返 `K409`，回执会被静默丢掉。
//! 必须走队列 + pump 串行唤醒（`queue.rs::try_spawn` / `spawn_pump` 已有的语义），
//! 这也是 §8.5 里「已评估不做」那一条的由来。
//!
//! ★ 超时是**状态**不是失败：`post_chat` 一个字节都没收到时返回 `unknown:true`（对面
//! 可能仍在跑），本模块据此记 `timeout`，回执里写明「不重试、不重派、不回落本机」。
//! 这是需求 5 的落点，改这一行之前先读 PLAN.md §8.3。

use agent_kernel_sdk::{Envelope, HostApi, PluginId};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 缺省投递预算：60 分钟。
///
/// 与 `call_agent` 的 120s 不同：那条路是**同步**的，调用方这一轮被挂住，短预算才是
/// 保护；投递是异步的，没有人等它，短预算只会把「对面还在干活」误报成失败（需求 5）。
/// v0.2.24：30 分钟实测会误杀正常长任务（lane-5191-3 在 30 分 07 秒完成，7 秒之差被判
/// K504 超时、回执丢失），放宽到 60 分钟。
pub(crate) const DEFAULT_DISPATCH_TIMEOUT_MS: u64 = 3_600_000;

/// 投递预算上限：6 小时。仍需上限——每次投递占一条 TCP 与对面一个在途许可，
/// 无上限 = 一个写错的调用可以永久占位（与 `agents::MAX_TIMEOUT_MS` 同一理由，只是更宽）。
pub(crate) const MAX_DISPATCH_TIMEOUT_MS: u64 = 21_600_000;

/// 已结束条目保留条数（超出按创建时间淘汰最旧）。在办条目**永不**淘汰。
const KEEP_FINISHED: usize = 200;

/// 回执里带多少答复正文（完整答复在目标会话的 trace 里，这里只放摘要）。
const ANSWER_PREVIEW_CHARS: usize = 800;

/// 一条投递的生命周期状态。字符串口径与 PLAN.md §8.3 的契约逐字一致
/// （`pending/running/done/failed/timeout`），前端按它上色。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Pending,
    Running,
    Done,
    Failed,
    Timeout,
}

impl Status {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Running => "running",
            Status::Done => "done",
            Status::Failed => "failed",
            Status::Timeout => "timeout",
        }
    }

    /// 未收尾（还在办）——左栏据此决定「在办」还是「已回执」。
    fn is_open(self) -> bool {
        matches!(self, Status::Pending | Status::Running)
    }

    /// T-28：**队列派生状态**——`status` 的读侧别名：`pending` 在队列语境里叫 `queued`，
    /// 其余四态逐字等于 `as_str()`。前端只看这一个键上色，不必自己翻译。
    fn queue_state(self) -> &'static str {
        match self {
            Status::Pending => "queued",
            other => other.as_str(),
        }
    }
}

/// 一次投递的登记内容。`workspace` / `origin` 都留着：左栏要显示「派给谁 / 哪个工作区」，
/// 而目标会话里没有工作区概念（那是实例属性）。
struct Delivery {
    delivery_id: String,
    agent: String,
    session_id: String,
    /// T-29：目标实例端口（stop 时向它发 /api/chat/cancel，不必再探活）。
    port: u16,
    workspace: String,
    origin_instance: String,
    origin_session: String,
    /// 可选：被派任务ID（K1），随回执与 /api/dispatch item 透传；缺省 None => null。
    task_id: Option<String>,
    /// T-28：**车道**（同车道串行、不同车道并行）。缺省 `<agent>:<session_id>`，
    /// 调用方可显式给 `lane` 把多条单子并成一条队；串行键从 (agent, session_id)
    /// 升成 (agent, lane)——每单独立会话之后，撞 K409 的根因已经不在会话键上了。
    lane: String,
    status: Status,
    /// T-28：队列派生状态，与 `status` 同口径（`queued|running|done|failed|timeout`）：
    /// `status=pending` 时它是 `queued`，其余逐字等于 `status`（前端按它上色）。
    queue_state: String,
    /// T-28：我在本车道队列里的**排位**（前面还有几单在办）；放行后归 0。
    position: usize,
    created_ms: u64,
    /// T-28：**登记序**（同毫秒内的定序）。`created_ms` 只到毫秒，同一毫秒连派两单时
    /// 相等——单靠 `created_ms <` 判「谁在前」会两单都不挡对方，串行化静默失效。
    ordinal: u64,
    /// T-28：**入队时刻**（= 登记时刻）；`wait_ms` 从它起算，与 `started_ms`（开始投递）分开。
    enqueued_ms: u64,
    /// T-28：已排队等了多久（放行那一刻定格 = started_ms - enqueued_ms）。
    wait_ms: u64,
    /// T-28：挡住我的是哪一单（本车道最早的在办 delivery_id）；没被挡即 None。
    blocked_by: Option<String>,
    /// T-29 预留：谁停的这一单（`POST /api/dispatch/stop` 写）；没被停即 None。
    stopped_by: Option<String>,
    /// ② 交接状态机（落盘 `.rsi/handoff-state.jsonl`）：`queued → running → reported → delivered`。
    /// 与 `status` 分开：status 是投递结果（pending/running/done/failed/timeout），
    /// handoff_state 是「这一单在交接链上走到哪一步」。
    handoff_state: String,
    /// P1-B②：**实际开始投递**那一刻的 epoch 毫秒；`0` = 还没开始投递
    /// （`pending` 排队中，或这一单没走到 `start()`）。与 `created_ms`（登记时刻）
    /// 分开：排队等待的时间不算「跑了多久」，耗时只能从 started_ms 起算。
    started_ms: u64,
    /// P1-B②：这一单的**墙钟预算**（`dispatch_agent` 传入的 timeout_ms；缺省
    /// `DEFAULT_DISPATCH_TIMEOUT_MS` = 3600000）。读侧据此判「是否已超预算」。
    timeout_ms: u64,
    started: Instant,
    finished: Option<Instant>,
    error: Option<Value>,
    answer: Option<String>,
}

impl Delivery {
    fn elapsed_ms(&self) -> u64 {
        let d = match self.finished {
            Some(f) => f.saturating_duration_since(self.started),
            None => self.started.elapsed(),
        };
        d.as_millis() as u64
    }

    fn to_json(&self) -> Value {
        // T-31：stale / ui_state 在快照时派生（取决于当前时间与目标 turn 文件/心跳）。
        let now = now_ms();
        let hb = latest_heartbeat(self);
        let ui = self.ui_state_with(now, hb.as_ref());
        let mut v = json!({
            "delivery_id": self.delivery_id,
            "agent": self.agent,
            "session_id": self.session_id,
            "workspace": self.workspace,
            "status": self.status.as_str(),
            "handoff_state": self.handoff_state,
            "next_action": if self.status.is_open() {
                Value::Null
            } else {
                json!(next_action(self.status.as_str()))
            },
            "elapsed_ms": self.elapsed_ms(),
            "created_ms": self.created_ms,
            // P1-B②：两个键**稳定出现**（缺值也有键，读侧不必判 undefined）。
            // started_ms=0 表示还没开始投递；timeout_ms 恒为这一单的预算。
            "started_ms": self.started_ms,
            "timeout_ms": self.timeout_ms,
            // origin 形状与 `dispatch` 入参的 `origin{instance,session}` 对齐，
            // 使「同一个对象进、同一个对象出」——前端不必记两套字段名。
            "origin": { "instance": self.origin_instance, "session": self.origin_session },
            // K2：新增字段，缺省 null；不改任何已有字段语义（读侧缺字段即 null）。
            "task_id": self.task_id.as_deref().map(Value::from).unwrap_or(Value::Null),
            // T-28：车道 + 队列派生字段。**稳定出现**（缺值也有键，读侧不必判 undefined）；
            // position 排队期间由 wait_for_turn 写，blocked_by/stopped_by 缺省 null。
            "lane": self.lane,
            "queue_state": self.queue_state,
            "position": self.position,
            "enqueued_ms": self.enqueued_ms,
            "wait_ms": self.wait_ms,
            "blocked_by": self.blocked_by.as_deref().map(Value::from).unwrap_or(Value::Null),
            "stopped_by": self.stopped_by.as_deref().map(Value::from).unwrap_or(Value::Null),
            // T-31：疑似中断判定 + 细粒度 UI 态（读侧直接渲染，前端不重算）。
            "stale": ui.0,
            "ui_state": ui.1,
        });
        // ③ 回合级心跳字段：稳定出现（无心跳即 null），读侧/看板不必判缺键。
        let (hb_at, hb_phase, hb_step, hb_tool, progressing) = match hb.as_ref() {
            Some(h) => (
                h.get("updated_ms").cloned().unwrap_or(Value::Null),
                h.get("phase").cloned().unwrap_or(Value::Null),
                h.get("step").cloned().unwrap_or(Value::Null),
                h.get("last_tool").cloned().unwrap_or(Value::Null),
                {
                    let p = h.get("progress_ms").and_then(Value::as_u64).unwrap_or(0);
                    Value::Bool(p > 0 && now.saturating_sub(p) <= heartbeat_progress_ms())
                },
            ),
            None => (Value::Null, Value::Null, Value::Null, Value::Null, Value::Null),
        };
        if let Some(obj) = v.as_object_mut() {
            obj.insert("heartbeat_at".into(), hb_at);
            obj.insert("heartbeat_phase".into(), hb_phase);
            obj.insert("heartbeat_step".into(), hb_step);
            obj.insert("heartbeat_last_tool".into(), hb_tool);
            obj.insert("progressing".into(), progressing);
        }
        if let Some(e) = &self.error {
            v["error"] = e.clone();
        }
        if let Some(a) = &self.answer {
            v["answer_preview"] = json!(truncate(a, ANSWER_PREVIEW_CHARS));
        }
        v
    }

    /// T-31：**疑似中断判据 + 细粒度 UI 态**（服务端派生；前端只投影）。
    ///
    /// 口径（设计方案 4.4）：
    /// - 已终态：`stale=false`，`ui_state=status`（done/failed/timeout）；
    /// - 排队中（pending）：`stale=false`，`ui_state=queued`——排队不是卡住；
    /// - 运行中（running）：读目标工作区最新 turn 文件：
    ///   - `paused` → `stale=false, ui_state=awaiting_user`（ask_user 等你回答，**不是**中断）；
    ///   - `done`/`failed` → `stale=false, ui_state=turn_ended`；
    ///   - `running`/`idle`/其它 → 取「最后活动时间」= max(trace 文件 mtime, turn 文件 mtime,
    ///     turn.started_at, started_ms)，超过 STALE_MS（缺省 30s）即 `stale=true`；
    ///   - 读不到 turn 文件（跨机 / 未落盘）→ `stale=false, ui_state=unknown`（不抛错、不瞎判）。
    #[cfg(test)]
    fn ui_state(&self) -> (bool, &'static str) {
        self.ui_state_at(now_ms())
    }

    /// T-31：与 [`Delivery::ui_state`] 同口径，但「现在」由调用方给（单测可注入未来时刻，
    /// 不必改文件 mtime 就能验 stale 分支）。
    #[cfg(test)]
    fn ui_state_at(&self, now: u64) -> (bool, &'static str) {
        let hb = latest_heartbeat(self);
        self.ui_state_with(now, hb.as_ref())
    }

    /// ③ 心跳优先的判定核心（`hb` 由调用方预读，避免同一次快照读两遍文件）。
    fn ui_state_with(&self, now: u64, hb: Option<&Value>) -> (bool, &'static str) {
        if !self.status.is_open() {
            return (false, self.status.as_str());
        }
        if self.status == Status::Pending {
            return (false, "queued");
        }
        // 有回合心跳就按心跳判活：活着 = active，断了 = stale。
        // 不再被 trace mtime 误导——长 LLM 调用期间 trace 不追加事件（旧判据误报 stale），
        // 空转反复读文件时 mtime 却是新的（旧判据误报 active）。
        if let Some(h) = hb {
            let ts = h.get("updated_ms").and_then(Value::as_u64).unwrap_or(0);
            if ts > 0 && now.saturating_sub(ts) <= heartbeat_stale_ms() {
                return (false, "active");
            }
            return (true, "stale");
        }
        let Some((turn, turn_mtime)) = latest_turn(&self.workspace, &self.session_id) else {
            return (false, "unknown");
        };
        match turn.get("status").and_then(Value::as_str).unwrap_or("") {
            "paused" => (false, "awaiting_user"),
            "done" | "failed" => (false, "turn_ended"),
            _ => {
                let last = last_activity_ms(self, &turn, turn_mtime);
                let stale = now.saturating_sub(last) > stale_ms();
                if stale { (true, "stale") } else { (false, "active") }
            }
        }
    }
}

/// T-31：STALE_MS（缺省 30_000；env `RSI_STALE_MS` 可覆盖，<1000 视为误配回退）。
fn stale_ms() -> u64 {
    std::env::var("RSI_STALE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n >= 1_000)
        .unwrap_or(30_000)
}

/// ③ 心跳目录候选：主进程落在 WORKSPACE_ROOT，实例显式传 RSI_HOME（代码根），
/// 两处都看一遍、取 `updated_ms` 最新的那份（同会话 id 全局唯一，不会串）。
fn heartbeat_candidates(d: &Delivery) -> Vec<std::path::PathBuf> {
    let safe: String = d
        .session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let file = format!("{safe}.json");
    let mut out = vec![
        crate::config::rsi_home().join(".rsi").join("heartbeat").join(&file),
        std::path::Path::new(&d.workspace).join(".rsi").join("heartbeat").join(&file),
    ];
    if let Ok(root) = std::env::var("WORKSPACE_ROOT") {
        if !root.trim().is_empty() {
            out.push(std::path::Path::new(&root).join(".rsi").join("heartbeat").join(&file));
        }
    }
    out
}

/// ③ 读目标会话最新的一份心跳文件（读不到 / 坏 JSON 一律跳过）。
fn latest_heartbeat(d: &Delivery) -> Option<Value> {
    let mut best: Option<(u64, Value)> = None;
    for p in heartbeat_candidates(d) {
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let ts = v.get("updated_ms").and_then(Value::as_u64).unwrap_or(0);
        if ts == 0 {
            continue;
        }
        if best.as_ref().map(|(t, _)| ts > *t).unwrap_or(true) {
            best = Some((ts, v));
        }
    }
    best.map(|(_, v)| v)
}

/// ③ 心跳缺失多久判 stale（缺省 15s；ticker 5s 一刷，容忍两次漏刷）。
fn heartbeat_stale_ms() -> u64 {
    std::env::var("RSI_HEARTBEAT_STALE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n >= 1_000)
        .unwrap_or(15_000)
}

/// ③ 心跳还在但多久没进展判「空转」（缺省 180s；覆盖一次长 LLM 调用）。
fn heartbeat_progress_ms() -> u64 {
    std::env::var("RSI_HEARTBEAT_PROGRESS_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n >= 1_000)
        .unwrap_or(180_000)
}

/// T-31：目标工作区 `.rsi/turns/` 里该会话**最新**的一个 turn 文件（按 mtime 倒序找）。
/// 只读；读不到 / 坏文件一律跳过（返回 None → 上层退化 unknown）。
fn latest_turn(workspace: &str, session_id: &str) -> Option<(Value, u64)> {
    use std::path::PathBuf;
    // 缓存：(目录, 会话) -> (命中文件, 扫描时目录 mtime)。目录新增/删除 turn 文件时 mtime 变，
    // 触发重扫；稳态只读一个文件（每 5s 轮询不扫全目录）。扫描本身必须扫**全部** turn 文件
    // 按 mtime 倒序找——旧实现只取前 40 个会漏掉更早的 paused 夹具（实测踩到）。
    static CACHE: OnceLock<Mutex<HashMap<String, (PathBuf, u64)>>> = OnceLock::new();
    let dir = std::path::Path::new(workspace).join(".rsi").join("turns");
    let dir_mtime = std::fs::metadata(&dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let key = format!("{}|{session_id}", dir.display());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = cache.lock().ok().and_then(|m| m.get(&key).cloned());
    if let Some((path, seen_dir_mtime)) = cached {
        if seen_dir_mtime == dir_mtime {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if v.get("session_id").and_then(Value::as_str) == Some(session_id) {
                        let ms = std::fs::metadata(&path)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        return Some((v, ms));
                    }
                }
            }
        }
    }
    let rd = std::fs::read_dir(&dir).ok()?;
    let mut files: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let ms = m
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis() as u64;
            Some((ms, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (ms, path) in files {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        if v.get("session_id").and_then(Value::as_str) == Some(session_id) {
            if let Ok(mut m) = cache.lock() {
                m.insert(key, (path, dir_mtime));
            }
            return Some((v, ms));
        }
    }
    None
}

/// T-31：最后活动时间 = max(started_ms, turn.started_at, turn 文件 mtime, 该会话 trace mtime)。
/// trace 候选路径覆盖主实例（`<workspace>/runtime/plugins/memory/data/traces`）与
/// 命名实例（`<workspace>/runtime/.instances/<agent>/...`、`<WORKSPACE_ROOT>/runtime/.instances/...`）。
fn last_activity_ms(d: &Delivery, turn: &Value, turn_mtime: u64) -> u64 {
    let mut last = d.started_ms.max(turn_mtime);
    if let Some(s) = turn.get("started_at").and_then(Value::as_u64) {
        last = last.max(s);
    }
    let safe: String = d
        .session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let mut cands: Vec<std::path::PathBuf> = vec![
        std::path::Path::new(&d.workspace)
            .join("runtime/plugins/memory/data/traces")
            .join(format!("{safe}.jsonl")),
        std::path::Path::new(&d.workspace)
            .join("runtime/.instances")
            .join(&d.agent)
            .join("memory/traces")
            .join(format!("{safe}.jsonl")),
    ];
    if let Ok(root) = std::env::var("WORKSPACE_ROOT") {
        cands.push(
            std::path::Path::new(&root)
                .join("runtime/.instances")
                .join(&d.agent)
                .join("memory/traces")
                .join(format!("{safe}.jsonl")),
        );
    }
    for p in cands {
        if let Ok(m) = std::fs::metadata(&p) {
            if let Ok(t) = m.modified() {
                if let Ok(dur) = t.duration_since(UNIX_EPOCH) {
                    last = last.max(dur.as_millis() as u64);
                }
            }
        }
    }
    last
}

/// 投递计划：`agents.rs` 校验完参数、解析完端口后交给本模块的**自包含**快照。
///
/// 为什么不让本模块自己去 `instances::agent_target` 再解析一次：解析要探活（1.5s 读超时），
/// 而 `dispatch` 必须**当场**告诉调用方「目标在线与否」（K404 + hint）。解析在调用方做一次，
/// 这里只拿结果，避免同一件事两处判据。
pub(crate) struct DispatchPlan {
    pub port: u16,
    pub agent: String,
    pub session_id: String,
    pub message: String,
    pub timeout_ms: u64,
    pub workspace: String,
    pub origin_instance: String,
    pub origin_session: String,
    /// K1：可选任务ID，从 dispatch_agent 入参一路透传到 Delivery 与回执。
    pub task_id: Option<String>,
    /// T-28：**车道**。同车道串行、不同车道并行；空串 = 用缺省（见 [`DispatchPlan::lane`]）。
    pub lane: String,
}

impl DispatchPlan {
    /// T-28：车道名，空串时缺省取 `<agent>:<session_id>`。
    ///
    /// 为什么缺省不是常量（如 "default"）：那样所有单子挤一条队，并行度归零；
    /// 也不该是 `<agent>` 一个名字——同一目标的不同会话本来就互不相干。
    pub(crate) fn lane(&self) -> String {
        let l = self.lane.trim();
        if l.is_empty() {
            format!("{}:{}", self.agent, self.session_id)
        } else {
            l.to_string()
        }
    }
}

fn registry() -> &'static Mutex<HashMap<String, Delivery>> {
    static REG: OnceLock<Mutex<HashMap<String, Delivery>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `dlv-<毫秒>-<序号>`：毫秒段让人一眼看出派活时刻（左栏「已 N 分钟」的口径来源），
/// 序号段保证同一毫秒内的并发投递不撞号。
fn next_delivery_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("dlv-{}-{}", now_ms(), SEQ.fetch_add(1, Ordering::Relaxed))
}

/// T-28：**登记序**（全局单调）。`created_ms` 只到毫秒——同一毫秒连派两单时它相等，
/// 于是「谁在前」无从判定、串行化静默失效。队列排位必须有一个不受时钟粒度影响的键。
fn next_ordinal() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// T-28：**预分配**投递号。缺省会话键是 `lane-<投递号后 6 位>`，`dispatch_op` 必须先
/// 拿到号才能拼 plan，故把这个动作单独暴露出来（`begin_with_id` 接住这个号）。
pub(crate) fn reserve_id() -> String {
    next_delivery_id()
}

/// 字符级截断（不按字节切，避免把多字节字符切成乱码）。
fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// 落一条 `pending` 登记，返回 `delivery_id`（`dispatch` 的响应体里要用）。
///
/// T-28：生产路径已改走 [`begin_with_id`]（缺省会话键要从预分配的投递号派生），
/// 这里只剩单测在用——`cfg(test)` 免得非测试构建报 dead_code。
#[cfg(test)]
pub(crate) fn begin(plan: &DispatchPlan) -> String {
    begin_with_id(plan, next_delivery_id())
}

/// T-28：与 [`begin`] 同，只是投递号由调用方**预分配**——缺省会话键（`lane-<后 6 位>`）
/// 要从投递号派生，`dispatch_op` 只能先把号拿到手再拼 plan。
pub(crate) fn begin_with_id(plan: &DispatchPlan, delivery_id: String) -> String {
    let d = Delivery {
        delivery_id: delivery_id.clone(),
        agent: plan.agent.clone(),
        session_id: plan.session_id.clone(),
        port: plan.port,
        workspace: plan.workspace.clone(),
        origin_instance: plan.origin_instance.clone(),
        origin_session: plan.origin_session.clone(),
        task_id: plan.task_id.clone(),
        lane: plan.lane(),
        status: Status::Pending,
        // T-28：刚登记 = 排队中（queue_state 与 status 同口径，pending → queued）。
        queue_state: "queued".to_string(),
        position: 0,
        created_ms: now_ms(),
        ordinal: next_ordinal(),
        enqueued_ms: now_ms(),
        wait_ms: 0,
        blocked_by: None,
        stopped_by: None,
        handoff_state: "queued".to_string(),
        // P1-B②：登记时还没开始投递 → 0；预算原样从 plan 带过来（agents.rs 已按
        // DEFAULT_DISPATCH_TIMEOUT_MS / MAX_DISPATCH_TIMEOUT_MS 归一）。
        started_ms: 0,
        timeout_ms: plan.timeout_ms,
        started: Instant::now(),
        finished: None,
        error: None,
        answer: None,
    };
    if let Ok(mut map) = registry().lock() {
        map.insert(delivery_id.clone(), d);
    }
    // v0.2.17：交接单正文落人话账（`.rsi/dispatch-transcript.jsonl`）。此前只存在于
    // 目标会话 trace 里，调度台/看板都读不到「我到底派了什么」；此处落一份原文。
    append_transcript(json!({
        "ts": now_ms(),
        "kind": "handoff",
        "task_id": plan.task_id,
        "delivery_id": delivery_id,
        "from": "调度台",
        "to": plan.agent,
        "session_id": plan.session_id,
        "workspace": plan.workspace,
        // 任务实例目录是编译期锚点（runtime/.instances），board.py 不知道这个路径；
        // 写进交接单让 CLI 的 activity 子命令能直接定位任务会话 trace。
        "instances_root": crate::instances::instances_root().display().to_string(),
        "text": plan.message,
    }));
    append_inflight(json!({
        "event": "open",
        "delivery_id": delivery_id,
        "agent": plan.agent.clone(),
        "session_id": plan.session_id.clone(),
        "workspace": plan.workspace.clone(),
        "origin_instance": plan.origin_instance.clone(),
        "origin_session": plan.origin_session.clone(),
        "task_id": plan.task_id.clone(),
        "timeout_ms": plan.timeout_ms,
        "lane": plan.lane(),
        "created_ms": now_ms(),
    }));
    // ② 交接状态机：登记即 queued。
    append_handoff_state(&delivery_id, "queued", None);
    delivery_id
}

/// 推进状态。**未知 id 静默忽略**——投递是异步的，一个已经被淘汰/从未登记的 id
/// 不该让 spawned 任务 panic（panic 会把回执整段丢掉，用户以为没派活）。
pub(crate) fn set_status(
    delivery_id: &str,
    status: Status,
    error: Option<Value>,
    answer: Option<String>,
) {
    let Ok(mut map) = registry().lock() else {
        return;
    };
    let Some(d) = map.get_mut(delivery_id) else {
        return;
    };
    d.status = status;
    // T-28：queue_state 与 status 同口径（pending → queued），一并推进。
    d.queue_state = status.queue_state().to_string();
    // P1-B②：`pending → running` 这一跳就是「实际开始投递」的那一刻（同目标排队已结束），
    // 只在第一次进入 running 时盖章；后续 done/failed/timeout 不覆盖它。
    if status == Status::Running && d.started_ms == 0 {
        d.started_ms = now_ms();
        append_inflight(json!({
            "event": "running",
            "delivery_id": delivery_id,
            "started_ms": d.started_ms,
        }));
        // ② 交接状态机：开始投递 = running。
        let ev = handoff_state_line(delivery_id, "running", &d.agent, &d.session_id, d.task_id.as_deref(), &d.lane, None);
        persist_handoff_state(&ev);
        d.handoff_state = "running".to_string();
    }
    // T-28：只要离开 pending 就是「离队」——排位归 0、不再被谁挡住，
    // 等待时长定格为 started_ms - enqueued_ms（没开始投递过就按现在算）。
    if !matches!(status, Status::Pending) {
        d.position = 0;
        d.blocked_by = None;
        let anchor_ms = if d.started_ms > 0 { d.started_ms } else { now_ms() };
        d.wait_ms = anchor_ms.saturating_sub(d.enqueued_ms);
    }
    if let Some(e) = error {
        d.error = Some(e);
    }
    if let Some(a) = answer {
        d.answer = Some(a);
    }
    if !status.is_open() {
        d.finished = Some(Instant::now());
        // BUG-3：终态立即落盘，不等进程退出（否则重启后查不到这条派活的结果）。
        persist_delivery(d);
        append_inflight(json!({
            "event": "close",
            "delivery_id": delivery_id,
            "status": status.as_str(),
            "finished_ms": now_ms(),
        }));
        // ② 交接状态机：结果已定 = reported（结果 status + 下一步建议动作放 detail；
        // delivered 由 outbox 回执送达后写）。
        let detail = json!({
            "status": status.as_str(),
            "next_action": next_action(status.as_str()),
        });
        let ev = handoff_state_line(
            delivery_id,
            "reported",
            &d.agent,
            &d.session_id,
            d.task_id.as_deref(),
            &d.lane,
            Some(detail),
        );
        persist_handoff_state(&ev);
        if d.handoff_state != "delivered" {
            d.handoff_state = "reported".to_string();
        }
    }
    // 淘汰最旧的已结束条目；在办条目一条都不动（否则用户看不到正在跑的活）。
    let mut closed: Vec<(u64, String)> = map
        .values()
        .filter(|d| !d.status.is_open())
        .map(|d| (d.created_ms, d.delivery_id.clone()))
        .collect();
    if closed.len() > KEEP_FINISHED {
        closed.sort();
        let drop_n = closed.len() - KEEP_FINISHED;
        for (_, id) in closed.into_iter().take(drop_n) {
            map.remove(&id);
        }
    }
}

/// 在办快照（`inflight` op 与 `GET /api/dispatch` 的唯一数据源）。
///
/// 排序：**在办的排前面**（用户最关心还在跑的），同组内按创建时间**倒序**（新的在上）。
/// 这个顺序是前端「在办区块」的显示顺序，不在这里排的话前端还得排第二遍。
pub(crate) fn snapshot(origin_session: Option<&str>, limit: usize) -> Vec<Value> {
    let Ok(map) = registry().lock() else {
        return Vec::new();
    };
    let mut items: Vec<&Delivery> = map
        .values()
        .filter(|d| match origin_session {
            // 空串 = 不过滤（`inflight` 不带参数时列全部在办）。
            Some(s) if !s.trim().is_empty() => d.origin_session == s,
            _ => true,
        })
        .collect();
    items.sort_by(|a, b| {
        let key = |d: &Delivery| (d.status.is_open(), d.created_ms);
        // open=true 排前面 → 用 reverse 比较实现「true 优先」。
        key(b).cmp(&key(a))
    });
    items.into_iter().take(limit.max(1)).map(Delivery::to_json).collect()
}

/// 0.3.2：极简调度状态（在办任务 + 最近回执）——给「仅本轮」上下文的调度台用。
///
/// 为什么需要：用户切到「仅本轮」后，调度台看不到历史对话，派过什么、回执说了什么
/// 全丢了（「失忆」）。这里从内存登记表 + 落盘账拼一段极简事实（任务号/目标/状态/
/// 回执摘要），由 host 作为 `context_note` 追加到 system 尾部——不落库、不进 trace，
/// 只在 dispatch 模式且 context_mode=none 时注入。只读账本，不探活、不发请求。
pub(crate) fn minimal_state_note(origin_session: &str) -> String {
    let open: Vec<Value> = snapshot(Some(origin_session), 12)
        .into_iter()
        .filter(|it| matches!(it.get("status").and_then(Value::as_str), Some("pending") | Some("running")))
        .collect();
    // 回执账本不直接带 origin_session：用 deliveries 账把 delivery_id 映射回发起会话。
    let root = std::path::Path::new(&ledger_root()).join(".rsi");
    let mut origin_of: HashMap<String, String> = HashMap::new();
    for v in read_jsonl(&root.join("dispatch-deliveries.jsonl")) {
        if let (Some(id), Some(orig)) = (
            v.get("delivery_id").and_then(Value::as_str),
            v.get("origin_session").and_then(Value::as_str),
        ) {
            if !orig.trim().is_empty() {
                origin_of.insert(id.to_string(), orig.to_string());
            }
        }
    }
    let mut receipts: Vec<Value> = read_jsonl(&root.join("dispatch-transcript.jsonl"))
        .into_iter()
        .filter(|v| {
            v.get("kind").and_then(Value::as_str) == Some("receipt")
                && v.get("delivery_id")
                    .and_then(Value::as_str)
                    .and_then(|id| origin_of.get(id))
                    .map(|o| o == origin_session)
                    .unwrap_or(false)
        })
        .collect();
    receipts.sort_by_key(|v| v.get("ts").and_then(Value::as_u64).unwrap_or(0));
    // 取最近 3 条（按时间倒序）。
    if receipts.len() > 3 {
        let start = receipts.len() - 3;
        receipts.drain(..start);
    }
    receipts.reverse();
    format_state_note(&open, &receipts)
}

/// 纯函数：把在办快照与最近回执拼成紧凑文本（无内容 → 空串，调用方不注入空段）。
fn format_state_note(open: &[Value], recent_receipts: &[Value]) -> String {
    let mut out = String::new();
    if !open.is_empty() {
        out.push_str("在办任务：\n");
        for it in open {
            let tid = it.get("task_id").and_then(Value::as_str).unwrap_or("");
            let agent = it.get("agent").and_then(Value::as_str).unwrap_or("?");
            let status = it.get("status").and_then(Value::as_str).unwrap_or("?");
            let secs = it.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0) as f64 / 1000.0;
            out.push_str(&format!(
                "- {}（{}，{}，{:.0}s）delivery_id={} session={}\n",
                if tid.trim().is_empty() { "未关联任务卡" } else { tid.trim() },
                agent,
                status,
                secs,
                it.get("delivery_id").and_then(Value::as_str).unwrap_or(""),
                it.get("session_id").and_then(Value::as_str).unwrap_or(""),
            ));
        }
    }
    if !recent_receipts.is_empty() {
        out.push_str("最近回执：\n");
        for v in recent_receipts {
            let tid = v.get("task_id").and_then(Value::as_str).unwrap_or("");
            let agent = v.get("from").and_then(Value::as_str).unwrap_or("?");
            let status = v.get("status").and_then(Value::as_str).unwrap_or("?");
            let text = v.get("text").and_then(Value::as_str).unwrap_or("");
            let brief: String = text.chars().take(240).collect();
            out.push_str(&format!(
                "- {}（{}，{}）：{}\n",
                if tid.trim().is_empty() { "未关联任务卡" } else { tid.trim() },
                agent,
                status,
                brief.split_whitespace().collect::<Vec<_>>().join(" "),
            ));
        }
    }
    out.trim_end().to_string()
}

/// T-28：**车道视图**（`GET /api/dispatch` 的 `lanes[]`）。每条车道一行：谁在跑、
/// 后面排了几个、排队最久等了多久。与 `items` 同源（同一份 registry）——读侧不必
/// 自己把 items 按 lane 分组再算排位，也就不会出现「前端算的队首和后台判的队首不同」。
pub(crate) fn lanes() -> Vec<Value> {
    let Ok(map) = registry().lock() else {
        return Vec::new();
    };
    let mut by_lane: HashMap<&str, Vec<&Delivery>> = HashMap::new();
    for d in map.values() {
        if d.status.is_open() {
            by_lane.entry(d.lane.as_str()).or_default().push(d);
        }
    }
    let mut out: Vec<Value> = by_lane
        .into_iter()
        .map(|(lane, mut items)| {
            items.sort_by_key(|d| d.ordinal);
            let running = items.iter().filter(|d| d.status == Status::Running).count();
            json!({
                "lane": lane,
                "open": items.len(),
                "running": running,
                "queued": items.len() - running,
                // head = 本车道的队首（谁在跑 / 谁下一个跑）；空车道不出现在这里。
                "head": items.first().map(|d| d.delivery_id.clone()),
                "items": items.iter().map(|d| d.delivery_id.clone()).collect::<Vec<_>>(),
                "wait_ms": items.iter().map(|d| d.wait_ms).max().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let k = |v: &Value| v["lane"].as_str().unwrap_or("").to_string();
        k(a).cmp(&k(b))
    });
    out
}

/// T-28：**同车道串行化**——本车道里排在我前面（登记序更早）的在办投递没结束就等着。
///
/// 串行键从 (agent, session_id) 升成 (agent, lane)：每单已有独立会话之后，同会话不再
/// 意味着「同一串活」；反过来同一车道可以横跨多个会话（调度台显式指定 lane）。
/// 定序用 `ordinal` 而不是 `created_ms`：毫秒粒度下同一毫秒连派两单会判不出先后，
/// 串行化静默失效（正是「连派两单打同一个会话」那个场景）。
///
/// 阻塞期间把 `position`（前面还有几单）/ `blocked_by`（挡住我的那单）/ `wait_ms`
/// 写回自己的登记项——左栏据此显示「排队第 N 位，等 dlv-xxx」，不必自己算排位。
/// 只看 registry，不探活、不改状态。返回 false 表示我自己被淘汰（取消），调用方应直接结束。
pub(crate) async fn wait_for_turn(agent: &str, lane: &str, my_delivery_id: &str) -> bool {
    // ② 排队状态落盘：只在排位/挡我的那单变化时写一次（不随 250ms 轮询刷账）。
    let mut last_queued: Option<(usize, Option<String>)> = None;
    loop {
        let (blocker, position) = {
            let Ok(mut map) = registry().lock() else { return true };
            let Some(mine) = map.get(my_delivery_id) else { return false };
            // T-29：排队期间被 stop（已标 failed）→ 不再放行，直接让调用方收尾。
            if mine.status != Status::Pending {
                return false;
            }
            let (my_ordinal, my_enqueued) = (mine.ordinal, mine.enqueued_ms);
            // 本车道里排在我前面的在办单子，按登记序排：最早的那一单挡我。
            let mut ahead: Vec<(u64, String)> = map
                .values()
                .filter(|d| {
                    d.delivery_id != my_delivery_id
                        && d.status.is_open()
                        && d.ordinal < my_ordinal
                        && d.agent == agent
                        && d.lane == lane
                })
                .map(|d| (d.ordinal, d.delivery_id.clone()))
                .collect();
            ahead.sort();
            let position = ahead.len();
            let blocker = ahead.first().map(|(_, id)| id.clone());
            if let Some(m) = map.get_mut(my_delivery_id) {
                m.position = position;
                m.blocked_by = blocker.clone();
                m.wait_ms = now_ms().saturating_sub(my_enqueued);
            }
            (blocker, position)
        };
        if blocker.is_none() { return true; }
        if last_queued.as_ref() != Some(&(position, blocker.clone())) {
            append_handoff_state(
                my_delivery_id,
                "queued",
                Some(json!({
                    "position": position,
                    "blocked_by": blocker,
                    "lane": lane,
                })),
            );
            set_registry_handoff_state(my_delivery_id, "queued");
            last_queued = Some((position, blocker.clone()));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// T-30：本车道里排在我前面的在办单（与 `wait_for_turn` 同一判据）：
/// `(前面几单, 最早挡我的那单)`。只读登记表，不写排位（排位仍由 `wait_for_turn` 写）。
fn lane_ahead(agent: &str, lane: &str, my_delivery_id: &str) -> (usize, Option<String>) {
    let Ok(map) = registry().lock() else { return (0, None) };
    let Some(mine) = map.get(my_delivery_id) else { return (0, None) };
    let mut ahead: Vec<(u64, String)> = map
        .values()
        .filter(|d| {
            d.delivery_id != my_delivery_id
                && d.status.is_open()
                && d.ordinal < mine.ordinal
                && d.agent == agent
                && d.lane == lane
        })
        .map(|d| (d.ordinal, d.delivery_id.clone()))
        .collect();
    ahead.sort();
    (ahead.len(), ahead.first().map(|(_, id)| id.clone()))
}

/// T-30：**决策事件落盘**（`.rsi/dispatch-queue.jsonl`，append-only 一行一事件）。
/// 与 `dispatch-deliveries.jsonl` 分开：那边是「一单一行」的终态账，这里是在办过程流水。
fn persist_decision(ev: &Value) {
    let root = std::env::var("WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
    let path = std::path::Path::new(&root).join(".rsi/dispatch-queue.jsonl");
    let _guard = append_lock().lock();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", ev);
    } else {
        tracing::warn!(target: "dispatch", "决策事件落盘失败");
    }
}

/// T-30：写一条 `dispatch_decision`（文件 + 调度台会话 trace）。
/// 字段口径见设计方案 4.2；`blocked_by` 恒为数组（缺省空数组）。
pub(crate) async fn emit_decision(
    host: Option<Arc<dyn HostApi>>,
    delivery_id: &str,
    action: &str,
    reason: &str,
    actor: &str,
    position: usize,
    blocked_by: Option<&str>,
) {
    let (ev, origin) = {
        let Ok(map) = registry().lock() else { return };
        let Some(d) = map.get(delivery_id) else { return };
        (
            json!({
                "type": "dispatch_decision",
                "ts": now_ms(),
                "delivery_id": d.delivery_id,
                "action": action,
                "reason": reason,
                "lane": d.lane,
                "position": position,
                "blocked_by": blocked_by.map(|s| vec![s.to_string()]).unwrap_or_default(),
                "task_id": d.task_id,
                "session_id": d.session_id,
                "actor": actor,
            }),
            d.origin_session.clone(),
        )
    };
    persist_decision(&ev);
    if let Some(h) = host {
        if !origin.trim().is_empty() {
            if let Err(e) = h
                .call_plugin(Envelope::new(
                    PluginId::new("memory"),
                    json!({ "op": "trace.append", "session_id": origin, "events": [ev] }),
                ))
                .await
            {
                tracing::warn!("决策事件写入调度会话 trace 失败（会话 {origin}）: {e}");
            }
        }
    }
}

/// T-30：派发在**登记前**被拒（K404 等）——没有 Delivery 可依，单独出事件。
pub(crate) async fn emit_reject(
    host: Option<Arc<dyn HostApi>>,
    origin_session: &str,
    workspace: &str,
    target: &str,
    reason: &str,
) {
    let ev = json!({
        "type": "dispatch_decision",
        "ts": now_ms(),
        "delivery_id": Value::Null,
        "action": "reject",
        "reason": reason,
        "lane": "",
        "position": 0,
        "blocked_by": Vec::<String>::new(),
        "task_id": Value::Null,
        "session_id": "",
        "actor": "dispatch",
        "workspace": workspace,
        "target": target,
    });
    persist_decision(&ev);
    if let Some(h) = host {
        if !origin_session.trim().is_empty() {
            if let Err(e) = h
                .call_plugin(Envelope::new(
                    PluginId::new("memory"),
                    json!({ "op": "trace.append", "session_id": origin_session, "events": [ev] }),
                ))
                .await
            {
                tracing::warn!("reject 决策事件写入调度会话 trace 失败: {e}");
            }
        }
    }
}

/// T-29：这一单还在办吗（登记表里不存在或已终态都算 false）。
pub(crate) fn is_open(delivery_id: &str) -> bool {
    registry()
        .lock()
        .ok()
        .and_then(|m| m.get(delivery_id).map(|d| d.status.is_open()))
        .unwrap_or(false)
}

/// T-29：停止前查一单的去向：`(端口, agent, 会话, 状态串)`。不存在返回 None。
pub(crate) fn stop_target(delivery_id: &str) -> Option<(u16, String, String, &'static str)> {
    let map = registry().lock().ok()?;
    let d = map.get(delivery_id)?;
    Some((d.port, d.agent.clone(), d.session_id.clone(), d.status.as_str()))
}

/// T-29：记录「谁停的」。只改这一个字段——状态推进仍走 `set_status`（保证终态落盘/淘汰同口径）。
pub(crate) fn mark_stopped(delivery_id: &str, by: &str) -> bool {
    let Ok(mut map) = registry().lock() else { return false };
    let Some(d) = map.get_mut(delivery_id) else { return false };
    d.stopped_by = Some(by.to_string());
    true
}

/// v0.2.17：追加写 `.rsi/dispatch-*.jsonl` 的进程内互斥锁。
/// 多个投递收尾/派发并发写同一文件时，各自 open+write 会在 Windows 上交错成半行
/// （测试并行跑时实测出现过花掉的行）；一把锁串行化三次 append，保证一行一条完整 JSON。
fn append_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 台账根目录：生产用 WORKSPACE_ROOT；单测隔离到临时目录，避免 cargo test 继承
/// 宿主 WORKSPACE_ROOT 时把单测夹具（worker-a / t-*）写进真实 `.rsi/` 台账。
pub(crate) fn ledger_root() -> String {
    if cfg!(test) {
        if let Ok(p) = std::env::var("RSI_TEST_LEDGER_DIR") {
            if !p.trim().is_empty() {
                return p;
            }
        }
        return std::env::temp_dir()
            .join("rsi-dispatch-test-ledger")
            .to_string_lossy()
            .into_owned();
    }
    std::env::var("WORKSPACE_ROOT").unwrap_or_else(|_| ".".into())
}

/// 投递终态落盘（`.rsi/dispatch-deliveries.jsonl`，只追加）。
fn append_delivery_line(line: Value) {
    let path = std::path::Path::new(&ledger_root()).join(".rsi/dispatch-deliveries.jsonl");
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _guard = append_lock().lock();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", line);
    } else {
        tracing::warn!(target: "dispatch", "投递终态落盘失败");
    }
}

/// BUG-3：投递终态落盘（`.rsi/dispatch-deliveries.jsonl`，只追加）。
///
/// 进程内存登记表重启即失；落盘让「这条派活的最终状态/时间」可事后核对，
/// 也是 board.py stale 标注判定「最近有无回执」的数据源之一。失败只 warn，不影响主流程。
fn persist_delivery(d: &Delivery) {
    let line = json!({
        "delivery_id": d.delivery_id,
        "agent": d.agent,
        "session_id": d.session_id,
        "workspace": d.workspace,
        "origin_session": d.origin_session,
        "task_id": d.task_id,
        "status": d.status.as_str(),
        "created_ms": d.created_ms,
        // P1-B②：落盘也带这两个字段。旧 jsonl 行没有它们 → 读侧按「缺键兜底」处理
        // （started_ms 缺 = 0/未知，timeout_ms 缺 = 默认铁闸），绝不整行丢弃。
        "started_ms": d.started_ms,
        "timeout_ms": d.timeout_ms,
        "finished_ms": d.finished.map(|_| now_ms()),
        "error": d.error,
    });
    append_delivery_line(line);
}

/// 在办投递事件账（open / running / close，只追加）：主宿主重启后由
/// recover_inflight 重放，补中断回执并唤醒调度会话（不再静默丢单）。
fn append_inflight(entry: Value) {
    let path = std::path::Path::new(&ledger_root()).join(".rsi/dispatch-inflight.jsonl");
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _guard = append_lock().lock();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", entry);
    } else {
        tracing::warn!(target: "dispatch", "在办投递账落盘失败");
    }
}

/// v0.2.17：**人话交接账**（`.rsi/dispatch-transcript.jsonl`，只追加一行一条）。
///
/// 为什么单独一本账：`dispatch-deliveries.jsonl` 只有 id/状态/时间，**不存正文**——
/// 调度台派了什么、对面回了什么，此前只存在于目标会话的 trace 里，调度台读不到，
/// 「把关任务 agent 做没做对」缺了原料。本账把两段人话直接落盘：
///   - `kind=handoff`：受理派单时写（交接单正文 = `plan.message`）；
///   - `kind=receipt`：投递收尾时写（答复正文或错误原因）；
///   - `kind=progress` / `error`：预留，读侧一律透传。
/// 字段：`ts / kind / task_id / delivery_id / from / to / session_id / text`
/// （receipt 另带 `status / elapsed_ms / error`；handoff 另带 `workspace / instances_root`）。
///
/// 失败只 warn 不阻断投递：交接账是观测面，不是投递的必要条件。
fn append_transcript(entry: Value) {
    let path = std::path::Path::new(&ledger_root()).join(".rsi/dispatch-transcript.jsonl");
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _guard = append_lock().lock();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{}", entry);
    } else {
        tracing::warn!(target: "dispatch", "人话交接账落盘失败");
    }
}

/// ② 交接状态事件行（`delivery_id` 维度的状态迁移；append-only 一行一条）。
fn handoff_state_line(
    delivery_id: &str,
    state: &str,
    agent: &str,
    session_id: &str,
    task_id: Option<&str>,
    lane: &str,
    detail: Option<Value>,
) -> Value {
    let mut ev = json!({
        "ts": now_ms(),
        "delivery_id": delivery_id,
        "state": state,
        "agent": agent,
        "session_id": session_id,
        "task_id": task_id,
        "lane": lane,
    });
    if let Some(d) = detail {
        ev["detail"] = d;
    }
    ev
}

/// 交接状态账超过该大小触发压缩（每单只留最新一行）。
const HANDOFF_COMPACT_BYTES: u64 = 256 * 1024;
/// 终态（delivered/interrupted/unroutable/dead）保留窗口：过期即从状态账清掉，
/// 未终结态（queued/running/reported）永远保留。没有这个过期，上界仍随 delivery 数增长。
const HANDOFF_TERMINAL_RETAIN_MS: u64 = 30 * 24 * 60 * 60 * 1000;

fn handoff_state_is_terminal(state: &str) -> bool {
    matches!(state, "delivered" | "interrupted" | "unroutable" | "dead")
}

/// 压缩 `.rsi/handoff-state.jsonl`：每个 delivery 只保留最后一条状态行（读侧只关心最新状态），
/// 终态超过 `HANDOFF_TERMINAL_RETAIN_MS` 后丢弃；只有确实丢了行（历史/坏行/过期终态）才重写，
/// 避免文件压不下来后每次 persist 都整份重写（压缩抖动）。tmp + rename 原子替换。
fn compact_handoff_state_at(path: &std::path::Path, now: u64, threshold: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if meta.len() < threshold { return false; }
    let _guard = append_lock().lock();
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    let mut latest: HashMap<String, (String, String, u64)> = HashMap::new(); // id -> (state, line, ts)
    let mut order: Vec<String> = Vec::new();
    let mut dropped = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            dropped = true;
            continue;
        };
        let Some(id) = v.get("delivery_id").and_then(Value::as_str) else {
            dropped = true;
            continue;
        };
        let state = v.get("state").and_then(Value::as_str).unwrap_or("").to_string();
        let ts = v.get("ts").and_then(Value::as_u64).unwrap_or(0);
        if latest.contains_key(id) {
            dropped = true; // 历史状态行被最新行取代
        } else {
            order.push(id.to_string());
        }
        latest.insert(id.to_string(), (state, line.to_string(), ts));
    }
    let mut out = String::new();
    for id in &order {
        let Some((state, line, ts)) = latest.get(id) else { continue };
        if handoff_state_is_terminal(state) && now.saturating_sub(*ts) > HANDOFF_TERMINAL_RETAIN_MS {
            dropped = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !dropped {
        return false; // 没有可丢的行：不重写，避免阈值附近每次 persist 都整份重写
    }
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        tracing::info!(target: "dispatch", path = %path.display(), "handoff-state 已压缩为每单最新状态");
        true
    } else {
        let _ = std::fs::remove_file(&tmp);
        false
    }
}

/// ② 交接状态落盘（`.rsi/handoff-state.jsonl`，追加写；超阈值自动压缩）。失败只 warn，不阻断投递。
fn persist_handoff_state(ev: &Value) {
    let path = std::path::Path::new(&ledger_root()).join(".rsi/handoff-state.jsonl");
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    {
        let _guard = append_lock().lock();
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{}", ev);
        } else {
            tracing::warn!(target: "dispatch", "交接状态落盘失败");
        }
    }
    compact_handoff_state_at(&path, now_ms(), HANDOFF_COMPACT_BYTES);
}

/// ② 交接状态落盘（按登记表补全 agent/session/task/lane；登记表无此单时字段留空）。
pub(crate) fn append_handoff_state(delivery_id: &str, state: &str, detail: Option<Value>) {
    let info = registry().lock().ok().and_then(|m| {
        m.get(delivery_id).map(|d| {
            (d.agent.clone(), d.session_id.clone(), d.task_id.clone(), d.lane.clone())
        })
    });
    let (agent, session_id, task_id, lane) = info.unwrap_or_default();
    let ev = handoff_state_line(delivery_id, state, &agent, &session_id, task_id.as_deref(), &lane, detail);
    persist_handoff_state(&ev);
}

/// ② 交接状态落盘（字段由调用方给——重启恢复路径登记表里没有这一单）。
pub(crate) fn append_handoff_state_fields(
    delivery_id: &str,
    state: &str,
    agent: &str,
    session_id: &str,
    task_id: Option<&str>,
    lane: &str,
    detail: Option<Value>,
) {
    let ev = handoff_state_line(delivery_id, state, agent, session_id, task_id, lane, detail);
    persist_handoff_state(&ev);
}

/// ② 更新登记表里的交接状态（不存在则忽略；不动落盘账，落盘走 `append_handoff_state`）。
fn set_registry_handoff_state(delivery_id: &str, state: &str) {
    if let Ok(mut map) = registry().lock() {
        if let Some(d) = map.get_mut(delivery_id) {
            d.handoff_state = state.to_string();
        }
    }
}

/// ② outbox 两步回执都送达后回调：登记项推进到 `delivered` + 落盘状态迁移。
pub(crate) fn record_delivered(delivery_id: &str) {
    let mut need = true;
    if let Ok(mut map) = registry().lock() {
        if let Some(d) = map.get_mut(delivery_id) {
            if d.handoff_state == "delivered" {
                need = false;
            }
            d.handoff_state = "delivered".to_string();
        }
    }
    if need {
        append_handoff_state(delivery_id, "delivered", None);
    }
}

/// ② outbox 重试耗尽后回调：交接状态推进到 `dead`（回执永久未送达，留审计）。
pub(crate) fn record_delivery_dead(delivery_id: &str, step: &str) {
    let mut need = true;
    if let Ok(mut map) = registry().lock() {
        if let Some(d) = map.get_mut(delivery_id) {
            if d.handoff_state == "dead" {
                need = false;
            }
            d.handoff_state = "dead".to_string();
        }
    }
    if need {
        append_handoff_state(delivery_id, "dead", Some(json!({ "step": step })));
    }
}

/// 起投递任务：**立即返回**，真正往返在 `tokio::spawn` 里。

///
/// `host` 用于回执写 trace 与唤醒队列；拿不到 `host` 时（插件未 init）只登记不唤醒——
/// 宁可少一次唤醒，也不要凭空造一条「看起来跑完了」的回执。
pub(crate) fn start(host: Option<Arc<dyn HostApi>>, delivery_id: String, plan: DispatchPlan) {
    tokio::spawn(async move {
        // T-28：车道在拆包**之前**算好（拆包带 `..` 后 plan 已被部分移动）；
        // 缺省 `<agent>:<session_id>`，调用方显式给了就用它。
        let lane = plan.lane();
        let DispatchPlan {
            port,
            agent,
            session_id,
            message,
            timeout_ms,
            origin_session,
            ..
        } = plan;
        // T-30：入队可见——同车道已有更早的在办单时先写一条 queue 决策（文件 + 调度台 trace）。
        let (ahead, blocker) = lane_ahead(&agent, &lane, &delivery_id);
        let was_blocked = blocker.is_some();
        if let Some(ref b) = blocker {
            emit_decision(host.clone(), &delivery_id, "queue", "lane_busy", "dispatch", ahead, Some(b.as_str())).await;
        }
        // T-28：同车道（agent + lane）已有更早的在办投递时先排队等它结束。等待期间自己
        // 保持 Pending（仍是 open），靠 ordinal 只认「更早的」避免自锁；排位与挡住我的那单
        // 由 wait_for_turn 写回登记项，左栏据此显示「排队第 N 位」。
        let waited = wait_for_turn(&agent, &lane, &delivery_id).await;
        if !waited {
            // T-29：排队期间被 stop 的单已是终态（K499），这里绝不能再用 K409 覆盖它。
            if is_open(&delivery_id) {
                set_status(&delivery_id, Status::Failed, Some(json!({
                    "code": "K409", "message": "同目标投递被取消（等待期间登记项已淘汰）"
                })), None);
            }
            return;
        }
        set_status(&delivery_id, Status::Running, None, None);
        // T-30：起跑可见——reason 区分「等过」与「没等」。
        emit_decision(
            host.clone(),
            &delivery_id,
            "start",
            if was_blocked { "after_wait" } else { "lane_free" },
            "dispatch",
            0,
            None,
        )
        .await;

        let agent_for_io = agent.clone();
        let sid_for_io = session_id.clone();
        // 0.3.1：给任务 agent 的正文追加回执格式要求（结构化回执第一步）——让「对照最初需求
        // 逐条做到/没做到」由任务 agent 自检写进回执，主窗直接汇总，不再额外派一轮确认。
        let deliver_message = format!("{message}{RECEIPT_FORMAT_HINT}");
        // 复用 agents.rs 的 post_chat：同一份 TCP/解析/错误形状，不抄第二份。
        let joined = tokio::task::spawn_blocking(move || {
            crate::agents::post_chat(port, &agent_for_io, &sid_for_io, &deliver_message, timeout_ms)
        })
        .await;
        // 三种结局的判据全部来自 post_chat 的既有字段，不新增协议：
        // ok:true → done；unknown:true（一个字节都没收到）→ timeout；其余 → failed。
        let (status, error, answer) = match joined {
            Ok(v) if v.get("ok") == Some(&json!(true)) => (
                Status::Done,
                None,
                v.get("answer").and_then(Value::as_str).map(str::to_string),
            ),
            Ok(v) if v.get("unknown") == Some(&json!(true)) => (
                Status::Timeout,
                Some(json!({
                    "code": "K504",
                    "message": format!(
                        "目标 {agent} 在 {timeout_ms}ms 内无任何响应；对面可能仍在运行（先查 activity/看板确认是否已完成，再决定下一步；不重试、不重派、不回落本机）"
                    ),
                })),
                None,
            ),
            Ok(v) => (
                Status::Failed,
                Some(v.get("error").cloned().unwrap_or_else(|| {
                    json!({ "code": "K502", "message": "目标返回失败但未带 error 字段" })
                })),
                None,
            ),
            Err(e) => (
                Status::Failed,
                Some(json!({ "code": "K500", "message": format!("投递任务失败: {e}") })),
                None,
            ),
        };
        // v0.2.17：收尾前先把「回执正文」抄一份——answer 会被 move 进 set_status；
        // 没有 answer 的失败/超时用错误 message 当正文（同一段话，调度台不用翻两个字段）。
        let receipt_text = answer.clone().unwrap_or_else(|| {
            error
                .as_ref()
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        });
        set_status(&delivery_id, status, error, answer);
        // 回执：先取快照（此时状态已落定，elapsed 也停了），再写 trace + 唤醒。
        let mut item = snapshot(Some(&origin_session), KEEP_FINISHED)
            .into_iter()
            .find(|v| v.get("delivery_id").and_then(Value::as_str) == Some(delivery_id.as_str()))
            .unwrap_or_else(|| json!({ "delivery_id": delivery_id }));
        // P2 回执结构化校验：对照 RECEIPT_FORMAT_HINT 的五个小节检查回执正文，
        // 标注 schema_ok / missing_sections（只标注、不阻断投递——缺失时在唤醒文本里提示）。
        // 只对 done 的模型回执校验：failed/timeout 的正文是错误消息，不是回执，不标注。
        let (schema_ok, missing_sections) = if matches!(status, Status::Done) {
            let (ok, miss) = validate_receipt(&receipt_text);
            (Some(ok), miss)
        } else {
            (None, Vec::new())
        };
        if let Some(obj) = item.as_object_mut() {
            obj.insert("schema_ok".into(), json!(schema_ok));
            obj.insert("missing_sections".into(), json!(missing_sections));
        }
        // v0.2.17：回执正文落人话账（调度台/看板经 transcript API 或 board.py 回读全文）。
        append_transcript(json!({
            "ts": now_ms(),
            "kind": "receipt",
            "task_id": item.get("task_id").cloned().unwrap_or(Value::Null),
            "delivery_id": delivery_id,
            "from": agent,
            "to": "调度台",
            "session_id": session_id,
            "status": status.as_str(),
            "elapsed_ms": item.get("elapsed_ms").cloned().unwrap_or(Value::Null),
            "error": item.get("error").cloned().unwrap_or(Value::Null),
            "schema_ok": schema_ok,
            "missing_sections": missing_sections,
            "text": receipt_text,
        }));
        if let Some(h) = host {
            notify_origin(&h, &origin_session, &item).await;
        }
    });
}

/// 回执正文事件（`dispatch_receipt`）：键形状是前端契约（`app-events.js` 的
/// `case "dispatch_receipt"` 按这些键渲染回执卡），改键名就是前端静默不上色。
fn receipt_event(item: &Value) -> Value {
    json!({
        "type": "dispatch_receipt",
        "delivery_id": item.get("delivery_id").cloned().unwrap_or(Value::Null),
        "agent": item.get("agent").cloned().unwrap_or(Value::Null),
        "session_id": item.get("session_id").cloned().unwrap_or(Value::Null),
        "status": item.get("status").cloned().unwrap_or(Value::Null),
        "elapsed_ms": item.get("elapsed_ms").cloned().unwrap_or(Value::Null),
        "answer_preview": item.get("answer_preview").cloned().unwrap_or(Value::Null),
        "error": item.get("error").cloned().unwrap_or(Value::Null),
        // K1：新增字段，缺 task_id 即 null（向后兼容老 item）。
        "task_id": item.get("task_id").cloned().unwrap_or(Value::Null),
        // P2 回执结构化校验标注（老 item 无该字段 → null，前端可忽略）。
        "schema_ok": item.get("schema_ok").cloned().unwrap_or(Value::Null),
        "missing_sections": item.get("missing_sections").cloned().unwrap_or(Value::Null),
    })
}

/// P1-A：回执**正文**落哪条会话——`item.session_id`（对接会话：调度台↔任务 agent）。
///
/// 只有缺 `session_id` 的降级 item（快照查不到条目时 `start()` 兜底的那条）才回落
/// `origin_session`：宁可把正文写进发起方会话，也不能静默丢回执。空 `origin_session`
/// 由调用方 `notify_origin` 先挡掉。
fn receipt_target_session(origin_session: &str, item: &Value) -> String {
    match item.get("session_id").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => origin_session.trim().to_string(),
    }
}

/// 回执两步（P1-A 起分工写死）：① 正文 `dispatch_receipt` 写**对接会话**的 trace
/// （`receipt_target_session`；前端按该会话的 SSE 渲染回执卡）；② 发起方（调度台）会话
/// 只 `queue/enqueue` 一条**一行指针**（`wake_text`）唤醒调度 agent——正文不再铺进主对话。
///
/// ① 耐久投递（outbox）：两步各写一条 outbox item 落盘（`.rsi/outbox.jsonl`），
/// 立即尝试一次，失败由后台 worker 指数退避重试、重启后重放；两步都带 `dedupe_key`
/// （`<delivery_id>:<status>:body` / `<delivery_id>:<status>:wake`），重发不产生第二条气泡/第二次唤醒。
/// 0.3.9：key 必须带 status——主宿主重启恢复可能先把同一 delivery 标 failed 并投递一次，
/// 真正完成的 done 若仍用 `<delivery_id>:wake` 会被 outbox/queue 去重吞掉（实测导致
/// 调度台永远收不到“已完成”唤醒，用户只能再发“好了吗”）。
/// 两步都送达后由 outbox 回调 `record_delivered`，交接状态机推进到 `delivered`。
pub(crate) async fn notify_origin(host: &Arc<dyn HostApi>, origin_session: &str, item: &Value) {
    let delivery_id = item
        .get("delivery_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if origin_session.trim().is_empty() {
        // 以前静默 return（回执无声消失）；现在记一条死信留审计，日志同样 warn。
        tracing::warn!(
            target: "dispatch",
            delivery_id = %delivery_id,
            "回执无法投递：origin_session 为空，已记 outbox 死信"
        );
        crate::outbox::record_unroutable(&delivery_id, "origin_session_empty");
        // ② 交接状态机：无发起方 = 不可投递（终态，重启补账不再反复尝试）。
        append_handoff_state(
            &delivery_id,
            "unroutable",
            Some(json!({ "reason": "origin_session_empty" })),
        );
        set_registry_handoff_state(&delivery_id, "unroutable");
        return;
    }
    // ① 正文 → 对接会话（P1-A：不再是发起方会话）。
    let body_session = receipt_target_session(origin_session, item);
    let status = item.get("status").and_then(Value::as_str).unwrap_or("unknown");
    // 0.3.9：dedupe/outbox 键带上状态，避免「恢复阶段的 failed 回执」吞掉后续「done 回执」。
    let body_key = format!("{delivery_id}:{status}:body");
    let mut ev = receipt_event(item);
    ev["dedupe_key"] = json!(body_key);
    crate::outbox::enqueue(
        &delivery_id,
        &format!("{status}:body"),
        &body_session,
        "memory",
        json!({
            "op": "trace.append",
            "session_id": body_session,
            "events": [ev],
        }),
    );
    // ② 唤醒：发起方会话的队列里只有一行指针（正文在上面那条 trace 里）。
    let wake_key = format!("{delivery_id}:{status}:wake");
    crate::outbox::enqueue(
        &delivery_id,
        &format!("{status}:wake"),
        origin_session,
        "agent-loop",
        json!({
            "op": "queue/enqueue",
            "session_id": origin_session,
            "user_text": wake_text(item),
            "target": "followup",
            "dedupe_key": wake_key,
            // ② 结构化交接数据：与 wake_text 同源（状态机推导），供消费侧/后续数据化使用。
            "handoff": {
                "delivery_id": delivery_id,
                "state": "reported",
                "status": status,
                "next_action": next_action(status),
            },
        }),
    );
    // 立即尝试一次（快路径）；失败的留给 worker 每 2s 兜底重试。
    crate::outbox::flush_due(host).await;
}

/// 0.3.1：投递给任务 agent 的正文尾部追加的回执格式要求。
/// 目的：把「对照最初需求逐条自检」前移到任务 agent 的回执里，替代主窗强制确认轮。
pub(crate) const RECEIPT_FORMAT_HINT: &str = "\n\n---\n\
【回执要求（必须写进最终答复）】\n\
1) 结论：成了 / 没成 / 卡在哪；\n\
2) 证据：实际执行的验证命令 + 输出尾行/关键数字（没有就写「未验证」）；\n\
3) 产物：改动或生成的文件路径；\n\
4) 对照最初需求逐条：做到什么 / 没做到什么；\n\
5) 建议下一步：需要返工/续做时给出可续的说明。";

/// P2 回执结构化校验：对照 `RECEIPT_FORMAT_HINT` 的五个小节做宽松关键词检查。
///
/// 只做标注（`schema_ok` / `missing_sections`），不阻断投递——回执是自然语言，
/// 强校验会把「写了但换个说法」的合格回执也拦掉；缺失小节在唤醒文本里提示调度台
/// 追问补齐即可。关键词取每节最有辨识度的词，避免「建议」等泛词误判。
pub(crate) fn validate_receipt(text: &str) -> (bool, Vec<&'static str>) {
    const SECTIONS: &[(&str, &[&str])] = &[
        ("结论", &["结论"]),
        ("证据", &["证据"]),
        ("产物", &["产物"]),
        ("对照最初需求", &["对照最初需求", "对照需求", "对照"]),
        ("建议下一步", &["建议下一步", "下一步"]),
    ];
    let missing: Vec<&'static str> = SECTIONS
        .iter()
        .filter(|(_, keys)| !keys.iter().any(|k| text.contains(k)))
        .map(|(name, _)| *name)
        .collect();
    (missing.is_empty(), missing)
}

/// ② 交接状态机 → 下一步建议动作（规则数据化第一步）。
///
/// 由 `status` 推导：落进 handoff-state 的 `reported` detail，随 outbox 的 wake payload
/// 以结构化字段下发，`wake_text` 只负责把它念出来——以后调规则改这里，不用改提示词。
fn next_action(status: &str) -> &'static str {
    match status {
        "done" => "核对回执里的「对照最初需求」自检与证据，齐全就直接汇总（不再额外派确认轮）；能自行拍板就继续推进（不中途问用户）",
        "failed" => "看错误明细决定是否用同一 session_id 续单；能自行拍板就继续推进（不中途问用户），回执缺需求自检时再追一轮",
        "timeout" => "界面已有实时进度；用户问起或需判断是否仍在跑时查一次 activity/看板，不重试、不重派、不回落本机；能自行拍板就继续推进",
        _ => "核对回执里的需求自检后再推进；能自行拍板就继续推进（不中途问用户）",
    }
}

/// 唤醒文本：给调度 agent 的**一轮输入**，不是给用户看的通知。
///
/// 必须自带三条指令（与系统提示词一致，但这里再说一遍——队列消息可能跨很多轮之后才被消费，
/// 那时的上下文里未必还留着「怎么处理回执」这段）：能自行拍板就继续、要用户拍板才提问、
/// 给最终结果前先跟目标 agent 核对用户初始需求（需求 6/7）。
///
/// P1-A：它是**一行指针**（不带答复正文）——正文（`answer_preview` / 错误明细）在对接会话
/// （`item.session_id`）的 trace 里；这一行只负责叫醒调度 agent 并指路（会话 id + delivery_id
/// + 状态 + 用时）。
fn wake_text(item: &Value) -> String {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("-").to_string();
    let elapsed = item.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);
    let mut text = format!(
        "[派活回执] {}｜目标 {}（会话 {}）｜状态 {}｜用时 {} 分 {} 秒",
        s("delivery_id"),
        s("agent"),
        s("session_id"),
        s("status"),
        elapsed / 60_000,
        (elapsed % 60_000) / 1000
    );
    // K3(a)（§3.2）：回执用户文本里带 @T-<任务ID>，让 extract_refs 能把这条回执
    // 与看板任务绑起来（board/link 侧读侧已支持，无需新字段）。严格按 board_ctx
    // 的 @T-YYYYMMDD-NN 形状输出；非法/缺失 task_id 就不写，绝不编一个出来。
    if let Some(tid) = item.get("task_id").and_then(Value::as_str) {
        let tid = tid.trim();
        let valid = tid.strip_prefix("T-")
            .map(|rest| {
                let (d, n) = rest.split_once('-').unwrap_or(("", ""));
                d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit())
                    && (2..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())
            })
            .unwrap_or(false);
        if valid {
            text = format!("@{tid} {text}");
        }
    }
    // P1-A：答复摘要**不再**拼进唤醒文本——回执正文（`answer_preview` 与错误明细）已改落
    // 对接会话（`item.session_id`）的 trace；发起方会话只收这一行指针，正文不铺进主对话。
    // 错误码仍留一行：调度台据此一句话就能说清「成了 / 没成 / 卡在哪」，不必回查正文。
    if let Some(e) = item.get("error") {
        if !e.is_null() {
            let code = e.get("code").and_then(Value::as_str).unwrap_or("-");
            let msg = e.get("message").and_then(Value::as_str).unwrap_or("-");
            text.push_str(&format!("｜错误：{code} {msg}"));
        }
    }
    // v0.2.17：带一段 ≤200 字的回执摘要（单行）——调度台一眼看到「对面回了什么」，
    // 才能判断要不要追问/核对；全文仍在对接会话 trace 与 `.rsi/dispatch-transcript.jsonl`
    // （`python scripts/board.py transcript <task_id>`），长正文不铺进主对话。
    if let Some(a) = item.get("answer_preview").and_then(Value::as_str) {
        let brief: String = a.chars().take(200).collect();
        let brief = brief.replace(['\r', '\n'], " ");
        if !brief.trim().is_empty() {
            text.push_str(&format!("｜回执摘要：{}", brief.trim()));
        }
    }
    // P2 回执结构校验：缺失小节时提示调度台追问补齐（不阻断投递）。
    if item.get("schema_ok").and_then(Value::as_bool) == Some(false) {
        let missing: Vec<String> = item
            .get("missing_sections")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if !missing.is_empty() {
            text.push_str(&format!(
                "｜回执结构校验：缺少小节 {}（可按需追问补齐后再汇总）",
                missing.join("、")
            ));
        }
    }
    // ② 规则数据化：建议动作来自状态机（item.next_action 优先，缺省按 status 推导），
    // 不再在提示词里硬写一段长规则；只有无推荐选项或动作不可逆时才转告用户。
    let action = item
        .get("next_action")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| next_action(item.get("status").and_then(Value::as_str).unwrap_or("")).to_string());
    text.push_str(&format!(
        "｜正文已落对接会话 trace 与交接账（python scripts/board.py transcript <task_id> 看交接单/回执全文，\
         python scripts/board.py activity <task_id> 看对面实时进度）｜建议动作：{action}\
         （只有没有推荐选项或动作不可逆时才用普通提问轮次转告用户）。"
    ));
    text
}

/// 重放在办投递事件账：open → running → close，返回仍未收尾的条目（按 delivery_id 排序）。
fn parse_open_inflight(text: &str) -> Vec<Value> {
    let mut open: HashMap<String, Value> = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(id) = v.get("delivery_id").and_then(Value::as_str) else { continue };
        match v.get("event").and_then(Value::as_str) {
            Some("open") => {
                open.insert(id.to_string(), v);
            }
            Some("running") => {
                if let Some(e) = open.get_mut(id) {
                    if let Some(o) = e.as_object_mut() {
                        if let Some(s) = v.get("started_ms") {
                            o.insert("started_ms".to_string(), s.clone());
                        }
                    }
                }
            }
            Some("close") => {
                open.remove(id);
            }
            _ => {}
        }
    }
    let mut out: Vec<Value> = open.into_values().collect();
    out.sort_by(|a, b| {
        a.get("delivery_id")
            .and_then(Value::as_str)
            .cmp(&b.get("delivery_id").and_then(Value::as_str))
    });
    out
}

/// 主宿主重启后恢复在办投递：对仍未收尾的投递补一条 failed 终态 + 交接账 receipt +
/// 唤醒发起会话（带 agent / session_id / task_id）。
///
/// 不自动重派：目标会话可能仍在跑，重派会双跑；发中断回执让调度台先查 activity，
/// 确认未完成后用同一 session_id 续单（实测 12:27 重启丢掉 dlv-…0269-5 的教训）。
pub(crate) async fn recover_inflight(host: Option<Arc<dyn HostApi>>) -> usize {
    let mut n = 0usize;
    let path = std::path::Path::new(&ledger_root()).join(".rsi/dispatch-inflight.jsonl");
    let open = std::fs::read_to_string(&path)
        .map(|text| parse_open_inflight(&text))
        .unwrap_or_default();
    let now = now_ms();
    for v in open {
        let Some(id) = v.get("delivery_id").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        let created = v.get("created_ms").and_then(Value::as_u64).unwrap_or(now);
        let started = v.get("started_ms").and_then(Value::as_u64).unwrap_or(created);
        let error = json!({
            "code": "K505",
            "message": "主宿主重启导致投递中断（目标可能仍在跑）：先查 activity/看板，确认未完成后用同一 session_id 续单，不要重复派新单。"
        });
        let preview = "主宿主重启，投递被中断。目标会话历史仍在；请先查 activity，确认未完成则用同一 session_id 续单。";
        let item = json!({
            "delivery_id": id.clone(),
            "agent": v.get("agent").cloned().unwrap_or(Value::Null),
            "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
            "status": "failed",
            "elapsed_ms": now.saturating_sub(started),
            "error": error.clone(),
            "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
            "answer_preview": preview,
        });
        append_delivery_line(json!({
            "delivery_id": id.clone(),
            "agent": v.get("agent").cloned().unwrap_or(Value::Null),
            "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
            "workspace": v.get("workspace").cloned().unwrap_or(Value::Null),
            "origin_session": v.get("origin_session").cloned().unwrap_or(Value::Null),
            "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
            "status": "failed",
            "created_ms": created,
            "started_ms": started,
            "timeout_ms": v.get("timeout_ms").cloned().unwrap_or(Value::Null),
            "finished_ms": now,
            "error": error.clone(),
        }));
        append_transcript(json!({
            "ts": now,
            "kind": "receipt",
            "task_id": v.get("task_id").cloned().unwrap_or(Value::Null),
            "delivery_id": id.clone(),
            "from": v.get("agent").cloned().unwrap_or(json!("-")),
            "to": "调度台",
            "session_id": v.get("session_id").cloned().unwrap_or(Value::Null),
            "status": "failed",
            "elapsed_ms": now.saturating_sub(started),
            "error": error.clone(),
            "text": preview,
        }));
        // ② 交接状态机：重启中断 → interrupted → reported（回执由 outbox 送达后 delivered）。
        let hs_agent = v.get("agent").and_then(Value::as_str).unwrap_or("");
        let hs_sid = v.get("session_id").and_then(Value::as_str).unwrap_or("");
        let hs_tid = v.get("task_id").and_then(Value::as_str);
        let hs_lane = v.get("lane").and_then(Value::as_str).unwrap_or("");
        append_handoff_state_fields(&id, "interrupted", hs_agent, hs_sid, hs_tid, hs_lane, Some(json!({"reason": "host_restart"})));
        append_handoff_state_fields(&id, "reported", hs_agent, hs_sid, hs_tid, hs_lane, Some(json!({"status": "failed", "interrupted": true})));
        if let Some(h) = host.as_ref() {
            let origin = v.get("origin_session").and_then(Value::as_str).unwrap_or("");
            notify_origin(h, origin, &item).await;
        }
        append_inflight(json!({
            "event": "close", "delivery_id": id, "status": "failed", "finished_ms": now
        }));
        n += 1;
    }
    // ② 交接收尾补账：覆盖「close 已落盘、回执还没入队 / delivered 还没写」的崩溃窗口。
    n += reconcile_undelivered(host).await;
    n
}

fn read_jsonl(path: &std::path::Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect()
}

/// ② 交接状态机收尾补账（主宿主重启时调用）：
/// - latest state = `reported` 且 outbox 已有项且全部 sent → 补写 `delivered`
///   （两步送达后、delivered 落盘前崩溃的窗口）；
/// - latest state = `reported` 且 outbox 无任何项 → 用落盘账（deliveries + transcript
///   的 receipt）重建回执 item 并重新入 outbox（`set_status` 写 close 后、`notify_origin`
///   入队前崩溃的窗口）；
/// - `reported` 且 outbox 有 pending/dead 项 → 交给 outbox worker 重放，这里不动；
/// - `unroutable` / `delivered` 等终态 → 跳过（不反复尝试）。
async fn reconcile_undelivered(host: Option<Arc<dyn HostApi>>) -> usize {
    let root = std::path::Path::new(&ledger_root()).join(".rsi");
    let mut latest: HashMap<String, String> = HashMap::new();
    for v in read_jsonl(&root.join("handoff-state.jsonl")) {
        if let (Some(id), Some(st)) = (
            v.get("delivery_id").and_then(Value::as_str),
            v.get("state").and_then(Value::as_str),
        ) {
            latest.insert(id.to_string(), st.to_string());
        }
    }
    if latest.is_empty() {
        return 0;
    }
    let mut deliveries: HashMap<String, Value> = HashMap::new();
    for v in read_jsonl(&root.join("dispatch-deliveries.jsonl")) {
        if let Some(id) = v.get("delivery_id").and_then(Value::as_str) {
            deliveries.insert(id.to_string(), v);
        }
    }
    let mut receipts: HashMap<String, Value> = HashMap::new();
    for v in read_jsonl(&root.join("dispatch-transcript.jsonl")) {
        if v.get("kind").and_then(Value::as_str) == Some("receipt") {
            if let Some(id) = v.get("delivery_id").and_then(Value::as_str) {
                receipts.insert(id.to_string(), v);
            }
        }
    }
    let mut n = 0usize;
    for (id, state) in &latest {
        if state != "reported" {
            continue;
        }
        if crate::outbox::has_items_for(id) {
            if crate::outbox::all_sent_for(id) {
                record_delivered(id);
                n += 1;
            }
            continue;
        }
        let Some(h) = host.as_ref() else { continue };
        let Some(dv) = deliveries.get(id) else { continue };
        let origin = dv.get("origin_session").and_then(Value::as_str).unwrap_or("");
        let item = receipt_item_from_ledger(id, dv, receipts.get(id));
        tracing::warn!(
            target: "dispatch",
            delivery_id = %id,
            "补账：交接状态 reported 但回执未入队，用落盘账重建回执"
        );
        notify_origin(h, origin, &item).await;
        n += 1;
    }
    n
}

/// 从落盘账（`dispatch-deliveries.jsonl` 的终态行 + `dispatch-transcript.jsonl` 的
/// receipt 行）重建回执 item——字段形状与 `start()` 里的快照 item 对齐，
/// 供「close 已落盘、回执还没入队」崩溃窗口的补账使用。
fn receipt_item_from_ledger(id: &str, dv: &Value, receipt: Option<&Value>) -> Value {
    let status = dv.get("status").and_then(Value::as_str).unwrap_or("failed");
    let created = dv.get("created_ms").and_then(Value::as_u64).unwrap_or(0);
    let started = dv.get("started_ms").and_then(Value::as_u64).unwrap_or(created);
    let finished = dv.get("finished_ms").and_then(Value::as_u64).unwrap_or_else(now_ms);
    let elapsed = receipt
        .and_then(|r| r.get("elapsed_ms").and_then(Value::as_u64))
        .unwrap_or_else(|| finished.saturating_sub(started));
    let preview = receipt
        .and_then(|r| r.get("text").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    json!({
        "delivery_id": id,
        "agent": dv.get("agent").cloned().unwrap_or(Value::Null),
        "session_id": dv.get("session_id").cloned().unwrap_or(Value::Null),
        "status": status,
        "elapsed_ms": elapsed,
        "error": dv.get("error").cloned().unwrap_or(Value::Null),
        "task_id": dv.get("task_id").cloned().unwrap_or(Value::Null),
        "answer_preview": preview,
    })
}

#[cfg(test)]
mod inflight_tests {
    use super::*;

    #[test]
    fn parse_open_inflight_replays_open_running_close() {
        let text = r#"{"event":"open","delivery_id":"d1","agent":"a","session_id":"s"}
{"event":"open","delivery_id":"d2","agent":"b","session_id":"s2"}
{"event":"running","delivery_id":"d2","started_ms":123}
{"event":"close","delivery_id":"d1","status":"done"}"#;
        let open = parse_open_inflight(text);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0]["delivery_id"], json!("d2"));
        assert_eq!(open[0]["started_ms"], json!(123));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(origin_session: &str, agent: &str) -> DispatchPlan {
        DispatchPlan {
            port: 1,
            agent: agent.to_string(),
            session_id: format!("{agent}#to-x"),
            message: "m".to_string(),
            timeout_ms: 1_000,
            workspace: "D:/ws".to_string(),
            origin_instance: "main".to_string(),
            origin_session: origin_session.to_string(),
            task_id: None,
            // T-28：空串 = 用缺省车道 `<agent>:<session_id>`；要显式分车道就在用例里改它。
            lane: String::new(),
        }
    }

    /// 状态串必须与 PLAN §8.3 的契约逐字一致：前端按它上色，改一个字就是前端静默不上色。
    #[test]
    fn status_strings_match_contract() {
        assert_eq!(Status::Pending.as_str(), "pending");
        assert_eq!(Status::Running.as_str(), "running");
        assert_eq!(Status::Done.as_str(), "done");
        assert_eq!(Status::Failed.as_str(), "failed");
        assert_eq!(Status::Timeout.as_str(), "timeout");
    }

    #[test]
    fn lifecycle_is_visible_in_snapshot() {
        let sid = "t-lifecycle";
        let id = begin(&plan(sid, "worker-a"));
        let items = snapshot(Some(sid), 10);
        assert_eq!(items.len(), 1, "刚登记就必须可见（否则左栏派完不出现卡片）");
        assert_eq!(items[0]["delivery_id"], json!(id));
        assert_eq!(items[0]["status"], json!("pending"));
        assert_eq!(items[0]["origin"]["session"], json!(sid));
        set_status(&id, Status::Running, None, None);
        assert_eq!(snapshot(Some(sid), 10)[0]["status"], json!("running"));
        set_status(&id, Status::Done, None, Some("答完了".to_string()));
        let after = snapshot(Some(sid), 10);
        assert_eq!(after[0]["status"], json!("done"));
        assert_eq!(after[0]["answer_preview"], json!("答完了"));
        assert!(after[0].get("error").is_none(), "成功不该带 error 字段");
    }

    #[test]
    fn failure_carries_error_and_timeout_is_a_status_not_a_failure() {
        let sid = "t-failure";
        let failed = begin(&plan(sid, "worker-b"));
        set_status(
            &failed,
            Status::Failed,
            Some(json!({"code": "K502", "message": "boom"})),
            None,
        );
        let timed_out = begin(&plan(sid, "worker-c"));
        set_status(&timed_out, Status::Timeout, Some(json!({"code": "K504"})), None);
        let items = snapshot(Some(sid), 10);
        let by_id = |id: &str| {
            items
                .iter()
                .find(|v| v["delivery_id"] == json!(id))
                .cloned()
                .expect("条目必须还在")
        };
        assert_eq!(by_id(&failed)["error"]["code"], json!("K502"));
        // 超时是**状态**：条目仍在列表里、status 是 timeout、error 只是说明（需求 5）。
        assert_eq!(by_id(&timed_out)["status"], json!("timeout"));
    }

    #[test]
    fn snapshot_filters_by_origin_session_and_respects_limit() {
        let sid = "t-filter";
        let other = "t-filter-other";
        let mine: Vec<String> = (0..3).map(|_| begin(&plan(sid, "w"))).collect();
        let _theirs = begin(&plan(other, "w"));
        let got = snapshot(Some(sid), 10);
        assert_eq!(got.len(), 3, "别的会话的单子不能串进来");
        for v in &got {
            assert!(mine.contains(&v["delivery_id"].as_str().unwrap().to_string()));
        }
        assert_eq!(snapshot(Some(sid), 2).len(), 2, "limit 必须生效");
        // 不带过滤（空串）→ 列全部：`inflight` 的 origin_session 是可选参数。
        assert!(snapshot(None, 200).len() >= 4);
        assert!(snapshot(Some("  "), 200).len() >= 4, "空白串等同不传");
    }

    #[test]
    fn open_items_sort_before_finished() {
        let sid = "t-sort";
        let done = begin(&plan(sid, "w1"));
        set_status(&done, Status::Done, None, None);
        let open = begin(&plan(sid, "w2"));
        let items = snapshot(Some(sid), 10);
        assert_eq!(items[0]["delivery_id"], json!(open), "在办的排最前");
        assert_eq!(items[1]["delivery_id"], json!(done));
    }

    /// 异步投递可能对已淘汰/不存在的 id 推进状态：必须静默忽略，不能 panic
    /// （panic 会让整段回执丢失，用户以为没派活）。
    #[test]
    fn unknown_delivery_id_is_ignored() {
        set_status("dlv-does-not-exist", Status::Done, None, None);
        assert!(snapshot(Some("t-none"), 10).is_empty());
    }

    #[test]
    fn wake_text_states_status_and_three_standing_orders() {
        let item = json!({
            "delivery_id": "dlv-1", "agent": "worker-a", "session_id": "s1",
            "status": "timeout", "elapsed_ms": 125_000,
            "error": {"code": "K504", "message": "无响应"},
        });
        let t = wake_text(&item);
        assert!(t.contains("dlv-1"));
        assert!(t.contains("timeout"));
        assert!(t.contains("2 分 5 秒"), "用时必须是人能读的分钟秒: {t}");
        assert!(t.contains("K504"));
        assert!(t.contains("拍板"), "必须带上「能自行拍板就继续」的指令");
        assert!(t.contains("界面已有实时进度"), "timeout 先提示界面可见，不必立刻查账");
    }

    #[test]
    fn wake_text_includes_task_ref_when_task_id_present() {
        let item = json!({
            "delivery_id": "dlv-2", "agent": "worker-a", "session_id": "s1",
            "status": "done", "elapsed_ms": 1_000,
            "task_id": "T-20261219-27",
        });
        let t = wake_text(&item);
        assert!(t.starts_with("@T-20261219-27 "), "回执用户文本须以可解析的任务引用开头: {t}");
        assert!(t.contains("[派活回执]"));
    }

    #[test]
    fn wake_text_omits_invalid_or_missing_task_ref() {
        let bad = json!({"delivery_id":"dlv-3", "status":"done", "task_id":"T-foo-bar"});
        assert!(!wake_text(&bad).contains("@T-"));
        let none = json!({"delivery_id":"dlv-4", "status":"done"});
        assert!(!wake_text(&none).contains("@T-"));
    }

    /// K1/K2：task_id 从 DispatchPlan 进 Delivery，随 /api/dispatch item 透传；
    /// 未带 task_id 的旧式 plan 必须得到 null（读侧向后兼容）。
    #[test]
    fn task_id_is_carried_and_missing_is_null() {
        let sid = "t-taskid";
        let mut with = plan(sid, "worker-a");
        with.task_id = Some("T-20261219-27".to_string());
        let id = begin(&with);
        let items = snapshot(Some(sid), 10);
        assert_eq!(items[0]["task_id"], json!("T-20261219-27"));
        assert_eq!(items[0]["delivery_id"], json!(id));

        let mut without = plan(sid, "worker-b");
        without.task_id = None;
        begin(&without);
        let all = snapshot(Some(sid), 10);
        let none_item = all.iter().find(|v| v["agent"] == json!("worker-b")).unwrap();
        assert_eq!(none_item["task_id"], Value::Null, "缺字段必须是 null，不能是空串或省略");
    }

    /// BUG-1/T-28：同车道串行化——判据是 (agent, lane)，不是 (agent, session_id)。
    /// 同车道里只有我自己、不同 agent、同 agent 不同车道：三种都不该阻塞。
    #[tokio::test]
    async fn wait_for_turn_ignores_other_targets_and_self() {
        let sid = "t-wait-turn";
        // ① 同车道里只有我自己 → 不阻塞自己（自锁会让整条车道永远不动）。
        let mut a = plan(sid, "worker-a");
        a.lane = "L-wait".to_string();
        let mine = begin(&a);
        assert!(wait_for_turn("worker-a", "L-wait", &mine).await);
        // ② 车道名相同但 agent 不同 → 不阻塞（agent 也参与判据）。
        let mut b = plan(sid, "worker-b");
        b.lane = "L-wait".to_string();
        let other_agent = begin(&b);
        assert!(wait_for_turn("worker-b", "L-wait", &other_agent).await);
        // ③ 同 agent 但显式给了别的车道 → 不阻塞。
        let mut c = plan(sid, "worker-a");
        c.lane = "L-wait-other".to_string();
        let other_lane = begin(&c);
        assert!(wait_for_turn("worker-a", "L-wait-other", &other_lane).await);
        // 清理，避免污染其它测试
        set_status(&mine, Status::Done, None, None);
        set_status(&other_agent, Status::Done, None, None);
        set_status(&other_lane, Status::Done, None, None);
    }

    /// P1-B②：派发条目必须带 `started_ms` / `timeout_ms` 两个键（稳定出现，不是可选）；
    /// `timeout_ms` 等于传入值，缺省时落 `DEFAULT_DISPATCH_TIMEOUT_MS`（3600000 = 60 分钟铁闸）。
    #[test]
    fn dispatch_item_carries_started_and_timeout_ms() {
        let sid = "t-b2-timeout";
        // plan() 传的是 timeout_ms = 1_000。
        let id = begin(&plan(sid, "worker-a"));
        let items = snapshot(Some(sid), 10);
        let it = items
            .iter()
            .find(|v| v["delivery_id"] == json!(id))
            .expect("刚登记就必须可见");
        assert_eq!(it["timeout_ms"], json!(1_000), "timeout_ms 必须等于传入值");
        assert_eq!(it["started_ms"], json!(0), "还没开始投递 → started_ms=0，但键必须在");

        let mut dflt = plan(sid, "worker-b");
        dflt.timeout_ms = DEFAULT_DISPATCH_TIMEOUT_MS;
        let id2 = begin(&dflt);
        let items2 = snapshot(Some(sid), 10);
        let it2 = items2
            .iter()
            .find(|v| v["delivery_id"] == json!(id2))
            .expect("第二条也必须可见");
        assert_eq!(it2["timeout_ms"], json!(3_600_000), "缺省预算 = 60 分钟铁闸");

        set_status(&id, Status::Done, None, None);
        set_status(&id2, Status::Done, None, None);
    }

    /// P1-B②：`pending → running` 那一跳就是「实际开始投递」的时刻，`started_ms` 此时盖章
    /// （> 0，epoch 毫秒）；后续终态不得覆盖它——否则「这单跑了多久」会缩水成 0。
    #[test]
    fn started_ms_is_stamped_when_delivery_actually_starts() {
        let sid = "t-b2-started";
        let id = begin(&plan(sid, "worker-a"));
        set_status(&id, Status::Running, None, None);
        let items = snapshot(Some(sid), 10);
        let it = items
            .iter()
            .find(|v| v["delivery_id"] == json!(id))
            .expect("条目必须可见")
            .clone();
        let started = it["started_ms"].as_u64().unwrap_or(0);
        assert!(started > 0, "开始投递后 started_ms 必须 > 0: {it}");
        assert!(
            started >= it["created_ms"].as_u64().unwrap_or(u64::MAX),
            "started_ms 不得早于登记时刻 created_ms: {it}"
        );
        set_status(&id, Status::Done, None, None);
        let after = snapshot(Some(sid), 10);
        let it2 = after
            .iter()
            .find(|v| v["delivery_id"] == json!(id))
            .expect("终态条目必须可见");
        assert_eq!(
            it2["started_ms"].as_u64().unwrap_or(0),
            started,
            "终态不得覆盖 started_ms"
        );
    }

    /// P1-A：回执**正文**落对接会话（`item.session_id`）；只有缺 `session_id` 的降级 item
    /// 才回落发起方会话——宁可写进主会话也不能静默丢回执。
    #[test]
    fn receipt_body_goes_to_dispatch_session_not_origin() {
        let item = json!({
            "delivery_id": "dlv-1", "agent": "worker-a", "session_id": "to-worker-a",
            "status": "done", "elapsed_ms": 1_000,
        });
        assert_eq!(receipt_target_session("main", &item), "to-worker-a");
        let degraded = json!({ "delivery_id": "dlv-2" });
        assert_eq!(receipt_target_session("main", &degraded), "main");
        let blank = json!({ "delivery_id": "dlv-3", "session_id": "  " });
        assert_eq!(receipt_target_session("main", &blank), "main");
    }

    /// P1-A：正文事件形状不变（前端 `case "dispatch_receipt"` 按这些键渲染），
    /// 且 `session_id` 是**对接会话**（body 落在那条 trace 上）。
    #[test]
    fn receipt_event_keeps_contract_fields() {
        let item = json!({
            "delivery_id": "dlv-9", "agent": "worker-a", "session_id": "to-worker-a",
            "status": "failed", "elapsed_ms": 2_000,
            "answer_preview": "答复", "error": {"code": "K502", "message": "boom"},
            "task_id": "T-20261219-27",
        });
        let ev = receipt_event(&item);
        assert_eq!(ev["type"], json!("dispatch_receipt"));
        assert_eq!(ev["delivery_id"], json!("dlv-9"));
        assert_eq!(ev["session_id"], json!("to-worker-a"));
        assert_eq!(ev["answer_preview"], json!("答复"));
        assert_eq!(ev["error"]["code"], json!("K502"));
        assert_eq!(ev["task_id"], json!("T-20261219-27"));
        let bare = receipt_event(&json!({ "delivery_id": "dlv-10" }));
        assert_eq!(bare["task_id"], Value::Null, "缺字段必须是 null");
        assert_eq!(bare["error"], Value::Null);
    }

    /// P2 回执结构化校验：五节齐全 → ok；缺节 → 列出缺失小节（宽松关键词）。
    #[test]
    fn validate_receipt_checks_five_sections() {
        let full = "1) 结论：成了\n2) 证据：pytest 5 passed\n3) 产物：outputs/x.md\n\
4) 对照最初需求逐条：全部做到\n5) 建议下一步：无";
        let (ok, missing) = validate_receipt(full);
        assert!(ok, "五节齐全应通过，缺: {missing:?}");
        assert!(missing.is_empty());

        let partial = "结论：没成\n证据：未验证";
        let (ok2, missing2) = validate_receipt(partial);
        assert!(!ok2);
        assert!(missing2.contains(&"产物"));
        assert!(missing2.contains(&"对照最初需求"));
        assert!(missing2.contains(&"建议下一步"));
        assert!(!missing2.contains(&"结论"));
    }

    /// P2：回执缺小节时唤醒文本带提示；schema_ok 未标注（老 item）时不追加噪声。
    #[test]
    fn wake_text_hints_missing_sections_only_when_marked() {
        let item = json!({
            "delivery_id": "dlv-2", "agent": "worker-a", "session_id": "to-worker-a",
            "status": "done", "elapsed_ms": 1_000,
            "schema_ok": false, "missing_sections": ["产物", "建议下一步"],
        });
        let t = wake_text(&item);
        assert!(t.contains("回执结构校验：缺少小节 产物、建议下一步"), "{t}");
        let legacy = json!({
            "delivery_id": "dlv-3", "agent": "worker-a", "session_id": "to-worker-a",
            "status": "done", "elapsed_ms": 1_000,
        });
        assert!(!wake_text(&legacy).contains("回执结构校验"), "老 item 不追加");
    }

    /// v0.2.17：唤醒文本仍是**一行**（不许换行），但带一段 ≤200 字的回执摘要 +
    /// 交接账指路（`board.py transcript`）——调度台要能一眼看到对面回了什么。
    /// 长正文仍不铺进主对话（全文在对接会话 trace 与 `.rsi/dispatch-transcript.jsonl`）。
    #[test]
    fn wake_text_is_a_single_line_pointer_without_body() {
        let long_body = "很长很长的答复正文".repeat(60);
        let item = json!({
            "delivery_id": "dlv-1", "agent": "worker-a", "session_id": "to-worker-a",
            "status": "done", "elapsed_ms": 125_000,
            "answer_preview": long_body,
        });
        let t = wake_text(&item);
        assert!(!t.contains('\n'), "一行指针不许换行: {t}");
        assert!(!t.contains(&long_body), "完整正文不得拼进唤醒文本（只带 200 字摘要）: {t}");
        assert!(t.contains("回执摘要："), "必须带一小段回执摘要: {t}");
        assert!(t.contains("board.py transcript"), "必须指到交接账全文入口: {t}");
        assert!(
            t.contains("dlv-1") && t.contains("to-worker-a"),
            "指针必须能定位到投递与会话: {t}"
        );
        assert!(t.contains("done") && t.contains("2 分 5 秒"), "指针必须带状态与用时: {t}");
    }

    /// T-28：**同车道连派两单**——第二单必须排队而不是并发打进去：
    /// `status=pending` / `queue_state=queued` / `position>=1` / `blocked_by=第一单`；
    /// 第一单收尾后第二单放行（`wait_for_turn` 返回 true），排位归 0、`blocked_by` 清空。
    #[tokio::test]
    async fn same_lane_second_delivery_queues_behind_first() {
        let sid = "t-lane-queue";
        let mut p1 = plan(sid, "worker-a");
        p1.lane = "L-queue".to_string();
        let first = begin(&p1);
        let mut p2 = plan(sid, "worker-a");
        p2.lane = "L-queue".to_string();
        let second = begin(&p2);

        let waiting_id = second.clone();
        let handle = tokio::spawn(async move {
            wait_for_turn("worker-a", "L-queue", &waiting_id).await
        });
        // wait_for_turn 每 250ms 写一次排位，等它至少写过一轮。
        tokio::time::sleep(Duration::from_millis(400)).await;

        let items = snapshot(Some(sid), 10);
        let it = items
            .iter()
            .find(|v| v["delivery_id"] == json!(second))
            .expect("排队的第二单必须可见");
        assert_eq!(it["status"], json!("pending"), "被挡住时状态不动: {it}");
        assert_eq!(it["queue_state"], json!("queued"), "pending 在队列语境里叫 queued: {it}");
        assert!(
            it["position"].as_u64().unwrap_or(0) >= 1,
            "排位必须 >= 1（前面还有一单）: {it}"
        );
        assert_eq!(it["blocked_by"], json!(first), "挡住我的是第一单: {it}");
        assert_eq!(it["lane"], json!("L-queue"), "显式车道要原样回显: {it}");

        // lanes[] 与 items 同源：这条车道 2 单在办、0 单在跑（都还没开始投递）。
        let lane = lanes()
            .into_iter()
            .find(|v| v["lane"] == json!("L-queue"))
            .expect("在办车道必须出现在 lanes[] 里");
        assert_eq!(lane["open"], json!(2), "{lane}");
        assert_eq!(lane["head"], json!(first), "队首是最早登记的那一单: {lane}");

        // 第一单收尾 → 第二单放行。
        set_status(&first, Status::Done, None, None);
        assert!(handle.await.unwrap_or(false), "第一单结束后第二单必须放行");

        set_status(&second, Status::Running, None, None);
        let after = snapshot(Some(sid), 10);
        let it2 = after
            .iter()
            .find(|v| v["delivery_id"] == json!(second))
            .expect("放行后条目仍可见");
        assert_eq!(it2["status"], json!("running"), "放行后转 running: {it2}");
        assert_eq!(it2["queue_state"], json!("running"), "queue_state 跟 status 同口径: {it2}");
        assert_eq!(it2["position"], json!(0), "离队后排位归 0: {it2}");
        assert_eq!(it2["blocked_by"], Value::Null, "离队后不再被谁挡住: {it2}");
        set_status(&second, Status::Done, None, None);
    }

    /// T-29：排队中的单被 stop → 直接标 failed（K499）+ stopped_by="user"、出队（position=0、
    /// blocked_by=null），且 `wait_for_turn` 不再放行（返回 false），start() 不得用 K409 覆盖它。
    #[tokio::test]
    async fn stopped_pending_delivery_fails_k499_and_never_starts() {
        let sid = "t-stop-pending";
        let mut p1 = plan(sid, "worker-a");
        p1.lane = "L-stop".to_string();
        let first = begin(&p1);
        let mut p2 = plan(sid, "worker-a");
        p2.lane = "L-stop".to_string();
        let second = begin(&p2);

        // 第二单正在等第一单（先让 wait_for_turn 写一轮排位）。
        let waiting_id = second.clone();
        let handle = tokio::spawn(async move {
            wait_for_turn("worker-a", "L-stop", &waiting_id).await
        });
        tokio::time::sleep(Duration::from_millis(350)).await;

        // 模拟 stop：先记 stopped_by，再推进终态。
        assert!(mark_stopped(&second, "user"));
        set_status(
            &second,
            Status::Failed,
            Some(json!({"code": "K499", "message": "用户停止（未起跑即取消）"})),
            None,
        );
        assert!(!handle.await.unwrap_or(true), "被停的单必须立刻停止等待、不得放行");

        let items = snapshot(Some(sid), 10);
        let it = items
            .iter()
            .find(|v| v["delivery_id"] == json!(second))
            .expect("被停的单仍在列表里");
        assert_eq!(it["status"], json!("failed"), "{it}");
        assert_eq!(it["queue_state"], json!("failed"), "{it}");
        assert_eq!(it["error"]["code"], json!("K499"), "{it}");
        assert_eq!(it["stopped_by"], json!("user"), "{it}");
        assert_eq!(it["position"], json!(0), "出队后排位归 0: {it}");
        assert_eq!(it["blocked_by"], Value::Null, "出队后不再被谁挡住: {it}");
        assert!(!is_open(&second), "终态后 is_open 必须为 false（start() 据此不覆盖 K499）");

        // 第一单收尾后，被停的第二单也不会被当成 running 再跑。
        set_status(&first, Status::Done, None, None);
        assert_eq!(snapshot(Some(sid), 10).iter().find(|v| v["delivery_id"] == json!(second)).unwrap()["status"], json!("failed"));
    }

    /// T-31：排队中（pending / queue_state=queued）的单 `stale` 恒 false、`ui_state=queued`。
    #[test]
    fn ui_state_queued_is_never_stale() {
        let sid = "t-ui-queued";
        let id = begin(&plan(sid, "worker-a"));
        let items = snapshot(Some(sid), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["stale"], json!(false), "排队不算卡住: {it}");
        assert_eq!(it["ui_state"], json!("queued"), "{it}");
        set_status(&id, Status::Done, None, None);
    }

    /// T-31：真中断可判——running 且超过 STALE_MS 无新活动 → stale=true / ui_state=stale。
    #[test]
    fn ui_state_running_without_activity_is_stale() {
        let ws = std::env::temp_dir().join(format!("rsi-stale-{}", now_ms()));
        std::fs::create_dir_all(ws.join(".rsi").join("turns")).unwrap();
        std::fs::write(
            ws.join(".rsi").join("turns").join("t-1-x.json"),
            r#"{"session_id":"s-stale","status":"running","started_at":1,"ended_at":null,"rounds":1}"#,
        )
        .unwrap();
        let mut p = plan("t-ui-stale", "worker-a");
        p.workspace = ws.to_string_lossy().into_owned();
        p.session_id = "s-stale".to_string();
        let id = begin(&p);
        set_status(&id, Status::Running, None, None);
        {
            let mut map = registry().lock().unwrap();
            let d = map.get_mut(&id).unwrap();
            d.started_ms = 1_000;
            // 现在（真实）没有超过 30s → active。
            let (stale_now, ui_now) = d.ui_state();
            assert!(!stale_now, "刚有活动不应判 stale");
            assert_eq!(ui_now, "active");
            // 注入「60 秒之后」→ 超过 30s 阈值 → stale。
            let (stale_later, ui_later) = d.ui_state_at(now_ms() + 60_000);
            assert!(stale_later, "running 且 60s 无新活动必须判 stale");
            assert_eq!(ui_later, "stale");
        }
        set_status(&id, Status::Done, None, None);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// T-31：读不到 turn 文件（跨机 / 未落盘）→ 退化 stale=false + ui_state=unknown，不抛错。
    #[test]
    fn ui_state_missing_turn_degrades_to_unknown() {
        let ws = std::env::temp_dir().join(format!("rsi-noturn-{}", now_ms()));
        std::fs::create_dir_all(&ws).unwrap();
        let mut p = plan("t-ui-unknown", "worker-a");
        p.workspace = ws.to_string_lossy().into_owned();
        p.session_id = "s-missing".to_string();
        let id = begin(&p);
        set_status(&id, Status::Running, None, None);
        let items = snapshot(Some("t-ui-unknown"), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["stale"], json!(false), "不知道 ≠ 卡住: {it}");
        assert_eq!(it["ui_state"], json!("unknown"), "{it}");
        set_status(&id, Status::Done, None, None);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// T-31 验收 A6：paused 夹具（status=paused）→ stale=false && ui_state=awaiting_user，
    /// 绝不能把「等你回答（ask_user）」误报成中断。
    #[test]
    fn ui_state_paused_fixture_is_awaiting_user() {
        let fixture = std::path::Path::new("D:/software/rsi-agent/.rsi/turns/t-1797750941303-c9ab61.json");
        assert!(fixture.is_file(), "paused 夹具必须在盘上: {}", fixture.display());
        let mut p = plan("t-ui-paused", "worker-a");
        p.workspace = "D:/software/rsi-agent".to_string();
        p.session_id = "to-rsi-agent-ui3-p1".to_string();
        let id = begin(&p);
        set_status(&id, Status::Running, None, None);
        let items = snapshot(Some("t-ui-paused"), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["stale"], json!(false), "paused 不是中断: {it}");
        assert_eq!(it["ui_state"], json!("awaiting_user"), "paused 必须报 awaiting_user: {it}");
        set_status(&id, Status::Done, None, None);
    }

    /// ③ 心跳优先：心跳新鲜 → active（即使 trace/turn 文件是旧的）；心跳断了 → stale。
    /// `progressing` 由 progress_ms 判：心跳活着但长期没进展 = 空转。
    #[test]
    fn heartbeat_drives_ui_state_and_progress() {
        let ws = std::env::temp_dir().join(format!("rsi-hb-{}", now_ms()));
        let hb_dir = ws.join(".rsi").join("heartbeat");
        std::fs::create_dir_all(&hb_dir).unwrap();
        let sid = format!("s-hb-{}", now_ms());
        let mut p = plan("t-ui-hb", "worker-a");
        p.workspace = ws.to_string_lossy().into_owned();
        p.session_id = sid.clone();
        let id = begin(&p);
        set_status(&id, Status::Running, None, None);

        let now = now_ms();
        let hb = |updated: u64, progress: u64| {
            json!({
                "session_id": sid,
                "turn_id": "t-1",
                "phase": "tool",
                "step": 7,
                "last_tool": "edit_file",
                "started_ms": now.saturating_sub(60_000),
                "updated_ms": updated,
                "progress_ms": progress,
            })
        };
        std::fs::write(hb_dir.join(format!("{sid}.json")), hb(now, now).to_string()).unwrap();
        let items = snapshot(Some("t-ui-hb"), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["ui_state"], json!("active"), "{it}");
        assert_eq!(it["stale"], json!(false), "{it}");
        assert_eq!(it["heartbeat_phase"], json!("tool"), "{it}");
        assert_eq!(it["heartbeat_step"], json!(7), "{it}");
        assert_eq!(it["heartbeat_last_tool"], json!("edit_file"), "{it}");
        assert_eq!(it["progressing"], json!(true), "刚有进展: {it}");

        // 心跳活着（刚刷）但 5 分钟没进展 → 空转：ui_state 仍 active，progressing=false。
        let old = now.saturating_sub(300_000);
        std::fs::write(hb_dir.join(format!("{sid}.json")), hb(now, old).to_string()).unwrap();
        let items = snapshot(Some("t-ui-hb"), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["ui_state"], json!("active"), "活着: {it}");
        assert_eq!(it["progressing"], json!(false), "长期没进展必须标空转: {it}");

        // 心跳断了（60s 未刷）→ stale，不再被 turn/trace mtime 误判为 active。
        std::fs::write(hb_dir.join(format!("{sid}.json")), hb(now.saturating_sub(60_000), old).to_string()).unwrap();
        let items = snapshot(Some("t-ui-hb"), 10);
        let it = items.iter().find(|v| v["delivery_id"] == json!(id)).unwrap();
        assert_eq!(it["ui_state"], json!("stale"), "{it}");
        assert_eq!(it["stale"], json!(true), "{it}");

        set_status(&id, Status::Done, None, None);
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// ② 交接状态机：queued → running → reported → delivered 逐跳落盘 + 快照可见。
    #[test]
    fn handoff_state_progresses_and_persists() {
        let sid = "t-handoff-state";
        let id = begin(&plan(sid, "worker-hs"));
        let item = |v: &Vec<Value>| {
            v.iter()
                .find(|x| x["delivery_id"] == json!(id))
                .cloned()
                .expect("条目必须可见")
        };
        assert_eq!(item(&snapshot(Some(sid), 10))["handoff_state"], json!("queued"));

        set_status(&id, Status::Running, None, None);
        assert_eq!(item(&snapshot(Some(sid), 10))["handoff_state"], json!("running"));

        set_status(&id, Status::Done, None, Some("ok".into()));
        assert_eq!(item(&snapshot(Some(sid), 10))["handoff_state"], json!("reported"));

        record_delivered(&id);
        assert_eq!(item(&snapshot(Some(sid), 10))["handoff_state"], json!("delivered"));

        // 落盘账本里按顺序出现 queued / running / reported / delivered
        let path = std::path::Path::new(&ledger_root()).join(".rsi/handoff-state.jsonl");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let states: Vec<String> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v.get("delivery_id").and_then(Value::as_str) == Some(id.as_str()))
            .filter_map(|v| v.get("state").and_then(Value::as_str).map(str::to_string))
            .collect();
        // 落盘账本里状态单调推进且以 delivered 收尾；共享测试账本超阈值被压缩时只保留后缀。
        assert_eq!(states.last().map(String::as_str), Some("delivered"), "落盘最新态: {states:?}");
        let full: Vec<String> = ["queued", "running", "reported", "delivered"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(full.ends_with(&states), "状态必须是完整序列的后缀（压缩只丢历史）: {states:?}");
    }

    /// notify_origin 两个用例都会 flush 共享 outbox；并行跑会互相代发对方的条目，必须串行。
    fn outbox_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct FakeHost {
        calls: Mutex<Vec<(String, Value)>>,
    }

    #[async_trait::async_trait]
    impl HostApi for FakeHost {
        async fn emit(&self, _event: agent_kernel_sdk::Event) -> agent_kernel_sdk::KernelResult<()> {
            Ok(())
        }
        async fn call_plugin(&self, env: Envelope) -> agent_kernel_sdk::KernelResult<Value> {
            self.calls.lock().unwrap().push((env.target.to_string(), env.payload));
            Ok(json!({"ok": true}))
        }
        fn now_mono(&self) -> u64 {
            0
        }
        #[allow(deprecated)]
        fn trace_id(&self) -> agent_kernel_sdk::TraceId {
            agent_kernel_sdk::TraceId::new()
        }
    }

    /// ① notify_origin 走 outbox：两步各一条 item（带 dedupe_key），重放幂等不二次发送，
    /// 两步 sent 后交接状态推进到 delivered。
    #[tokio::test]
    async fn notify_origin_enqueues_dedupes_and_marks_delivered() {
        let _guard = outbox_test_guard();
        let id = format!("dlv-no-{}", now_ms());
        let fake = Arc::new(FakeHost { calls: Mutex::new(Vec::new()) });
        let host: Arc<dyn HostApi> = fake.clone();
        let item = json!({
            "delivery_id": id,
            "agent": "worker-a",
            "session_id": "s-body-no",
            "status": "done",
            "elapsed_ms": 1500,
            "answer_preview": "答完了",
            "error": null,
            "task_id": "T-20261222-01",
        });
        let mine = |calls: &Vec<(String, Value)>| -> Vec<(String, Value)> {
            calls
                .iter()
                .filter(|(_, p)| {
                    p.get("dedupe_key").and_then(Value::as_str)
                        == Some(format!("{id}:done:wake").as_str())
                        || p.get("events")
                            .and_then(|e| e.get(0))
                            .and_then(|e| e.get("dedupe_key"))
                            .and_then(Value::as_str)
                            == Some(format!("{id}:done:body").as_str())
                })
                .cloned()
                .collect()
        };
        notify_origin(&host, "s-origin-no", &item).await;
        let calls = mine(&fake.calls.lock().unwrap());
        assert_eq!(calls.len(), 2, "两步各调一次: {calls:?}");
        assert_eq!(calls[0].0, "memory");
        assert_eq!(calls[0].1["op"], json!("trace.append"));
        assert_eq!(calls[0].1["events"][0]["dedupe_key"], json!(format!("{id}:done:body")));
        assert_eq!(calls[1].0, "agent-loop");
        assert_eq!(calls[1].1["op"], json!("queue/enqueue"));
        assert_eq!(calls[1].1["dedupe_key"], json!(format!("{id}:done:wake")));

        // 重放（同 delivery）：outbox 项已 sent → 不再发送第二次。
        notify_origin(&host, "s-origin-no", &item).await;
        assert_eq!(mine(&fake.calls.lock().unwrap()).len(), 2, "重放不得重复投递");

        // 两步 sent → 交接状态 delivered。
        let path = std::path::Path::new(&ledger_root()).join(".rsi/handoff-state.jsonl");
        let latest = read_jsonl(&path)
            .into_iter()
            .filter(|v| v.get("delivery_id").and_then(Value::as_str) == Some(id.as_str()))
            .last()
            .and_then(|v| v.get("state").and_then(Value::as_str).map(str::to_string));
        assert_eq!(latest.as_deref(), Some("delivered"));
    }

    /// 0.3.9：同一 delivery 先 failed（重启恢复）后 done（实际跑完）时，两次回执/唤醒都必须投递，
    /// 不能因为 dedupe_key 相同被吞掉。
    #[tokio::test]
    async fn notify_origin_keeps_done_after_failed() {
        let _guard = outbox_test_guard();
        let id = format!("dlv-fail-done-{}", now_ms());
        let fake = Arc::new(FakeHost { calls: Mutex::new(Vec::new()) });
        let host: Arc<dyn HostApi> = fake.clone();
        let base = json!({
            "delivery_id": id,
            "agent": "worker-a",
            "session_id": "s-body-fd",
            "status": "failed",
            "elapsed_ms": 800,
            "answer_preview": "主宿主重启导致投递中断",
            "error": "K505",
            "task_id": "T-20261224-09",
        });
        notify_origin(&host, "s-origin-fd", &base).await;
        let mut done = base.clone();
        done["status"] = json!("done");
        done["answer_preview"] = json!("答完了");
        done["error"] = Value::Null;
        notify_origin(&host, "s-origin-fd", &done).await;
        let calls = fake.calls.lock().unwrap().clone();
        let keys: Vec<String> = calls
            .iter()
            .filter_map(|(_, p)| {
                p.get("dedupe_key")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        p.get("events")
                            .and_then(|e| e.get(0))
                            .and_then(|e| e.get("dedupe_key"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
            })
            .filter(|k| k.starts_with(&id))
            .collect();
        assert_eq!(
            keys,
            vec![
                format!("{id}:failed:body"),
                format!("{id}:failed:wake"),
                format!("{id}:done:body"),
                format!("{id}:done:wake"),
            ],
            "failed 与 done 必须各有独立 dedupe key: {calls:?}"
        );
    }

    /// ② 补账：reported + outbox 两步都已 sent（送达后、delivered 落盘前崩溃）→ 补写 delivered。
    #[tokio::test]
    async fn reconcile_marks_delivered_when_outbox_all_sent() {
        let id = format!("dlv-rc-sent-{}", now_ms());
        append_handoff_state_fields(&id, "reported", "worker-a", "s-body-rc", None, "lane-rc", None);
        crate::outbox::enqueue(&id, "body", "s-body-rc", "memory", json!({"op": "trace.append"}));
        crate::outbox::enqueue(&id, "wake", "s-origin-rc", "agent-loop", json!({"op": "queue/enqueue"}));
        crate::outbox::test_append_sent(&id, "body");
        crate::outbox::test_append_sent(&id, "wake");
        assert!(reconcile_undelivered(None).await >= 1);
        let path = std::path::Path::new(&ledger_root()).join(".rsi/handoff-state.jsonl");
        let latest = read_jsonl(&path)
            .into_iter()
            .filter(|v| v.get("delivery_id").and_then(Value::as_str) == Some(id.as_str()))
            .last()
            .and_then(|v| v.get("state").and_then(Value::as_str).map(str::to_string));
        assert_eq!(latest.as_deref(), Some("delivered"));
    }

    /// ② 排队状态落盘：同车道第二单等待时写 `queued`（position/blocked_by/lane），
    /// 放行后由 set_status(Running) 写 `running`。
    #[tokio::test]
    async fn queued_state_persists_position_and_blocker() {
        let sid = "t-queue-persist";
        let mut p1 = plan(sid, "worker-a");
        p1.lane = "L-qp".to_string();
        let first = begin(&p1);
        let mut p2 = plan(sid, "worker-a");
        p2.lane = "L-qp".to_string();
        let second = begin(&p2);
        let waiting_id = second.clone();
        let handle = tokio::spawn(async move {
            wait_for_turn("worker-a", "L-qp", &waiting_id).await
        });
        tokio::time::sleep(Duration::from_millis(400)).await;

        let hs_path = std::path::Path::new(&ledger_root()).join(".rsi/handoff-state.jsonl");
        let latest_for = |id: &str| -> Option<Value> {
            read_jsonl(&hs_path)
                .into_iter()
                .filter(|v| v.get("delivery_id").and_then(Value::as_str) == Some(id))
                .last()
        };
        let ev = latest_for(&second).expect("第二单必须落 queued 状态");
        assert_eq!(ev["state"], json!("queued"), "{ev}");
        assert_eq!(ev["detail"]["position"], json!(1), "{ev}");
        assert_eq!(ev["detail"]["blocked_by"], json!(first), "{ev}");
        assert_eq!(ev["detail"]["lane"], json!("L-qp"), "{ev}");

        set_status(&first, Status::Done, None, None);
        assert!(handle.await.unwrap(), "第一单收尾后第二单应放行");
        set_status(&second, Status::Running, None, None);
        let ev = latest_for(&second).unwrap();
        assert_eq!(ev["state"], json!("running"), "{ev}");
        set_status(&second, Status::Done, None, None);
    }

    /// ② 规则数据化：next_action 由 status 推导，wake_text 使用 item.next_action 优先。
    #[test]
    fn next_action_is_derived_from_status_and_wake_text_prefers_it() {
        assert!(next_action("timeout").contains("拍板") && next_action("timeout").contains("进度"));
        assert!(next_action("done").contains("自检"));
        assert!(next_action("failed").contains("自检"));
        let item = json!({
            "delivery_id": "dlv-na", "agent": "worker-a", "session_id": "s1",
            "status": "done", "elapsed_ms": 1_000,
            "next_action": "自定义动作：只做这一件事",
        });
        let t = wake_text(&item);
        assert!(t.contains("建议动作：自定义动作：只做这一件事"), "{t}");
        // 缺 next_action 时回退到 status 推导
        let item2 = json!({
            "delivery_id": "dlv-na2", "agent": "worker-a", "session_id": "s1",
            "status": "timeout", "elapsed_ms": 1_000,
        });
        assert!(wake_text(&item2).contains(next_action("timeout")));
    }

    /// 0.3.2：极简调度状态（仅本轮上下文）——在办任务与最近回执都要出现；空输入不注入。
    #[test]
    fn format_state_note_lists_open_tasks_and_recent_receipts() {
        let open = vec![json!({
            "delivery_id": "dlv-note-1", "agent": "worker-a", "session_id": "lane-note-1",
            "task_id": "T-20261222-01", "status": "running", "elapsed_ms": 12_000,
        })];
        let receipts = vec![json!({
            "task_id": "T-20261222-00", "from": "worker-b", "status": "done",
            "text": "结论：已完成\n证据：cargo test 通过",
        })];
        let note = format_state_note(&open, &receipts);
        assert!(note.contains("在办任务"), "{note}");
        assert!(note.contains("T-20261222-01") && note.contains("worker-a") && note.contains("running"), "{note}");
        assert!(note.contains("dlv-note-1") && note.contains("lane-note-1"), "{note}");
        assert!(note.contains("最近回执"), "{note}");
        assert!(note.contains("T-20261222-00") && note.contains("worker-b") && note.contains("已完成"), "{note}");
        assert!(format_state_note(&[], &[]).is_empty(), "没有在办与回执时不注入空段");
    }

    /// ② 补账：从落盘账（deliveries 终态 + transcript receipt）重建回执 item。
    #[test]
    fn receipt_item_rebuilt_from_ledger_records() {
        let dv = json!({
            "delivery_id": "dlv-rc-build",
            "agent": "worker-a",
            "session_id": "s-body-build",
            "origin_session": "s-origin-build",
            "task_id": "T-20261222-02",
            "status": "done",
            "created_ms": 1000,
            "started_ms": 1100,
            "finished_ms": 5000,
            "error": null,
        });
        let receipt = json!({
            "ts": 5000, "kind": "receipt", "delivery_id": "dlv-rc-build",
            "status": "done", "elapsed_ms": 3900, "text": "答复全文", "error": null,
        });
        let item = receipt_item_from_ledger("dlv-rc-build", &dv, Some(&receipt));
        assert_eq!(item["delivery_id"], json!("dlv-rc-build"));
        assert_eq!(item["agent"], json!("worker-a"));
        assert_eq!(item["session_id"], json!("s-body-build"));
        assert_eq!(item["status"], json!("done"));
        assert_eq!(item["elapsed_ms"], json!(3900));
        assert_eq!(item["answer_preview"], json!("答复全文"));
        assert_eq!(item["task_id"], json!("T-20261222-02"));
        // 没有 transcript receipt 时回退到 deliveries 时间差、正文为空（不编造）。
        let item = receipt_item_from_ledger("dlv-rc-build", &dv, None);
        assert_eq!(item["elapsed_ms"], json!(3900), "finished-started = 5000-1100");
        assert_eq!(item["answer_preview"], json!(""));
    }

    /// ② 交接状态账压缩：每单只留最新状态行，坏行清掉，读侧拿到的仍是最新状态。
    #[test]
    fn handoff_state_compacts_to_latest_per_delivery() {
        let path = std::env::temp_dir().join(format!("rsi-handoff-compact-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let lines = [
            json!({"ts":1,"delivery_id":"d1","state":"queued"}),
            json!({"ts":2,"delivery_id":"d1","state":"running"}),
            json!({"ts":3,"delivery_id":"d1","state":"reported"}),
            json!({"ts":4,"delivery_id":"d2","state":"queued"}),
            json!({"ts":5,"delivery_id":"d2","state":"delivered"}),
        ];
        let text: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&path, format!("{text}garbage\n")).unwrap();
        let threshold = std::fs::metadata(&path).unwrap().len();
        assert!(compact_handoff_state_at(&path, 100, threshold), "超阈值 → 压缩");
        let after = std::fs::read_to_string(&path).unwrap();
        let got: Vec<Value> = after.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(got.len(), 2, "每单只留最新一行: {after}");
        assert_eq!(got[0]["delivery_id"], json!("d1"));
        assert_eq!(got[0]["state"], json!("reported"));
        assert_eq!(got[1]["delivery_id"], json!("d2"));
        assert_eq!(got[1]["state"], json!("delivered"));
        // 再压一次：无可丢行 → 不重写（避免阈值附近每次 persist 整份重写）。
        assert!(!compact_handoff_state_at(&path, 100, threshold), "无可丢行不得重写");
        let _ = std::fs::remove_file(&path);
    }

    /// ② 交接状态账过期策略：终态超窗口丢弃，未终结态永远保留；只留最新行。
    #[test]
    fn handoff_state_expires_terminal_but_keeps_open_states() {
        let path = std::env::temp_dir().join(format!("rsi-handoff-expire-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let now = 100 * 24 * 60 * 60 * 1000u64;
        let old = now - HANDOFF_TERMINAL_RETAIN_MS - 1;
        let lines = [
            json!({"ts":old,"delivery_id":"d-done","state":"delivered"}),
            json!({"ts":old,"delivery_id":"d-open","state":"running"}),
            json!({"ts":old,"delivery_id":"d-open","state":"reported"}),
            json!({"ts":now,"delivery_id":"d-fresh","state":"delivered"}),
        ];
        let text: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&path, &text).unwrap();
        let threshold = std::fs::metadata(&path).unwrap().len() - 1;
        assert!(compact_handoff_state_at(&path, now, threshold), "有过期终态 → 压缩");
        let after = std::fs::read_to_string(&path).unwrap();
        let got: Vec<Value> = after.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(got.len(), 2, "过期终态被丢、未终结态留最新、窗口内终态保留: {after}");
        assert_eq!(got[0]["delivery_id"], json!("d-open"));
        assert_eq!(got[0]["state"], json!("reported"));
        assert_eq!(got[1]["delivery_id"], json!("d-fresh"));
        assert_eq!(got[1]["state"], json!("delivered"));
        assert!(!compact_handoff_state_at(&path, now, threshold), "再压无变化 → 不重写");
        let _ = std::fs::remove_file(&path);
    }
}
