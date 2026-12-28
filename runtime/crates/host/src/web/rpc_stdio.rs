//! 可复用 NDJSON JSON-RPC 2.0 stdio 客户端（供 ACP 外部 CLI 与 DeepSeek Harness SDK/ACP 使用）。
//!
//! 事件约定（`subscribe()` 收到的 JSON 帧）：
//! - `{"_rpc":"notify", "method":"...", "params":{...}}`：服务端通知
//! - `{"_rpc":"server_request", "id":..., "method":"...", "params":{...}}`：服务端反向请求
//!   调用方处理后用 `client.respond(&id, result)` 或 `client.respond_error(&id, code, msg)` 回复
//! - `{"_rpc":"stderr", "text":"..."}`：标准错误一行（截断 1000 字）
//! - `{"_rpc":"exit"}`：stdout EOF，进程退出或管道关闭

use super::ext_util::{kill_pid_tree, now_ms};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{broadcast, oneshot, Mutex as AsyncMutex};

struct Inner {
    child: AsyncMutex<Child>,
    stdin: AsyncMutex<ChildStdin>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    next_id: AtomicU64,
    events_tx: broadcast::Sender<Value>,
    dead: AtomicBool,
}

#[derive(Clone)]
pub struct RpcClient {
    inner: Arc<Inner>,
}

impl RpcClient {
    pub async fn spawn(
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        envs: &[(String, String)],
    ) -> Result<Self, String> {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("启动 {program} 失败: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "无法取得 stdout".to_string())?;
        let stderr = child.stderr.take().ok_or_else(|| "无法取得 stderr".to_string())?;
        let stdin = child.stdin.take().ok_or_else(|| "无法取得 stdin".to_string())?;
        let (events_tx, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            child: AsyncMutex::new(child),
            stdin: AsyncMutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            events_tx: events_tx.clone(),
            dead: AtomicBool::new(false),
        });

        // stdout 逐行 NDJSON 解析
        let inner_rd = inner.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            loop {
                match reader.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                            continue; // 非 JSON 噪声行忽略（部分 CLI 启动横幅）
                        };
                        let has_method = v.get("method").and_then(Value::as_str).is_some();
                        if has_method {
                            if v.get("id").map_or(false, |x| !x.is_null()) {
                                let _ = inner_rd.events_tx.send(json!({
                                    "_rpc": "server_request",
                                    "id": v.get("id").cloned().unwrap_or(Value::Null),
                                    "method": v.get("method").cloned().unwrap_or(Value::Null),
                                    "params": v.get("params").cloned().unwrap_or(json!({})),
                                    "ts": now_ms(),
                                }));
                            } else {
                                let _ = inner_rd.events_tx.send(json!({
                                    "_rpc": "notify",
                                    "method": v.get("method").cloned().unwrap_or(Value::Null),
                                    "params": v.get("params").cloned().unwrap_or(json!({})),
                                    "ts": now_ms(),
                                }));
                            }
                        } else if let Some(id) = v.get("id").and_then(Value::as_u64) {
                            let tx = {
                                inner_rd
                                    .pending
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .remove(&id)
                            };
                            if let Some(tx) = tx {
                                let _ = tx.send(v);
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            inner_rd.dead.store(true, Ordering::SeqCst);
            let txs: Vec<_> = inner_rd
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .map(|(_, tx)| tx)
                .collect();
            for tx in txs {
                let _ = tx.send(json!({"error": {"code": -32000, "message": "子进程管道已关闭"}}));
            }
            let _ = inner_rd.events_tx.send(json!({"_rpc": "exit", "ts": now_ms()}));
        });

        // stderr 转发（避免管道缓冲写满导致子进程死锁）
        let tx_err = events_tx;
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let short: String = line.chars().take(1000).collect();
                let _ = tx_err.send(json!({"_rpc": "stderr", "text": short, "ts": now_ms()}));
            }
        });

        Ok(Self { inner })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.inner.events_tx.subscribe()
    }

    pub fn is_dead(&self) -> bool {
        self.inner.dead.load(Ordering::SeqCst)
    }

    pub async fn request(&self, method: &str, params: Value, timeout: std::time::Duration) -> Result<Value, String> {
        if self.is_dead() {
            return Err("RPC 子进程已退出".into());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let line = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        {
            let mut w = self.inner.stdin.lock().await;
            let wr = w.write_all(line.as_bytes()).await;
            match wr {
                Ok(()) => {
                    if let Err(e) = w.flush().await {
                        self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        return Err(format!("flush stdin 失败: {e}"));
                    }
                }
                Err(e) => {
                    self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    return Err(format!("写入 stdin 失败: {e}"));
                }
            }
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(format!("RPC {method} 通道关闭")),
            Err(_) => {
                self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(format!("RPC {method} 超时（{}s）", timeout.as_secs()))
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let line = format!("{}\n", json!({"jsonrpc": "2.0", "method": method, "params": params}));
        let mut w = self.inner.stdin.lock().await;
        w.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
        w.flush().await.map_err(|e| e.to_string())
    }

    /// 回复服务端反向请求（ACP id 可能是字符串或数字，原样回传）。
    pub async fn respond(&self, id: &Value, result: Value) -> Result<(), String> {
        let line = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": result}));
        let mut w = self.inner.stdin.lock().await;
        w.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
        w.flush().await.map_err(|e| e.to_string())
    }

    pub async fn respond_error(&self, id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.respond(id, json!({"error": {"code": code, "message": message}})).await
    }

    pub async fn kill(&self) {
        let mut child = self.inner.child.lock().await;
        if let Some(pid) = child.id() {
            kill_pid_tree(pid).await;
        }
        let _ = child.start_kill();
        self.inner.dead.store(true, Ordering::SeqCst);
    }
}
