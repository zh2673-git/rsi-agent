//! 回合级心跳（③）：活动回合期间周期写 `.rsi/heartbeat/<session>.json`。
//!
//! 为什么需要：此前调度台判「任务 agent 还在不在跑」只能看 trace 文件 mtime
//! （dispatch.rs 的 stale 判据，30s 阈值）。mtime 只能说明「文件刚被写过」——
//! 长 LLM 调用期间 trace 不追加事件，会被误判 stale；反过来模型反复读文件但
//! 不产出（空转），mtime 却是新的。心跳把两个信号分开：
//!
//! - `updated_ms`：**活性**（循环进程还在，后台 ticker 每 5s 刷新）；
//! - `progress_ms` / `step`：**进展**（每完成一次 LLM 调用或工具调用才推进）。
//!
//! 读侧（dispatch.rs `ui_state` / `board.py activity`）据此区分：
//! 活且在推进 = active；活着但长期不推进 = 空转（progressing=false）；心跳断了 = stale。

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 心跳刷新间隔：远小于读侧 stale 阈值（缺省 15s），一次抖动不误报。
const BEAT_INTERVAL: Duration = Duration::from_secs(5);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 会话名安全化（与 dispatch.rs 的 trace 候选路径同一规则）：防路径穿越。
pub(super) fn safe_session(session_id: &str) -> String {
    session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect()
}

/// 心跳目录：与 turn.rs 同源（`RSI_HOME` → `WORKSPACE_ROOT` → cwd）。
/// `RSI_HEARTBEAT_DIR` 可覆盖（测试隔离用）。
fn heartbeat_root() -> Option<PathBuf> {
    // 单测隔离到临时目录：避免 cargo test 在 crate 目录下长出 `.rsi/heartbeat/`。
    if cfg!(test) {
        return Some(std::env::temp_dir().join("rsi-heartbeat-test"));
    }
    if let Ok(v) = std::env::var("RSI_HEARTBEAT_DIR") {
        let v = v.trim();
        if !v.is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    for key in ["RSI_HOME", "WORKSPACE_ROOT"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(PathBuf::from(v).join(".rsi").join("heartbeat"));
            }
        }
    }
    std::env::current_dir().ok().map(|p| p.join(".rsi").join("heartbeat"))
}

struct State {
    session_id: String,
    turn_id: String,
    phase: &'static str,
    step: u64,
    last_tool: String,
    started_ms: u64,
    updated_ms: u64,
    progress_ms: u64,
}

fn snapshot_json(st: &State) -> Value {
    json!({
        "session_id": st.session_id,
        "turn_id": st.turn_id,
        "phase": st.phase,
        "step": st.step,
        "last_tool": st.last_tool,
        "started_ms": st.started_ms,
        "updated_ms": st.updated_ms,
        "progress_ms": st.progress_ms,
    })
}

/// 原子替换写（tmp + rename）：读侧不会读到半份 JSON（同 turn.rs）。
fn write_beat(path: &PathBuf, state: &Arc<Mutex<State>>) {
    let Ok(st) = state.lock() else { return };
    let text = snapshot_json(&st).to_string();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// 活动回合的心跳句柄。`Drop` 时停 ticker 并删文件——回合退出（收敛/暂停/取消/报错）
/// 都不再有心跳文件，读侧据此判定「已不在跑」。
pub(super) struct Heartbeat {
    path: PathBuf,
    state: Arc<Mutex<State>>,
    active: Arc<AtomicBool>,
    ticker: Option<tokio::task::JoinHandle<()>>,
}

impl Heartbeat {
    pub(super) fn start(session_id: &str, turn_id: &str) -> Option<Self> {
        let root = heartbeat_root()?;
        if std::fs::create_dir_all(&root).is_err() {
            return None;
        }
        let path = root.join(format!("{}.json", safe_session(session_id)));
        let now = now_ms();
        let state = Arc::new(Mutex::new(State {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            phase: "plan",
            step: 0,
            last_tool: String::new(),
            started_ms: now,
            updated_ms: now,
            progress_ms: now,
        }));
        write_beat(&path, &state);
        let active = Arc::new(AtomicBool::new(true));
        // 没有 tokio 运行时（纯单测）就不起 ticker：心跳仍可手写，不影响主逻辑。
        let ticker = tokio::runtime::Handle::try_current().ok().map(|_| {
            let st = state.clone();
            let act = active.clone();
            let p = path.clone();
            tokio::spawn(async move {
                let mut iv = tokio::time::interval(BEAT_INTERVAL);
                iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                iv.tick().await; // 第一次立即返回：start 已写过，跳过
                loop {
                    iv.tick().await;
                    if !act.load(Ordering::SeqCst) {
                        break;
                    }
                    {
                        let Ok(mut s) = st.lock() else { break };
                        s.updated_ms = now_ms();
                    }
                    write_beat(&p, &st);
                }
            })
        });
        Some(Self { path, state, active, ticker })
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        {
            let Ok(mut s) = self.state.lock() else { return };
            s.updated_ms = now_ms();
            f(&mut s);
        }
        write_beat(&self.path, &self.state);
    }

    /// 进入 LLM 调用阶段（长调用期间由 ticker 维持活性，不计进展）。
    pub(super) fn beat_llm(&self) {
        self.update(|s| s.phase = "llm");
    }

    /// 一轮 LLM 返回：计一步进展。
    pub(super) fn beat_plan_done(&self) {
        self.update(|s| {
            s.phase = "act";
            s.step += 1;
            s.progress_ms = now_ms();
        });
    }

    /// 开始执行工具：记工具名并计一步进展。
    pub(super) fn beat_tool(&self, tool: &str) {
        self.update(|s| {
            s.phase = "tool";
            s.last_tool = tool.to_string();
            s.step += 1;
            s.progress_ms = now_ms();
        });
    }

    /// 波次收尾 / 观察阶段（不推进 step）。
    pub(super) fn beat_observe(&self) {
        self.update(|s| s.phase = "observe");
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
        if let Some(h) = self.ticker.take() {
            h.abort();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
