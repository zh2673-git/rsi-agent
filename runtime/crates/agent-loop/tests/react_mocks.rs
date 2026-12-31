//! 纯 Rust 集成测试：用 InProcess mock 插件替代三个 guest，验证 ReAct 循环本身。
//! 不需要 python/node 环境。

use agent_kernel_kernel::Kernel;
use agent_kernel_sdk::*;
use async_trait::async_trait;
use react_agent_agent_loop::{new as agent_loop, ChatReq, MemoryMsg};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---- mock 插件骨架 ----------------------------------------------------------

type BoxFut = Pin<Box<dyn Future<Output = Value> + Send>>;

struct MockPlugin {
    manifest: Manifest,
    on: Arc<dyn Fn(&Envelope) -> BoxFut + Send + Sync>,
}

impl MockPlugin {
    fn simple(name: &str, caps: &[&str], on: impl Fn(&Envelope) -> Value + Send + Sync + 'static) -> PluginInstance {
        Self::plug(name, caps, Semantics::Serial, Arc::new(move |env| {
            let v = on(env);
            Box::pin(async move { v })
        }))
    }

    /// Concurrent 语义 + 异步处理器：验证并行行为的用例用（Serial 会被内核按插件串行化）。
    fn concurrent_async(
        name: &str,
        caps: &[&str],
        on: impl Fn(&Envelope) -> BoxFut + Send + Sync + 'static,
    ) -> PluginInstance {
        Self::plug(name, caps, Semantics::Concurrent, Arc::new(on))
    }

    fn plug(name: &str, caps: &[&str], semantics: Semantics, on: Arc<dyn Fn(&Envelope) -> BoxFut + Send + Sync>) -> PluginInstance {
        Arc::new(Self {
            manifest: Manifest {
                name: PluginId::new(name),
                kind: PluginKind::Capability,
                version: Version::new(0, 1, 0),
                api_version: ApiVersion::new(1, 0),
                capabilities: caps.iter().map(|c| Capability::new(*c)).collect(),
                dependencies: vec![],
                domain: Domain::InProcess,
                semantics,
                priority: 1,
                max_inflight: Some(8),
                fuel_limit: None,
                host_timeout_ms: None,
                epoch_interval_ms: None,
                subscriptions: vec![],
            },
            on,
        })
    }
}

#[async_trait]
impl Plugin for MockPlugin {
    fn id(&self) -> PluginId {
        self.manifest.name.clone()
    }
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    async fn init(&self, _ctx: &PluginContext) -> KernelResult<()> {
        Ok(())
    }
    async fn on_event(&self, env: Envelope) -> KernelResult<Value> {
        Ok((self.on)(&env).await)
    }
    fn destroy(&self) -> KernelResult<()> {
        Ok(())
    }
}

// ---- mock 组件 --------------------------------------------------------------

fn mock_memory(state: Arc<Mutex<Vec<MemoryMsg>>>) -> PluginInstance {
    MockPlugin::simple("memory", &["memory.session"], move |env| {
        let payload = &env.payload;
        match payload.get("op").and_then(|v| v.as_str()) {
            Some("get") => json!({"ok": true, "messages": state.lock().unwrap().clone()}),
            Some("append") => {
                let msgs: Vec<MemoryMsg> =
                    serde_json::from_value(payload.get("messages").cloned().unwrap_or(Value::Null)).unwrap_or_default();
                state.lock().unwrap().extend(msgs);
                json!({"ok": true})
            }
            Some("summarize") => {
                // 与真实 memory 插件同构的水位效果：历史裁为最近 keep_last 条
                // （压缩标记消息由真实侧合成，mock 略去——测试只观测水位与触发与否）
                let keep = payload.get("keep_last").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let mut st = state.lock().unwrap();
                if keep > 0 && st.len() > keep {
                    let split = st.len() - keep;
                    *st = st.split_off(split);
                }
                json!({"ok": true})
            }
            // P1：只读汇总接口（本 mock 无 trace 存储 → 空状态：0 条事件、空技能集）。
            // 不补这两个分支会让 agent-loop 每次 chat 都收到 K400，虽不致命但会把
            // 「mock 缺 op」伪装成「trace 读失败」，后续排查极难。
            Some("trace.meta") => json!({"ok": true, "exists": false, "size": 0, "mtime_ms": 0,
                                        "total_events": 0, "end_cursor": 0}),
            Some("session.skills") => json!({"ok": true, "skills": []}),
            _ => json!({"ok": false, "error": {"code": "K400", "message": "bad op"}}),
        }
    })
}

/// 脚本化 LLM：按序弹出响应；耗尽后复用最后一个。
fn mock_llm(script: Vec<Value>) -> PluginInstance {
    let seq = Arc::new(Mutex::new(script));
    MockPlugin::simple("llm-adapter", &["llm.chat"], move |_env| {
        let mut s = seq.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap_or_else(|| json!({"ok": false}))
        }
    })
}

fn mock_tools(result: Value) -> PluginInstance {
    MockPlugin::simple("tools", &["tools.exec"], move |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [{"name": "calculator", "description": "math", "parameters": {}}]}),
        Some("call") => result.clone(),
        _ => json!({"ok": false}),
    })
}

/// assets mock：skills.list/load + prompts.get。
fn mock_assets(skill_content: &'static str) -> PluginInstance {
    MockPlugin::simple("assets", &["assets.registry"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.list") => json!({"ok": true, "skills": [{"name": "demo", "description": "A demo skill."}]}),
            Some("skills.load") => json!({"ok": true, "content": skill_content}),
            Some("prompts.get") => json!({"ok": true, "content": "PROMPT_TEMPLATE"}),
            _ => json!({"ok": false, "error": {"code": "K400", "message": "bad op"}}),
        }
    })
}

/// 捕获发给 LLM 的 messages，供提示词组装/历史水位断言。
fn mock_llm_capturing(script: Vec<Value>, captured: Arc<Mutex<Vec<Vec<Value>>>>) -> PluginInstance {
    let seq = Arc::new(Mutex::new(script));
    MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        if let Some(msgs) = env.payload.get("messages").and_then(|m| m.as_array()) {
            captured.lock().unwrap().push(msgs.clone());
        }
        let mut s = seq.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap_or_else(|| json!({"ok": false}))
        }
    })
}

// ---- 测试工具 ---------------------------------------------------------------

/// 操作进程级 env 的用例必须先拿这把锁（cargo test 默认多线程并行，
/// env 是进程全局的——COMPACT_*/HISTORY_LIMIT/AGENT_SYSTEM_PROMPT 互扰）。
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

async fn boot(plugins: Vec<PluginInstance>) -> Arc<Kernel> {
    // 每个用例都经 boot 起内核：回合目录在这里统一隔离一次即可（进程级幂等）。
    // 否则 turns_root() 三档 env 全空时回落 cwd，cargo test 会往 crate 目录写账。
    isolate_turns_dir();
    let kernel = Kernel::new(GlobalConfig { node_id: "test".into(), max_total_inflight: 32 });
    for p in plugins {
        kernel.register(p).await;
    }
    kernel
}

async fn chat(kernel: &Kernel, user_text: &str) -> Value {
    kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s1", "user_text": user_text}),
        ))
        .await
        .expect("dispatch chat")
}

fn tool_call_resp(calls: Value) -> Value {
    json!({"ok": true, "content": null, "tool_calls": calls, "model": "mock", "finish_reason": "tool_calls"})
}

/// env 尾消息（P0 prompt caching 0.3.6）：chat.rs 把它作为**独立尾消息**注入
/// （`plan_with_retry(..., None, env_tail.as_ref())`），位置在 tool 观察之后。
/// 于是 `msgs.last()` 拿到的是一条 role=user 的「环境上下文」，而不是工具观察——
/// 所有「读观察内容」的断言都必须跳过它，否则取到的是环境噪声。
fn is_env_tail(m: &Value) -> bool {
    m["role"] == json!("user")
        && m["content"].as_str().map(|s| s.starts_with("[环境上下文")).unwrap_or(false)
}

/// 最近一条 tool 观察（跳过 env 尾消息）；没有 tool 观察时回退到最后一条。
fn last_tool_msg(msgs: &[Value]) -> &Value {
    msgs.iter()
        .rev()
        .find(|m| m["role"] == json!("tool"))
        .or_else(|| msgs.last())
        .expect("messages 非空")
}

// ---- 用例 -------------------------------------------------------------------

#[tokio::test]
async fn ask_user_pauses_the_turn_and_reply_resumes_it() {
    // G 轮：`ask_user` 是**暂停**而不是结束。
    //
    // 反证设计（四处，缺一即算不上验证）：
    //  ① 第一轮返回 paused=true 且回合状态落成 `paused`（不是 done）；
    //  ② 暂停时**没有**再调一次 LLM（否则暂停就只是「多花一次钱说我等你」）；
    //  ③ 回复后同一个 turn_id 继续（不新建回合），且工作集里能看到「我问了、用户答了」；
    //  ④ 回复后正常收敛为 done。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let turns = std::env::temp_dir().join(format!("rsi-turn-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&turns);
    std::env::set_var("RSI_TURNS_DIR", &turns);
    let _env_turns = EnvGuard(vec![("RSI_TURNS_DIR", Some(turns.to_string_lossy().to_string()))]);

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        // r1：模型决定问用户
        tool_call_resp(json!([{"id": "ask1", "name": "ask_user",
            "arguments": {"question": "要 A 还是 B？", "options": ["A", "B"]}}])),
        // r2（回复后）：收敛
        json!({"ok": true, "content": "按你选的 A 做完了", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let seq = Arc::new(Mutex::new(llm_script));
    let c2 = caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        c2.lock().unwrap().push(env.payload.clone());
        let mut s = seq.lock().unwrap();
        if s.len() > 1 { s.remove(0) } else { s.first().cloned().unwrap() }
    });
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;

    let r1 = chat(&kernel, "帮我做件事").await;
    assert_eq!(r1["ok"], json!(true), "暂停不是失败: {r1}");
    assert_eq!(r1["paused"], json!(true), "ask_user 应让回合暂停: {r1}");
    assert_eq!(r1["turn_status"], json!("paused"), "{r1}");
    assert_eq!(r1["answer"], json!("要 A 还是 B？"), "答案位放问题本身（前端直接渲染提问卡）");
    let turn_id = r1["turn_id"].as_str().expect("turn_id").to_string();
    let pending_call = r1["pending"]["tool_call_id"].as_str().expect("tool_call_id").to_string();
    assert_eq!(pending_call, "ask1", "回复要按这条调用的 id 接回去");

    // ② 暂停时不该再调 LLM：只有 r1 那一次
    assert_eq!(caps.lock().unwrap().len(), 1, "暂停后不该再花一次 LLM 调用: {:?}", caps.lock().unwrap().len());

    // trace 里有 turn_paused 事件（前端据此渲染提问卡）
    assert!(
        events.lock().unwrap().iter().any(|e| e["type"] == json!("turn_paused")),
        "turn_paused 事件缺失: {:?}",
        events.lock().unwrap()
    );

    // ③ 回复：复用同一 turn_id
    let reply = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s1", "user_text": "选 A",
                   "turn_id": turn_id, "tool_reply": {"tool_call_id": pending_call, "answer": "选 A"}}),
        ))
        .await
        .expect("dispatch reply");
    assert_eq!(reply["ok"], json!(true), "{reply}");
    assert_eq!(reply["turn_id"], json!(turn_id), "回复必须续在同一回合，不能新开");
    assert_eq!(reply["turn_status"], json!("done"), "{reply}");
    assert_eq!(reply["answer"], json!("按你选的 A 做完了"), "{reply}");

    // 工作集里能看到「我问了、用户答了」（而不是孤立的 tool 结果）
    let c = caps.lock().unwrap();
    assert_eq!(c.len(), 2, "回复后恰再调一次 LLM: {}", c.len());
    let seen = serde_json::to_string(&c[1]["messages"]).unwrap_or_default();
    assert!(seen.contains("要 A 还是 B？"), "工作集要带原问题: {seen}");
    assert!(seen.contains("选 A"), "工作集要带用户回答: {seen}");

    let _ = &_env_turns;
    let _ = std::fs::remove_dir_all(&turns);
}

#[tokio::test]
async fn reply_to_non_paused_turn_is_rejected() {
    // 回复一个已收敛的回合 = 确定性 K409。静默放行会让「回复了却没接上」
    // 表现为「模型又开始重新规划」，那是最难查的一种失败。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let turns = std::env::temp_dir().join(format!("rsi-turn-e2e2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&turns);
    let _env_turns = EnvGuard(vec![("RSI_TURNS_DIR", Some(turns.to_string_lossy().to_string()))]);

    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r1 = chat(&kernel, "随便问问").await;
    let turn_id = r1["turn_id"].as_str().expect("turn_id").to_string();
    assert_eq!(r1["turn_status"], json!("done"));

    let reply = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s1", "user_text": "回答",
                   "turn_id": turn_id, "tool_reply": {"tool_call_id": "ghost", "answer": "x"}}),
        ))
        .await
        .expect("dispatch");
    assert_eq!(reply["ok"], json!(false), "已收敛的回合不接受回复: {reply}");
    assert_eq!(reply["error"]["code"], json!("K409"), "{reply}");

    let _ = &_env_turns;
    let _ = std::fs::remove_dir_all(&turns);
}

#[tokio::test]
async fn turn_replay_returns_cursor_range_not_events() {
    // 补播返回的是**游标区间**不是事件本体：事件经 trace.read(after=…) 分页拉，
    // 于是补播不引入第二个事件通道，也就不可能与 trace 不一致。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let turns = std::env::temp_dir().join(format!("rsi-turn-e2e3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&turns);
    let _env_turns = EnvGuard(vec![("RSI_TURNS_DIR", Some(turns.to_string_lossy().to_string()))]);

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        mock_llm(vec![json!({"ok": true, "content": "ok", "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "跑一轮").await;
    let turn_id = r["turn_id"].as_str().expect("turn_id").to_string();

    let rep = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "turn/replay", "session_id": "s1", "turn_id": turn_id, "after_seq": 0}),
        ))
        .await
        .expect("dispatch replay");
    assert_eq!(rep["ok"], json!(true), "{rep}");
    assert_eq!(rep["turn_id"], json!(turn_id));
    assert_eq!(rep["status"], json!("done"));
    // 关键：给区间不给事件
    assert!(rep.get("from_cursor").is_some(), "{rep}");
    assert!(rep.get("end_cursor").is_some(), "{rep}");
    assert!(rep.get("events").is_none(), "补播不该回事件本体（那是 trace.read 的职责）: {rep}");

    // 未知 turn → K404 而不是空成功（「找不到」与「没有新内容」是两件事）
    let miss = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "turn/replay", "session_id": "s1", "turn_id": "t-does-not-exist"}),
        ))
        .await
        .expect("dispatch");
    assert_eq!(miss["error"]["code"], json!("K404"), "{miss}");

    // turn/list 能列出这段会话的回合
    let list = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "turn/list", "session_id": "s1"}),
        ))
        .await
        .expect("dispatch list");
    assert_eq!(list["ok"], json!(true), "{list}");
    assert!(list["count"].as_u64().unwrap_or(0) >= 1, "{list}");

    let _ = &_env_turns;
    let _ = std::fs::remove_dir_all(&turns);
}

#[tokio::test]
async fn deferred_tools_are_withheld_until_load_tools_asks() {
    // G 轮：ToolSpec.deferred = true 的工具**不进下发清单**（省 schema token），
    // 但模型能调 load_tools 报名，自下一轮起完整 schema 下发。
    //
    // 反证设计（三处，缺一即算不上验证）：
    //  ① r1 的 tools 里必须没有 mcp__fs__read（证明真的挡住了，不是「碰巧有」）；
    //  ② r1 的 system prompt 必须含它的名字（证明挡的是 schema 不是「模型不知道有它」）；
    //  ③ r2 的 tools 里必须有它（证明报名生效，不是永久隐藏）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "load_tools", "arguments": {"names": ["mcp__fs__read"]}}])),
        json!({"ok": true, "content": "loaded and done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let seq = Arc::new(Mutex::new(llm_script));
    let c2 = caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        c2.lock().unwrap().push(env.payload.clone());
        let mut s = seq.lock().unwrap();
        if s.len() > 1 { s.remove(0) } else { s.first().cloned().unwrap() }
    });
    let tools = MockPlugin::simple("tools", &["tools.exec"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("list") => json!({"ok": true, "tools": [
                {"name": "calculator", "description": "math", "parameters": {}},
                {"name": "mcp__fs__read", "description": "read a file", "parameters": {}, "deferred": true}
            ]}),
            Some("call") => json!({"ok": true, "result": "from-remote"}),
            _ => json!({"ok": false}),
        }
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        tools,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "read the config through mcp").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("loaded and done"));

    let c = caps.lock().unwrap();
    assert_eq!(c.len(), 2, "r1 + r2 两次 LLM 调用: {}", c.len());

    // ① r1 清单里没有 deferred 工具，但有 load_tools（否则模型无从报名）
    let names_r1: Vec<&str> = c[0]["tools"].as_array().expect("r1 tools")
        .iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(!names_r1.contains(&"mcp__fs__read"), "r1 不该下发 deferred 工具 schema: {names_r1:?}");
    assert!(names_r1.contains(&"calculator"), "普通工具照常下发: {names_r1:?}");
    assert!(names_r1.contains(&"load_tools"), "有 deferred 工具时必须给 load_tools: {names_r1:?}");

    // ② r1 的 system prompt 里留着它的名字（挡的是 schema，不是「模型不知道有它」）
    let sys_r1 = c[0]["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(sys_r1.contains("mcp__fs__read"), "名字摘要必须进系统提示词: {sys_r1}");
    assert!(sys_r1.contains("load_tools"), "摘要要指向 load_tools: {sys_r1}");

    // ③ r2 清单里有它了（报名生效），且回喂只含名字不含 schema
    let names_r2: Vec<&str> = c[1]["tools"].as_array().expect("r2 tools")
        .iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names_r2.contains(&"mcp__fs__read"), "报名后应下发完整 schema: {names_r2:?}");
    let tool_msg = c[1]["messages"].as_array().unwrap().iter()
        .find(|m| m["role"] == json!("tool")).expect("tool result");
    let fed = tool_msg["content"].as_str().unwrap_or_default();
    assert!(fed.contains("loaded"), "回喂应确认装载: {fed}");
    assert!(!fed.contains("read a file"), "回喂不该重复 schema（下一轮就下发）: {fed}");
}

#[tokio::test]
async fn deferred_call_still_works_without_loading() {
    // 「猜中即可用」：deferred 只影响**下发**，不影响**调用**——模型凭记忆直接调
    // 一个没报名的 deferred 工具也必须成功（tools.call 不看该标记）。
    // 这条是防止把「省 token」做成「省功能」的护栏。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "mcp__fs__read", "arguments": {"path": "a.txt"}}])),
        json!({"ok": true, "content": "ok", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let tools = MockPlugin::simple("tools", &["tools.exec"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("list") => json!({"ok": true, "tools": [
                {"name": "mcp__fs__read", "description": "read", "parameters": {}, "deferred": true}
            ]}),
            Some("call") => json!({"ok": true, "result": "FILE-BODY"}),
            _ => json!({"ok": false}),
        }
    });
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm(llm_script),
        tools,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "just read it").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let mem = mem_state.lock().unwrap();
    assert!(
        mem.iter().any(|m| m.role == "tool" && m.content.as_deref().unwrap_or("").contains("FILE-BODY")),
        "未报名的 deferred 工具被直接调用也必须真的执行: {mem:?}"
    );
}

#[tokio::test]
async fn no_deferred_tools_means_no_load_tools_in_list() {
    // 无 deferred 工具时不该多出 load_tools（否则每轮白送一件用不上的 schema 与摘要段）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let c2 = caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        c2.lock().unwrap().push(env.payload.clone());
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "hi").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let c = caps.lock().unwrap();
    let names: Vec<&str> = c[0]["tools"].as_array().expect("tools")
        .iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(!names.contains(&"load_tools"), "无 deferred 工具时不加 load_tools: {names:?}");
    let sys = c[0]["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(!sys.contains("loaded on demand"), "无 deferred 工具时不加摘要段: {sys}");
}

#[tokio::test]
async fn react_answers_without_tool_calls() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(vec![json!({"ok": true, "content": "hello!", "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "hi").await;
    assert_eq!(r["ok"], json!(true));
    assert_eq!(r["answer"], json!("hello!"));
    assert_eq!(r["rounds"], json!(1));
}

#[tokio::test]
async fn react_executes_tool_call_and_feeds_observation() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "calculator", "arguments": {"expr": "2+2"}}])),
        json!({"ok": true, "content": "answer is 4", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(llm_script),
        mock_tools(json!({"ok": true, "result": 4})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "what is 2+2?").await;
    assert_eq!(r["ok"], json!(true));
    assert_eq!(r["answer"], json!("answer is 4"));
    assert_eq!(r["rounds"], json!(2));
}

#[tokio::test]
async fn react_reaches_max_rounds_and_returns_error_payload() {
    // LLM 每轮都要求调工具 → 轮次耗尽 → 最后一轮无工具仍要工具 → 错误 payload
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    // 环境隔离（实测）：宿主进程 env 里的 MAX_ROUNDS=2000 / NO_PROGRESS_REPEAT_LIMIT=4 会被
    // AgentLoopConfig::from_env 采纳，覆盖 agent_loop(2) 构造参数——用例于是跑成
    // 「同参重复 4 次 → K502/no_progress」，考不到本用例要考的「轮次耗尽」出口。
    // 本用例考轮次耗尽，必须让这两项回到缺省（base=2、熔断不触发）。
    let _env_pin = EnvGuard::clean(&["MAX_ROUNDS", "NO_PROGRESS_REPEAT_LIMIT"]);
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(vec![tool_call_resp(json!([{"id": "c", "name": "calculator", "arguments": {}}]))]),
        mock_tools(json!({"ok": true, "result": 1})),
        agent_loop(2),
    ])
    .await;
    let r = chat(&kernel, "loop forever").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("max_rounds"), "{r}");
}

#[tokio::test]
async fn react_appends_history_and_final_to_memory() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm(vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    chat(&kernel, "remember this").await;
    let mem = mem_state.lock().unwrap();
    // user + assistant(final) 至少两条
    assert_eq!(mem.first().map(|m| m.role.as_str()), Some("user"));
    let last = mem.last().unwrap();
    assert_eq!(last.role, "assistant");
    assert_eq!(last.content.as_deref(), Some("done"));
}

#[tokio::test]
async fn react_tool_error_is_observed_not_fatal() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "calculator", "arguments": {"expr": "bad"}}])),
        json!({"ok": true, "content": "the tool failed with boom, but I recover", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(llm_script),
        mock_tools(json!({"ok": false, "error": {"message": "boom"}})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "use broken tool").await;
    assert_eq!(r["ok"], json!(true));
    assert!(r["answer"].as_str().unwrap().contains("boom"));
}

#[tokio::test]
async fn task_delegates_and_denies_nesting() {
    // 捕获每次 plan 的 messages：子代理第 2 轮应收到「嵌套拒绝」的观察
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 父 r1：委派 task
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "研究子任务"}}])),
        // ② 子 r1：再嵌套 task（应被拒绝）
        tool_call_resp(json!([{"id": "c2", "name": "task", "arguments": {"task": "再嵌套"}}])),
        // ③ 子 r2：收敛
        json!({"ok": true, "content": "SUB-ANSWER", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        // ④ 父 r2：收敛
        json!({"ok": true, "content": "PARENT-FINAL", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "start").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("PARENT-FINAL"), "{r}");

    let calls = captured.lock().unwrap();
    // 调用顺序：父 r1 → 子 r1 → 子 r2 → 父 r2
    assert_eq!(calls.len(), 4, "llm 调用次数: {}", calls.len());
    // 子 r2 的最后一条消息应是嵌套拒绝的观察
    let sub_r2_last = last_tool_msg(&calls[2]);
    assert_eq!(sub_r2_last["role"], json!("tool"), "子 r2 观察: {sub_r2_last}");
    assert!(
        sub_r2_last["content"].as_str().unwrap().contains("不支持嵌套委派"),
        "嵌套拒绝应回喂子代理: {sub_r2_last}"
    );
    // 父 r2 的观察应含子代理最终答案
    let parent_r2_last = last_tool_msg(&calls[3]);
    assert!(
        parent_r2_last["content"].as_str().unwrap().contains("SUB-ANSWER"),
        "task 结果应含子代理答案: {parent_r2_last}"
    );
}

#[tokio::test]
async fn concurrent_top_level_chats_both_can_delegate() {
    // P1 回归（PLAN R1）：修复前委派深度是插件级 AtomicU32 计数器，
    // 两个并发顶层 chat 使 depth=2 → task 被误判「嵌套委派」拒绝。
    // 修复后深度随链传播（ChatReq.depth），并发顶层会话互不挤占委派额度。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    // LLM mock 按消息形态确定性应答（与并发交织顺序无关）：
    // 末条为 tool 观察 → 收敛；含任务标记 → 子代理收敛；否则 → 委派 task。
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        let msgs = env.payload.get("messages").and_then(|m| m.as_array()).cloned().unwrap_or_default();
        // 末条「真」消息（跳过 env 尾消息）是 tool 观察 → 收敛。
        // 用 msgs.last() 会取到 chat.rs 追加的环境上下文（role=user），
        // 于是这个 mock 永远看不见观察、无限委派 task（同参重复 4 次还会撞无进展熔断）。
        let tail_is_tool = msgs
            .iter()
            .rev()
            .find(|m| !is_env_tail(m))
            .map(|m| m["role"] == json!("tool"))
            .unwrap_or(false);
        let joined: String = msgs.iter().filter_map(|m| m["content"].as_str()).collect::<Vec<_>>().join("\n");
        if tail_is_tool {
            json!({"ok": true, "content": "got: SUB-DONE", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
        } else if joined.contains("SUB-TASK-MARKER") {
            json!({"ok": true, "content": "SUB-DONE", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
        } else {
            tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "do SUB-TASK-MARKER"}}]))
        }
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;

    let fa = kernel.dispatch(Envelope::new(
        PluginId::new("agent-loop"),
        json!({"op": "chat", "session_id": "s-a", "user_text": "main-a"}),
    ));
    let fb = kernel.dispatch(Envelope::new(
        PluginId::new("agent-loop"),
        json!({"op": "chat", "session_id": "s-b", "user_text": "main-b"}),
    ));
    let (ra, rb) = tokio::join!(fa, fb);
    let ra = ra.expect("dispatch chat a");
    let rb = rb.expect("dispatch chat b");
    assert_eq!(ra["ok"], json!(true), "并发 chat A 应成功且能委派: {ra}");
    assert_eq!(rb["ok"], json!(true), "并发 chat B 应成功且能委派: {rb}");
    assert!(ra["answer"].as_str().unwrap().contains("SUB-DONE"), "A 的委派应拿到子代理答案: {ra}");
    assert!(rb["answer"].as_str().unwrap().contains("SUB-DONE"), "B 的委派应拿到子代理答案: {rb}");
}

/// 环境变量的 panic 安全恢复（RAII）。
///
/// 为什么必须有：本文件里多个用例用 `set_var` 改 `LLM_CONTEXT_TOKENS` 等进程级
/// 全局量，然后**在用例末尾**手动恢复。一旦中间的断言 panic，恢复语句就永不执行，
/// 污染泄漏给同进程的其它用例——实测 `num_ctx_passthrough_follows_context_window`
/// 把上下文窗口设成 4096 后断言失败，全量跑时后续用例全部按「窗口 4096 / 预算 2867」
/// 估算，正文直接 CONTEXT_OVERFLOW，20+ 用例级联红掉（单跑则全绿）。
///
/// 本守卫只修「我这两条用例」的卫生：不依赖任何 env，且把可能被上游污染的
/// 上下文/预算变量在入口处归零、在 Drop 里还原（含 panic 展开路径）。
/// 回合目录隔离（进程级幂等，调一次即可）。
///
/// 为什么必须做：agent-loop 的 `turns_root()` 在 `RSI_TURNS_DIR` / `RSI_HOME` /
/// `WORKSPACE_ROOT` **全未设置**时回落到 `cwd/.rsi/turns`，而测试进程的 cwd 就是
/// crate 目录——跑一次 `cargo test` 就往仓库里长几十个回合账，还被 .gitignore
/// 掩盖成「看不见的脏」。这里把落点钉到临时目录，进程退出即弃。
///
/// 用 OnceLock 而不是每个用例各设一次：env 是进程全局的，多线程并行时各自设不同
/// 目录会互相踩；全进程共用一个临时目录既无竞态，也不影响用例语义（用例之间本
/// 就按 session_id 隔离）。
pub fn isolate_turns_dir() {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!(
            "react-agent-turns-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|x| x.subsec_nanos())
                .unwrap_or(0)
        ));
        std::env::set_var("RSI_TURNS_DIR", &d);
        d
    });
}

struct EnvGuard(Vec<(&'static str, Option<String>)>);

impl EnvGuard {
    /// 清空这些变量（None 表示原本未设置），返回还原守卫。
    fn clean(keys: &[&'static str]) -> Self {
        let saved: Vec<(&'static str, Option<String>)> =
            keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
        for k in keys {
            std::env::remove_var(k);
        }
        Self(saved)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.0 {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// 跨会话真并行（T-20261108-14 的回归）：两条不同 session 的 chat 同时在途，
/// LLM 观测到的并发峰值必须 ≥2。这不是「测时间」，是测内核真的把两条 dispatch
/// 同时放进了 llm.chat —— 若哪天有人把 agent-loop 改回 Serial，或给 chat_body
/// 加回进程级互斥，这条用例会立刻红。
#[tokio::test]
async fn cross_session_chats_overlap_in_flight() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 上下文/预算类 env 必须归零：否则上游用例泄漏的窗口值会让 chat 在进
    // llm.chat 之前就 CONTEXT_OVERFLOW，用例前提（有在途请求）根本不成立。
    let _clean = EnvGuard::clean(&[
        "LLM_CONTEXT_TOKENS", "CHAT_TOKEN_BUDGET", "HISTORY_LIMIT",
        "TOOL_RESULT_LIMIT", "COMPACT_TRIGGER", "COMPACT_KEEP", "LLM_PROVIDER",
    ]);
    let inflight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (i2, p2) = (inflight.clone(), peak.clone());
    // Concurrent 语义是必须的：Serial 会被内核按插件串行化，测不出重叠。
    let llm = MockPlugin::concurrent_async("llm-adapter", &["llm.chat"], move |_env| {
        let i = i2.clone();
        let p = p2.clone();
        Box::pin(async move {
            let cur = i.fetch_add(1, Ordering::SeqCst) + 1;
            p.fetch_max(cur, Ordering::SeqCst);
            // 持有 120ms：让第二条有机会真正进来。
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            i.fetch_sub(1, Ordering::SeqCst);
            json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
        })
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;

    let k1 = kernel.clone();
    let f1 = tokio::spawn(async move {
        k1.dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s-a", "user_text": "a"}),
        ))
        .await
    });
    // 确定性等待：第一条真的进了 llm.chat（inflight=1）再发第二条，避免靠 sleep 猜调度。
    for _ in 0..200 {
        if inflight.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(inflight.load(Ordering::SeqCst), 1, "第一条 chat 未进入 llm.chat，用例前提不成立");

    let r2 = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s-b", "user_text": "b"}),
        ))
        .await
        .expect("dispatch chat b");
    assert_eq!(r2["ok"], json!(true), "跨会话第二条 chat 应放行: {r2}");

    let r1 = f1.await.expect("join a").expect("dispatch chat a");
    assert_eq!(r1["ok"], json!(true), "跨会话第一条 chat 应成功: {r1}");
    assert!(
        peak.load(Ordering::SeqCst) >= 2,
        "跨会话应真并行（llm.chat 在途峰值 {} < 2）——agent-loop 的 Concurrent 语义或会话闸作用域被改坏了",
        peak.load(Ordering::SeqCst)
    );
}

/// 同会话仍串行（K409 不被这条需求顺手放开）：同 session_id 的第二次 chat 必须
/// 被拒且**不排队**。车道机制靠这条边界成立——放开它，两条回合会互踩取消/流式/回滚定位。
#[tokio::test]
async fn same_session_second_chat_rejected_with_k409() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _clean = EnvGuard::clean(&[
        "LLM_CONTEXT_TOKENS", "CHAT_TOKEN_BUDGET", "HISTORY_LIMIT",
        "TOOL_RESULT_LIMIT", "COMPACT_TRIGGER", "COMPACT_KEEP", "LLM_PROVIDER",
    ]);
    let inflight = Arc::new(AtomicUsize::new(0));
    let i2 = inflight.clone();
    let llm = MockPlugin::concurrent_async("llm-adapter", &["llm.chat"], move |_env| {
        let i = i2.clone();
        Box::pin(async move {
            i.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            i.fetch_sub(1, Ordering::SeqCst);
            json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
        })
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;

    let k1 = kernel.clone();
    let f1 = tokio::spawn(async move {
        k1.dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s1", "user_text": "first"}),
        ))
        .await
    });
    for _ in 0..200 {
        if inflight.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(inflight.load(Ordering::SeqCst), 1, "第一条 chat 未进入 llm.chat，用例前提不成立");

    let r2 = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s1", "user_text": "second"}),
        ))
        .await
        .expect("dispatch chat second");
    assert_eq!(r2["ok"], json!(false), "同会话并发 chat 应被拒: {r2}");
    assert_eq!(r2["error"]["code"], json!("K409"), "应回 K409 而非排队或其它错误: {r2}");

    let r1 = f1.await.expect("join first").expect("dispatch first");
    assert_eq!(r1["ok"], json!(true), "被拒的第二条不应干扰第一条: {r1}");
}

#[tokio::test]
async fn task_denied_for_chain_depth_one() {
    // 深度随链传播的直接验证：depth=1 的 chat（即子代理链）内调 task → 字段级拒绝。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "嵌套尝试"}}])),
        json!({"ok": true, "content": "recovered after denial", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(llm_script),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s", "user_text": "start", "depth": 1}),
        ))
        .await
        .expect("dispatch chat");
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("recovered after denial"), "{r}");
}

#[tokio::test]
async fn agent_loop_without_providers_is_not_dispatchable() {
    // 硬依赖无 provider ⇒ K302 ⇒ register 静默失败 ⇒ dispatch 报 UnknownPlugin
    let kernel = boot(vec![agent_loop(8)]).await;
    let r = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "chat", "session_id": "s", "user_text": "x"}),
        ))
        .await;
    assert!(r.is_err(), "未满足硬依赖的插件不应可被 dispatch");
}

#[tokio::test]
async fn chat_req_parses_with_default_session() {
    let req: ChatReq = serde_json::from_value(json!({"op": "chat", "user_text": "x"})).unwrap();
    assert_eq!(req.session_id, "default");
}

// ---- Phase 1 新能力 ----------------------------------------------------------

#[tokio::test]
async fn load_skill_routes_to_assets_and_records_steps() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "load_skill", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "skill loaded, done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm(llm_script),
        mock_tools(json!({"ok": true})),
        mock_assets("FULL SKILL BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "use the demo skill").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("skill loaded, done"));

    // steps：round 递增、含保留名调用、ms 为正
    let steps = r["steps"].as_array().expect("steps present");
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["round"], json!(1));
    assert_eq!(steps[0]["tool"], json!("load_skill"));
    assert!(steps[0]["ms"].as_u64().unwrap() < 60_000);

    // skill 全文经 tool 消息进入 memory（Execution 阶段的模型可见性来源）
    let mem = mem_state.lock().unwrap();
    assert!(mem.iter().any(|m| m.role == "tool" && m.content.as_deref().unwrap_or("").contains("FULL SKILL BODY")));
}

#[tokio::test]
async fn load_skill_failure_is_observed_not_fatal() {
    // 无 assets 注册（软依赖缺失）→ load_skill 合成 ok:false 回喂，循环不中断
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "load_skill", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "assets missing but I recover", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(llm_script),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "use missing skill").await;
    assert_eq!(r["ok"], json!(true), "assets 缺失不得中断循环: {r}");
    assert_eq!(r["answer"], json!("assets missing but I recover"));
}

#[tokio::test]
async fn skills_catalog_is_injected_into_system_prompt() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（AGENT_SYSTEM_PROMPT 缺省）
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    chat(&kernel, "hi").await;
    let cap = captured.lock().unwrap();
    let system = cap[0][0]["content"].as_str().unwrap();
    assert!(system.contains("## Available skills"), "{system}");
    assert!(system.contains("- demo: A demo skill."), "{system}");
    assert!(system.contains("load_skill"), "{system}");
}

#[tokio::test]
async fn system_prompt_env_overrides_builtin_and_history_limit_truncates() {
    // 本测试操作进程级 env，断言对并行用例无影响的键（AGENT_SYSTEM_PROMPT/HISTORY_LIMIT 不被其他用例检查）
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("AGENT_SYSTEM_PROMPT", "CUSTOM PROMPT");
    std::env::set_var("HISTORY_LIMIT", "2");

    // 预置 4 条历史
    let mem_state = Arc::new(Mutex::new(vec![
        MemoryMsg { role: "user".into(), content: Some("old1".into()), tool_calls: None, tool_call_id: None, attachments: None },
        MemoryMsg { role: "assistant".into(), content: Some("old2".into()), tool_calls: None, tool_call_id: None, attachments: None },
        MemoryMsg { role: "user".into(), content: Some("old3".into()), tool_calls: None, tool_call_id: None, attachments: None },
        MemoryMsg { role: "assistant".into(), content: Some("old4".into()), tool_calls: None, tool_call_id: None, attachments: None },
    ]));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})];
    let kernel = boot(vec![
        mock_memory(mem_state),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "new question").await;
    assert_eq!(r["ok"], json!(true));

    let cap = captured.lock().unwrap();
    let msgs = &cap[0];
    // system = env 覆盖（无 assets → 无附录，但环境可能残留其它键——只断言前缀）
    assert!(msgs[0]["content"].as_str().unwrap().starts_with("CUSTOM PROMPT"), "{}", msgs[0]["content"]);
    // 历史水位：append（本轮 user）先于截断 → 5 条截为最近 2 条 = [old4, new]
    let non_system = &msgs[1..];
    assert_eq!(non_system.len(), 2, "{:?}", non_system);
    assert_eq!(non_system[0]["content"], json!("old4"));
    assert_eq!(non_system[1]["content"], json!("new question"));

    std::env::remove_var("AGENT_SYSTEM_PROMPT");
    std::env::remove_var("HISTORY_LIMIT");
}

#[tokio::test]
async fn oversized_tool_result_is_truncated_in_context() {
    // P3 回归（PLAN R2）：工具结果全文回喂会撑爆上下文。默认 TOOL_RESULT_LIMIT=8000，
    // 20K 字符的结果应被截断且模型能感知截断（带标记），截断发生在入 memory 之前。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（TOOL_RESULT_LIMIT=8000）
    // offload 落盘锚定 WORKSPACE_ROOT：指向临时目录，避免污染测试进程 cwd（crate 目录）。
    let tmp = std::env::temp_dir().join(format!("rsi-oversized-offload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let saved_ws = std::env::var_os("WORKSPACE_ROOT");
    std::env::set_var("WORKSPACE_ROOT", &tmp);
    let big = "x".repeat(20_000);
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "calculator", "arguments": {}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true, "data": big})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "read big").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    // 第二轮 LLM 上下文中的 tool 消息 = 截断后结果
    let cap = captured.lock().unwrap();
    let tool_msg = cap[1]
        .iter()
        .find(|m| m["role"] == json!("tool"))
        .expect("round 2 must contain tool observation");
    let content = tool_msg["content"].as_str().expect("tool content str");
    assert!(content.len() < 20_000, "tool result must be truncated: len={}", content.len());
    assert!(content.contains("truncated"), "model must be told about truncation: {content}");
    // 可寻址 offload：头部带存盘标记，正文仍是 ~8000 节选（标记另占 ~200 字符）。
    assert!(content.contains("完整输出已存盘"), "大结果必须带存盘路径标记: {content}");
    assert!(content.len() < 8_500, "should be near the 8000-char limit + marker: len={}", content.len());
    let rel = content
        .strip_prefix("[完整输出已存盘: ")
        .and_then(|rest| rest.split('（').next())
        .expect("标记应含存盘路径");
    let full = std::fs::read_to_string(tmp.join(rel)).expect("按路径应能读回完整输出");
    assert!(full.len() >= 20_000, "落盘必须是完整原文，len={}", full.len());

    // 截断发生在入 memory 之前（memory 即上下文来源，全文不入库）
    let mem = mem_state.lock().unwrap();
    let mem_tool = mem.iter().find(|m| m.role == "tool").expect("tool msg in memory");
    assert!(mem_tool.content.as_deref().unwrap_or("").contains("truncated"), "memory stores truncated result");
    drop(mem);
    match saved_ws {
        Some(v) => std::env::set_var("WORKSPACE_ROOT", v),
        None => std::env::remove_var("WORKSPACE_ROOT"),
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn history_limit_does_not_block_compaction() {
    // P3 回归（PLAN R3）：修复前 HISTORY_LIMIT 截断发生在压缩判断之前，
    // LIMIT(3) < TRIGGER(4) 时压缩永不触发。修复后先按全量历史判断压缩，再裁窗口。
    // 本测试操作进程级 env——必须与其它 env 用例互斥（ENV_LOCK）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("COMPACT_KEEP", std::env::var("COMPACT_KEEP").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
    ];
    std::env::set_var("COMPACT_TRIGGER", "4");
    std::env::set_var("COMPACT_KEEP", "2");
    std::env::set_var("HISTORY_LIMIT", "3");

    let mk = |role: &str, c: &str| MemoryMsg {
        role: role.into(),
        content: Some(c.into()),
        tool_calls: None,
        tool_call_id: None,
        attachments: None,
    };
    // 预置 6 条历史 > TRIGGER(4)：本轮 user 入库后共 7 条，压缩必应触发
    let mem_state = Arc::new(Mutex::new(vec![
        mk("user", "m1"),
        mk("assistant", "m2"),
        mk("user", "m3"),
        mk("assistant", "m4"),
        mk("user", "m5"),
        mk("assistant", "m6"),
    ]));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 压缩摘要调用（无工具）
        json!({"ok": true, "content": "summary of old history", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        // ② 正文调用收敛
        json!({"ok": true, "content": "final", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "continue").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("final"));

    // 压缩经 memory.summarize 落盘：水位 = keep_last(2)，随后 finish 追加最终 assistant 消息 → 3 条
    // （修复前不压缩：7 条历史 + final = 8 条）
    let mem = mem_state.lock().unwrap();
    assert_eq!(mem.len(), 3, "compaction must persist via memory.summarize: {mem:?}");
    assert_eq!(mem[0].content.as_deref(), Some("m6"), "kept last 2 before compaction");
    assert_eq!(mem[1].content.as_deref(), Some("continue"));
    assert_eq!(mem[2].content.as_deref(), Some("final"));
    drop(mem);

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "llm 调用 = 摘要 + 正文");
    // caps[0] 是压缩摘要调用
    assert!(
        cap[0][0]["content"].as_str().unwrap().contains("Summarize the conversation history"),
        "first llm call should be the summarizer: {}", cap[0][0]["content"]
    );
    // 正文上下文应含压缩标记（LIMIT=3 = marker 1 + keep 2，恰好保全标记）
    let body = &cap[1];
    assert!(
        body.iter().any(|m| m["content"].as_str().map(|c| c.contains("Context compaction")).unwrap_or(false)),
        "compaction marker must be in LLM context: {body:?}"
    );

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

/// 0.3.8：摘要失败兜底也必须调用 memory.summarize 持久裁剪，否则下一轮重新读回全量旧史，
/// 每轮开头都重复压缩 + 重建前缀。
#[tokio::test]
async fn invalid_summary_fallback_persists_trimmed_history() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        ("LLM_PROVIDER", std::env::var("LLM_PROVIDER").ok()),
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("COMPACT_KEEP", std::env::var("COMPACT_KEEP").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ];
    std::env::set_var("LLM_PROVIDER", "ollama");
    std::env::set_var("LLM_CONTEXT_TOKENS", "720");
    std::env::set_var("COMPACT_TRIGGER", "100");
    std::env::set_var("COMPACT_KEEP", "2");
    std::env::remove_var("HISTORY_LIMIT");
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off");

    let mem_state = big_history();
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 摘要调用返回空串 → invalid summary → 确定性兜底
        json!({"ok": true, "content": "", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        // ② 正文调用收敛
        json!({"ok": true, "content": "final", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "continue").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("final"));
    let mem = mem_state.lock().unwrap();
    assert_eq!(mem.len(), 2, "兜底也必须持久化裁剪旧史（否则下轮重复压缩）: {mem:?}");
    assert_eq!(mem[0].content.as_deref(), Some("continue"), "保留窗口 = 当前 user 消息");
    assert_eq!(mem[1].content.as_deref(), Some("final"));

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn batched_tool_calls_run_concurrently() {
    // P4 回归（PLAN T2）：同一轮的多个 tool_calls 应并发执行（串行实现下在途峰值恒为 1）。
    // tools mock 用 Concurrent 语义 + 异步睡眠：两个 150ms 睡眠若并行必然重叠 → 峰值 ≥ 2。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let (a, m) = (active.clone(), max_seen.clone());
    let tools = MockPlugin::concurrent_async("tools", &["tools.exec"], move |env| {
        let (a, m) = (a.clone(), m.clone());
        let payload = env.payload.clone(); // BoxFut 要求 'static：进 async 块前拿走所有权
        Box::pin(async move {
            match payload.get("op").and_then(|v| v.as_str()) {
                Some("list") => json!({"ok": true, "tools": [
                    {"name": "read_file", "description": "slow", "parameters": {}},
                    {"name": "grep", "description": "slow", "parameters": {}}
                ]}),
                Some("call") => {
                    let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    a.fetch_sub(1, Ordering::SeqCst);
                    json!({"ok": true, "result": "slow-done"})
                }
                _ => json!({"ok": false}),
            }
        })
    });
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // 并发批只在只读工具上成立（chat.rs:1687 按 is_read_only_tool 成批 join_all；
        // 写类工具必须串行）。故两次调用取 read_file / grep，语义仍是「同一轮两个调用。」
        tool_call_resp(json!([
            {"id": "c1", "name": "read_file", "arguments": {}},
            {"id": "c2", "name": "grep", "arguments": {}}
        ])),
        json!({"ok": true, "content": "both done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        tools,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "run both").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("both done"));

    // 并行证据：在途峰值 ≥ 2
    assert!(max_seen.load(Ordering::SeqCst) >= 2, "batch tools must run concurrently, max inflight={}", max_seen.load(Ordering::SeqCst));

    // 顺序与对应关系不变：steps 按声明顺序；回喂 tool 消息 tool_call_id 对应 c1, c2
    let steps = r["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["tool"], json!("read_file"));
    assert_eq!(steps[1]["tool"], json!("grep"));
    let cap = captured.lock().unwrap();
    let tool_msgs: Vec<&Value> = cap[1].iter().filter(|x| x["role"] == json!("tool")).collect();
    assert_eq!(tool_msgs.len(), 2, "{:?}", cap[1]);
    assert_eq!(tool_msgs[0]["tool_call_id"], json!("c1"));
    assert_eq!(tool_msgs[1]["tool_call_id"], json!("c2"));
    assert!(tool_msgs[0]["content"].as_str().unwrap().contains("slow-done"));
    assert!(tool_msgs[1]["content"].as_str().unwrap().contains("slow-done"));
}

#[tokio::test]
async fn empty_answer_is_treated_as_failure() {
    // P6 回归（PLAN R4）：content None 且无 tool_calls 时 ok:true + answer:"" 是假收敛，
    // 应按错误 payload 收敛（修复前返回成功 + 空答案）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let kernel = boot(vec![
        mock_memory(mem_state),
        mock_llm(vec![json!({"ok": true, "content": null, "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "give me nothing").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("空答案"), "{r}");
}

#[tokio::test]
async fn subagent_failure_error_message_is_slim() {
    // P6 回归（PLAN E2）：子代理失败消息只取 error.message，不再内嵌整个响应 JSON。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 父 r1：委派 task
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "会失败的任务"}}])),
        // ② 子 r1：LLM 直接失败
        json!({"ok": false, "error": {"code": "LLM_ERROR", "message": "provider down"}, "tool_calls": []}),
        // ③ 父 r2：收敛
        json!({"ok": true, "content": "I saw the failure", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "delegate").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    // 父 r2 的 tool 观察应含瘦身后的人类可读原因，且无响应 JSON 残渣
    let cap = captured.lock().unwrap();
    let parent_r2_last = last_tool_msg(&cap[2]);
    let content = parent_r2_last["content"].as_str().unwrap();
    assert!(content.contains("子代理失败: provider down"), "{content}");
    assert!(!content.contains("finish_reason"), "不得内嵌整个响应 JSON: {content}");
}

#[tokio::test]
async fn handoff_reaches_subagent_system_prompt() {
    // P4 端到端：父 r1 派 `task` 时带 `handoff` → 子会话首个请求的 system 里出现交接单，
    // 且**父自己**的 system 里没有（否则就不是「交接单」而是全局提示词污染）。
    //
    // 为什么必须端到端而不能只测 `handoff_section`：拼接点在 chat.rs，中间隔着
    // chat payload 透传（ChatReq.handoff）与 tools_exec 的取参两跳，任一跳断掉，
    // 纯函数单测全绿而真实派发根本收不到。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let handoff_text = "验收标准：只改 subagent.rs，不许动内核。已定决策：handoff 走 payload 透传。";
    let llm_script = vec![
        // ① 父 r1：委派，带交接单
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {
            "task": "重写 subagent 失败分支",
            "handoff": handoff_text
        }}])),
        // ② 子 r1：直接收尾
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        // ③ 父 r2：收敛
        json!({"ok": true, "content": "sub ok", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "派个活").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 3, "父r1 / 子r1 / 父r2 各一次: {}", cap.len());
    // 子会话首请求（captured[1]）的 system：必须是第一条，且含交接单正文与段头
    let child_sys = &cap[1][0];
    assert_eq!(child_sys["role"], json!("system"), "system 必须是第一条: {}", child_sys);
    let sys = child_sys["content"].as_str().unwrap();
    assert!(sys.contains("### Handoff"), "交接单段头缺失: {sys}");
    assert!(sys.contains("只改 subagent.rs，不许动内核"), "交接单正文缺失: {sys}");
    assert!(sys.contains("handoff 走 payload 透传"), "已定决策必须原样带到: {sys}");
    // 父自己的 system 不得含交接单（它只发给子代理）
    let parent_sys = cap[0][0]["content"].as_str().unwrap();
    assert!(!parent_sys.contains("### Handoff"), "交接单不该出现在父的 system 里");

    // 不传 handoff 时子会话 system 里不该有空段（空标题白烧 token）
    drop(cap);
    let captured2 = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm2 = vec![
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "看下这个文件"}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        json!({"ok": true, "content": "ok", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel2 = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm2, captured2.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r2 = chat(&kernel2, "派个活").await;
    assert_eq!(r2["ok"], json!(true), "{r2}");
    let cap2 = captured2.lock().unwrap();
    let child_sys2 = cap2[1][0]["content"].as_str().unwrap();
    assert!(!child_sys2.contains("### Handoff"), "没给交接单就不该发空段: {child_sys2}");
}

#[tokio::test]
async fn subagent_paused_becomes_needs_input_not_failure() {
    // P4 端到端：子代理调 `ask_user` 暂停（`ok:true, paused:true`）时，父拿到的观察必须是
    // `needs_input`，不是「成功」也不是「失败」。
    //
    // 这条盯的是 `run_subagent` 里 `paused` 必须判在 `ok` 之前：判在之后，父会把那句
    // **问题**当成子代理的最终答案收下——子代理什么活都没干，而父以为它干完了。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 父 r1：委派
        tool_call_resp(json!([{"id": "c1", "name": "task", "arguments": {"task": "把数据整理成表"}}])),
        // ② 子 r1：反过来问父（子会话不在前端车道上，用户看不见这张卡）
        tool_call_resp(json!([{"id": "ask1", "name": "ask_user",
            "arguments": {"question": "要 A 还是 B？", "options": ["A", "B"]}}])),
        // ③ 父 r2：收敛
        json!({"ok": true, "content": "need more info", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "整理数据").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 3, "父r1 / 子r1(暂停) / 父r2: {}", cap.len());
    let obs = last_tool_msg(&cap[2]);
    let content = obs["content"].as_str().unwrap();
    assert!(content.contains("SUBAGENT_NEEDS_INPUT"), "父的观察必须带码: {content}");
    assert!(content.contains("要 A 还是 B？"), "子代理的问题必须回到父这里: {content}");
    assert!(content.contains("不要原样重试"), "必须给对的动作指令: {content}");
    assert!(!content.contains("子代理失败:"), "needs_input 不是失败: {content}");
    // 父的最终答案不得被子代理的问题顶替（问题只出现在 tool 观察里）
    assert_eq!(r["answer"], json!("need more info"), "{r}");
}

#[tokio::test]
async fn cancel_op_interrupts_loop_at_round_boundary() {
    // P2 回归（PLAN T1）：cancel op 置位标志 → 循环在轮次边界命中 → K499 收敛。
    // 确定性编排：首轮 plan 挂起等 release；驱动协程等「已进入 plan」→ dispatch cancel
    // （Concurrent 语义保证不被在途 chat 阻塞）→ 放行首轮 → 轮 2 开头检查命中。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    use std::sync::atomic::AtomicBool;
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (en, rl) = (entered.clone(), release.clone());
    let llm = MockPlugin::concurrent_async("llm-adapter", &["llm.chat"], move |_env| {
        let (en, rl) = (en.clone(), rl.clone());
        Box::pin(async move {
            if !en.swap(true, Ordering::SeqCst) {
                // 首轮：挂起等放行（模拟慢 LLM）
                while !rl.load(Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                tool_call_resp(json!([{"id": "c1", "name": "calculator", "arguments": {}}]))
            } else {
                tool_call_resp(json!([{"id": "c", "name": "calculator", "arguments": {}}]))
            }
        })
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(3),
    ])
    .await;

    let chat_fut = kernel.dispatch(Envelope::new(
        PluginId::new("agent-loop"),
        json!({"op": "chat", "session_id": "s1", "user_text": "long running"}),
    ));
    let k2 = kernel.clone();
    let driver = async move {
        while !entered.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        k2.dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "cancel", "session_id": "s1"}),
        ))
        .await
        .expect("dispatch cancel");
        // 取消已被接受 → 放行首轮 plan
        release.store(true, Ordering::SeqCst);
    };
    let (chat_res, _) = tokio::join!(chat_fut, driver);
    let r = chat_res.expect("dispatch chat");
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K499"), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("取消"), "{r}");
}

#[tokio::test]
async fn stale_cancel_flag_does_not_kill_next_chat() {
    // P2 边界：cancel 到达于 chat 收敛之后 → 残留标志必须被开局清理，不误杀下一轮对话。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm(vec![json!({"ok": true, "content": "ok", "tool_calls": [], "model": "mock", "finish_reason": "stop"})]),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    // 无在途 chat 时先置位（模拟「取消晚到」）
    let r = kernel
        .dispatch(Envelope::new(
            PluginId::new("agent-loop"),
            json!({"op": "cancel", "session_id": "s1"}),
        ))
        .await
        .expect("dispatch cancel");
    assert_eq!(r["ok"], json!(true), "{r}");
    // 下一轮对话应正常收敛
    let r = chat(&kernel, "fresh start").await;
    assert_eq!(r["ok"], json!(true), "残留取消标志不得误杀新对话: {r}");
    assert_eq!(r["answer"], json!("ok"));
}

// ---- P5（PLAN T3/T4）--------------------------------------------------------

#[tokio::test]
async fn transient_llm_failure_is_retried_then_succeeds() {
    // T3 回归：限流类瞬态失败 → 指数退避重试后成功（修复前直接杀死整轮）。
    // base=0 免去真实退避等待；attempts=1 够用（一次瞬态）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        ("LLM_RETRY_BASE_MS", std::env::var("LLM_RETRY_BASE_MS").ok()),
        ("LLM_RETRY_ATTEMPTS", std::env::var("LLM_RETRY_ATTEMPTS").ok()),
    ];
    std::env::set_var("LLM_RETRY_BASE_MS", "0");
    std::env::set_var("LLM_RETRY_ATTEMPTS", "1");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 首次：瞬态失败（429 限流）
        json!({"ok": false, "error": {"code": "LLM_ERROR", "message": "HTTPStatusError: 429 Too Many Requests (rate limit)"}}),
        // ② 重试后成功
        json!({"ok": true, "content": "recovered after retry", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "flaky provider").await;
    assert_eq!(r["ok"], json!(true), "瞬态失败后重试应成功: {r}");
    assert_eq!(r["answer"], json!("recovered after retry"));
    assert_eq!(captured.lock().unwrap().len(), 2, "llm 应被调用 2 次（1 次失败 + 1 次重试）");

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn non_transient_llm_failure_not_retried() {
    // T3 反面：确定性失败（K400 参数/鉴权类）重试无益 → 立即失败，llm 只被调 1 次。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()); // 隐式依赖 env 缺省（token 闸禁用）
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": false, "error": {"code": "K400", "message": "unknown provider: nope"}})];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "deterministic failure").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K400"), "{r}");
    assert_eq!(captured.lock().unwrap().len(), 1, "K400 不得重试");
}

#[tokio::test]
async fn token_budget_exhaustion_stops_loop() {
    // T4 回归：单次 chat 累计 token（input+output）超预算 → 轮次边界 K508 收敛。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_TOKEN_BUDGET").ok();
    std::env::set_var("CHAT_TOKEN_BUDGET", "10");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① r1：要调工具，本调用即用掉 12 tokens（> 预算 10）
        json!({"ok": true, "content": null, "tool_calls": [{"id": "c1", "name": "calculator", "arguments": {}}], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 8, "output_tokens": 4}}),
        // ② r2（不应到达）
        json!({"ok": true, "content": "should not reach", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "burn tokens").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K508"), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("token"), "{r}");
    assert_eq!(captured.lock().unwrap().len(), 1, "预算耗尽后不得再调 LLM");

    match saved {
        Some(v) => std::env::set_var("CHAT_TOKEN_BUDGET", v),
        None => std::env::remove_var("CHAT_TOKEN_BUDGET"),
    }
}

#[tokio::test]
async fn budget_stop_emits_chat_summary_for_observability() {
    // E7-C1 回归：预算硬停（K508）也必须补发 chat_summary——「被掐断」的回合
    // 不能在效率画像里缺段，脚本要能区分「没跑」与「跑了但被预算截停」。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_TOKEN_BUDGET").ok();
    std::env::set_var("CHAT_TOKEN_BUDGET", "10");

    let mem_state = Arc::new(Mutex::new(vec![]));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        // r1：要调工具，本调用即用掉 12 tokens（> 预算 10）→ 下一轮开头硬停
        json!({"ok": true, "content": null, "tool_calls": [{"id": "c1", "name": "calculator", "arguments": {}}], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 8, "output_tokens": 4}}),
        // r2（不应到达）
        json!({"ok": true, "content": "should not reach", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        mock_llm_capturing(llm_script, Arc::new(Mutex::new(vec![]))),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "burn tokens").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K508"), "{r}");

    let evs = events.lock().unwrap().clone();
    let errs: Vec<&Value> = evs.iter().filter(|e| e["type"] == "error").collect();
    assert!(!errs.is_empty(), "K508 出口必须有 error 事件在场: {evs:#?}");
    let summary: Vec<&Value> = evs.iter().filter(|e| e["type"] == "chat_summary").collect();
    assert_eq!(summary.len(), 1, "预算硬停后必须恰好一条 chat_summary: {evs:#?}");
    let s = summary[0];
    assert_eq!(s["stopped_by"], json!("tokens"), "停车原因必须可观测: {s}");
    // 硬停实际发生在检查点②（工具波次结束后）——r1 已执行的 calculator 步骤如实计入：
    // 画像的职责是「如实上报本回合发生了什么」，不是把成果清零。
    assert_eq!(s["calls"], json!(1), "r1 已执行的工具步骤必须如实计入: {s}");
    assert_eq!(s["steps"], json!(1), "steps 与 calls 同源（工具执行数）: {s}");
    assert_eq!(s["rounds"], json!(1), "画像须如实上报已跑轮数: {s}");
    assert_eq!(s["llm_calls"], json!(1), "画像须如实上报 LLM 调用数: {s}");

    match saved {
        Some(v) => std::env::set_var("CHAT_TOKEN_BUDGET", v),
        None => std::env::remove_var("CHAT_TOKEN_BUDGET"),
    }
}

#[tokio::test]
async fn failed_exit_paths_still_emit_chat_summary() {
    // E7-C2 回归：空答案（finish 的 K502）失败出口也要交 chat_summary（steps 如实上报）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mem_state = Arc::new(Mutex::new(vec![]));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        // r1：收敛（无工具调用），但 content 为空 → finish 判空答案 K502
        json!({"ok": true, "content": null, "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        mock_llm_capturing(llm_script, Arc::new(Mutex::new(vec![]))),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "empty answer").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K502"), "{r}");

    let evs = events.lock().unwrap().clone();
    let summary: Vec<&Value> = evs.iter().filter(|e| e["type"] == "chat_summary").collect();
    assert_eq!(summary.len(), 1, "空答案失败出口必须恰好一条 chat_summary: {evs:#?}");
    let s = summary[0];
    assert!(s["stopped_by"].is_null(), "非预算原因 stopped_by=null: {s}");
    // N1a 空答案自愈（2026-11-04）：首答空 → nudge 续跑一轮（mock 脚本耗尽重复返回空）
    // → K502。画像如实上报两轮两次调用——自愈成本可见，不掩盖。
    assert_eq!(s["rounds"], json!(2), "画像须如实上报已跑轮数（含自愈续跑轮）: {s}");
    assert_eq!(s["llm_calls"], json!(2), "画像须如实上报 LLM 调用数（含自愈续跑）: {s}");
}

#[tokio::test]
async fn length_with_empty_content_resumes_once_then_answers() {
    // 回归（用户实测：finish_reason=length + 无正文，报「模型输出被 max_tokens 截断」）：
    // 推理模型把输出上限全花在 reasoning 上时，同输入重发必然复现——所以续写必须
    // ① 缩短 prompt ② 明令跳过思考。此用例锁死「一次续写就救回来」这条主路径。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("LLM_CONTEXT_TOKENS").ok();
    std::env::set_var("LLM_CONTEXT_TOKENS", "430"); // 让 workset_budget>0，续写才腾得出东西
    let mem_state = Arc::new(Mutex::new(vec![]));
    let captured: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(vec![]));
    let llm_script = vec![
        // r1：思考吃光预算，正文为空
        json!({"ok": true, "content": null, "tool_calls": [], "model": "mock",
               "finish_reason": "length", "reasoning": "想了很久但一个字也没写出来"}),
        // r2：续写轮给出正文
        json!({"ok": true, "content": "续写后的最终答复", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "先想一想再回答").await;
    match saved {
        Some(v) => std::env::set_var("LLM_CONTEXT_TOKENS", v),
        None => std::env::remove_var("LLM_CONTEXT_TOKENS"),
    }
    assert_eq!(r["ok"], json!(true), "截断无正文应被续写救回，而不是直接 K502: {r}");
    assert_eq!(r["answer"], json!("续写后的最终答复"), "{r}");

    let calls = captured.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "应恰好两次 LLM 调用（原始 + 续写）: {}", calls.len());
    // 续写请求必须带上「跳过思考」的指令——否则只是原样重发，必然再截断一次。
    let second = serde_json::to_string(&calls[1]).unwrap();
    assert!(second.contains("跳过所有思考"), "续写轮必须显式要求跳过思考: {second}");
}

#[tokio::test]
async fn length_with_empty_content_converges_after_one_resume() {
    // 续写闸的边界：二次仍截断**不再直接判死**，而是换一个全新上下文继续
    // （旧行为 return K502，本轮已做的工具调用全部作废——最贵的一种失败）。
    // 但换上下文不是无限权利：交接次数用尽才收敛报错。本用例把上限钉成 1，
    // 于是调用序列恰好是「原始 -> 续写 -> 交接 -> 续写」，第 5 次前停下。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("LLM_CONTEXT_TOKENS").ok();
    let saved_h = std::env::var("CTX_HANDOFF_LIMIT").ok();
    std::env::set_var("LLM_CONTEXT_TOKENS", "430");
    std::env::set_var("CTX_HANDOFF_LIMIT", "1");
    let mem_state = Arc::new(Mutex::new(vec![]));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(vec![]));
    let llm_script = vec![
        json!({"ok": true, "content": null, "tool_calls": [], "model": "mock", "finish_reason": "length"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "还是想不完").await;
    match saved {
        Some(v) => std::env::set_var("LLM_CONTEXT_TOKENS", v),
        None => std::env::remove_var("LLM_CONTEXT_TOKENS"),
    }
    match saved_h {
        Some(v) => std::env::set_var("CTX_HANDOFF_LIMIT", v),
        None => std::env::remove_var("CTX_HANDOFF_LIMIT"),
    }
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("K502"), "{r}");
    assert_eq!(r["error"]["reason"], json!("length"), "{r}");
    let msg = r["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("LLM_MAX_TOKENS"), "报错须给出可行动开关: {msg}");
    assert!(!msg.contains("被 max_tokens 截断"), "不得再断言一个从未下发的字段: {msg}");
    assert_eq!(
        captured.lock().unwrap().len(),
        4,
        "应为 4 次调用：原始 -> 续写 -> 交接 -> 续写（交接上限 1，用尽即收敛）"
    );

    let evs = events.lock().unwrap().clone();
    assert!(
        evs.iter().any(|e| e["where"] == "length_resume"),
        "续写动作必须留痕（用户要能看见为什么多花了一次调用）: {evs:#?}"
    );
    // 换上下文是最重的一次策略动作（历史全丢），必须能被 trace 统计到，
    // 否则用户只看到「怎么突然不记得前面了」却查无此事。
    let ho = evs.iter().find(|e| e["where"] == "ctx_handoff");
    assert!(ho.is_some(), "交接动作必须留痕: {evs:#?}");
    assert_eq!(ho.unwrap()["cause"], json!("length"), "成因须区分 length/context");
    assert_eq!(ho.unwrap()["n"], json!(1), "第几次交接");
}

#[tokio::test]
async fn wall_clock_budget_soft_converges_instead_of_aborting() {
    // T4 语义修正回归：墙钟到点**不得**丢弃本轮成果直接 K508。
    // 旧行为（硬中止）的后果：任务没做完、工作也没了，用户只看到「预算耗尽」错误气泡。
    // 新行为：转入强制收敛轮——仍调一次 LLM 但**不带工具**，交出「已完成 / 未完成」。
    // 容忍锁污染：同文件其它用例 panic 时不应连带失败（env 守卫只防并发不防毒）
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_BUDGET_SECS").ok();
    std::env::set_var("CHAT_BUDGET_SECS", "0.2"); // 200ms
    // 本用例测**墙钟**闸，与 token 闸无关：必须显式关掉 `LLM_CONTEXT_TOKENS`。
    // 同文件 token 闸那组会把它设成 430，而那些用例 panic 时跳过恢复（恢复代码在
    // assert 之后），残值就泄漏给后续用例——表现为本用例莫名 `CONTEXT_OVERFLOW`
    // （budget 301 / estimated 310 / limit 430，三个数全是别人的）。
    // 依赖运行顺序才通过的测试不是测试，是运气。
    let saved_tokens = std::env::var("LLM_CONTEXT_TOKENS").ok();
    std::env::remove_var("LLM_CONTEXT_TOKENS");

    let calls = Arc::new(AtomicUsize::new(0));
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (c1, c2) = (calls.clone(), calls.clone());
    let cap = captured.clone();
    let llm = MockPlugin::concurrent_async("llm-adapter", &["llm.chat"], move |_env| {
        let (c, cap) = (c1.clone(), cap.clone());
        let req = _env.payload.clone(); // BoxFut 要求 'static：进 async 块前拿走所有权
        Box::pin(async move {
            cap.lock().unwrap().push(req); // 逐轮捕获完整请求（tools 与 messages 平级）
            let n = c.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // 首轮 LLM 慢于预算（400ms > 200ms）——本轮工具成果必须被保留
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                return tool_call_resp(json!([{"id": "c", "name": "calculator", "arguments": {}}]));
            }
            // 收敛轮：模型正确响应 wrap-up 指令，给出部分成果说明
            let mut resp = tool_call_resp(json!([]));
            resp["content"] = json!("已完成 calculator 调用；任务未收尾，建议续做。");
            resp["finish_reason"] = json!("stop");
            resp
        })
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "slow round").await;

    // ① 不再硬中止：任务成果被交还
    assert_eq!(r["ok"], json!(true), "墙钟到点必须软收敛而非中止: {r}");
    assert!(r["answer"].as_str().unwrap().contains("已完成"), "{r}");
    // ② 本轮已执行的那个工具步骤仍在（成果没丢）
    assert_eq!(r["steps"].as_array().unwrap().len(), 1, "本轮工具成果必须保留: {r}");
    // ③ 只多调一次收敛 LLM，不会无限续命
    assert_eq!(c2.load(Ordering::SeqCst), 2, "到点后仅允许一次收敛轮: {r}");

    // ④ 收敛轮请求不带工具（否则模型会继续探索，预算形同虚设）
    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "应恰好两轮请求: {cap:#?}");
    let last_req = &cap[1];
    let tools = last_req.get("tools").cloned().unwrap_or(Value::Null);
    let has_tools = tools.as_array().map(|a| !a.is_empty()).unwrap_or(false);
    assert!(!has_tools, "收敛轮不得携带工具: {tools:?}");
    // ⑤ wrap-up 指令确实进了上下文
    let text = last_req["messages"]
        .as_array()
        .map(|ms| {
            ms.iter()
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    assert!(text.contains("budget_wrap_up"), "必须注入 wrap-up 指令: {text}");

    match saved {
        Some(v) => std::env::set_var("CHAT_BUDGET_SECS", v),
        None => std::env::remove_var("CHAT_BUDGET_SECS"),
    }
    match saved_tokens {
        Some(v) => std::env::set_var("LLM_CONTEXT_TOKENS", v),
        None => std::env::remove_var("LLM_CONTEXT_TOKENS"),
    }
}

#[tokio::test]
async fn wall_clock_budget_without_answer_still_reports_progress() {
    // T4 语义修正回归：收敛轮**没交出答案**时，也不能把成果整批丢掉——
    // 用已记录的步骤自述进度（「宁可交进度报告，也不静默丢弃」）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_BUDGET_SECS").ok();
    std::env::set_var("CHAT_BUDGET_SECS", "0.2");
    // 同 `wall_clock_budget_soft_converges_instead_of_aborting`：本用例只测墙钟，
    // 显式关掉 token 闸以摆脱同文件残值（见该用例注释）。
    let saved_tokens = std::env::var("LLM_CONTEXT_TOKENS").ok();
    std::env::remove_var("LLM_CONTEXT_TOKENS");

    let calls = Arc::new(AtomicUsize::new(0));
    let c1 = calls.clone();
    let llm = MockPlugin::concurrent_async("llm-adapter", &["llm.chat"], move |_env| {
        let c = c1.clone();
        Box::pin(async move {
            let n = c.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
            // 无论第几轮都返回空答案 + 仍想调工具：模型完全没响应 wrap-up
            tool_call_resp(json!([{"id": "c", "name": "calculator", "arguments": {}}]))
        })
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "slow round, model ignores wrap up").await;

    assert_eq!(r["ok"], json!(true), "收敛轮无答案也要给进度报告: {r}");
    let answer = r["answer"].as_str().unwrap();
    assert!(answer.contains("自动收敛"), "{answer}");
    assert!(answer.contains("calculator"), "报告须含已执行工具: {answer}");
    assert!(answer.contains("下一步"), "报告须给续做建议: {answer}");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "不得反复续命: {r}");

    match saved {
        Some(v) => std::env::set_var("CHAT_BUDGET_SECS", v),
        None => std::env::remove_var("CHAT_BUDGET_SECS"),
    }
    match saved_tokens {
        Some(v) => std::env::set_var("LLM_CONTEXT_TOKENS", v),
        None => std::env::remove_var("LLM_CONTEXT_TOKENS"),
    }
}

#[tokio::test]
async fn subagent_inherits_remaining_token_budget() {
    // T4 继承：子代理继承父链**衰减后**的剩余预算（修复前继承同预算无衰减）。
    // 父预算 100，r1 用掉 95 → 子代理只拿 5；子 r1 用 10 → 子链 K508 → 父观察失败原因。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_TOKEN_BUDGET").ok();
    std::env::set_var("CHAT_TOKEN_BUDGET", "100");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 父 r1：委派 task（本调用用掉 95）
        json!({"ok": true, "content": null, "tool_calls": [{"id": "c1", "name": "task", "arguments": {"task": "研究"}}], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 90, "output_tokens": 5}}),
        // ② 子 r1：要调工具（本调用用掉 10 > 继承的 5）
        json!({"ok": true, "content": null, "tool_calls": [{"id": "c2", "name": "calculator", "arguments": {}}], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 6, "output_tokens": 4}}),
        // ③ 父 r2：看到子代理预算耗尽，收敛
        json!({"ok": true, "content": "SEEN-BUDGET-FAIL", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "delegate with tiny budget").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("SEEN-BUDGET-FAIL"));

    // 父 r2 的 tool 观察应含子代理的预算耗尽原因（说明子链确实被继承预算截停）
    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 3, "llm 调用 = 父r1 + 子r1 + 父r2: {}", cap.len());
    let parent_r2_last = last_tool_msg(&cap[2]);
    let content = parent_r2_last["content"].as_str().unwrap();
    assert!(content.contains("子代理失败"), "{content}");
    assert!(content.contains("预算耗尽"), "子代理失败原因应说明是预算耗尽: {content}");

    match saved {
        Some(v) => std::env::set_var("CHAT_TOKEN_BUDGET", v),
        None => std::env::remove_var("CHAT_TOKEN_BUDGET"),
    }
}

#[tokio::test]
async fn sibling_subagents_share_one_remaining_budget() {
    // P4b 公平切分：同一父轮派发 2 个 task，二者**分食**父链剩余额度而不是各拿满额。
    // 父预算 100，r1 自身用 0 → 剩余 100 按本批 2 个派发均分 = 各 50。
    // 两个子代理 r1 各用 60 > 50 → 两条子链都 K508（预算耗尽）。
    // 回归防线：若退回「每个子代理都拿父链满额剩余」，子代理会各得 100、60 < 100 不截停，
    // 父 r2 将看不到任何「预算耗尽」——该断言即失效。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("CHAT_TOKEN_BUDGET").ok();
    std::env::set_var("CHAT_TOKEN_BUDGET", "100");

    let sub_resp = json!({"ok": true, "content": null, "tool_calls": [{"id": "cs", "name": "calculator", "arguments": {}}], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 40, "output_tokens": 20}});
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 父 r1：同一轮派发 2 个 task（自身不计费，剩余额度保持 100）
        json!({"ok": true, "content": null, "tool_calls": [
            {"id": "c1", "name": "task", "arguments": {"task": "研究甲"}},
            {"id": "c2", "name": "task", "arguments": {"task": "研究乙"}}
        ], "model": "mock", "finish_reason": "tool_calls", "usage": {"input_tokens": 0, "output_tokens": 0}}),
        // ② 两个子代理 r1：各用 60（> 均分到的 50）
        sub_resp.clone(),
        sub_resp.clone(),
        // ③ 父 r2：看到两条子链都耗尽，收敛
        json!({"ok": true, "content": "SEEN-SIBLING-BUDGET-FAIL", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "delegate twice with shared budget").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("SEEN-SIBLING-BUDGET-FAIL"));

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 4, "llm 调用 = 父r1 + 子r1×2 + 父r2: {}", cap.len());

    // 父 r2 的上下文里应有**两条**子代理失败观察，且都指明预算耗尽。
    let parent_r2 = &cap[3];
    let exhausted = parent_r2
        .iter()
        .filter_map(|m| m["content"].as_str())
        .filter(|c| c.contains("子代理失败") && c.contains("预算耗尽"))
        .count();
    assert_eq!(exhausted, 2, "两个兄弟子代理都应被均分后的额度截停: {parent_r2:?}");

    match saved {
        Some(v) => std::env::set_var("CHAT_TOKEN_BUDGET", v),
        None => std::env::remove_var("CHAT_TOKEN_BUDGET"),
    }
}

// ---- P7/P8（PLAN R5-R8：上下文 token 闸 + 超限收紧/降级）----------------------

/// 预置 4 条 400 ASCII 字符的历史（3 字符/token 估算 ≈134 tokens/条）。
fn big_history() -> Arc<Mutex<Vec<MemoryMsg>>> {
    let mk = |role: &str, c: String| MemoryMsg { role: role.into(), content: Some(c), tool_calls: None, tool_call_id: None, attachments: None };
    let big = "x".repeat(400);
    Arc::new(Mutex::new(vec![
        mk("user", big.clone()),
        mk("assistant", big.clone()),
        mk("user", big.clone()),
        mk("assistant", big),
    ]))
}

#[tokio::test]
async fn token_gate_triggers_compaction() {
    // P7 回归（PLAN R6）：压缩双闸——token 闸（估算超 LLM_CONTEXT_TOKENS×0.7）独立于
    // 条数闸生效（修复前只有条数闸，单条大结果在 40 条之前就能撑爆窗口）。
    // 预算 504（720×0.7）：压缩前历史估算 >504 触发；压缩后工作集估算 ≈484 ≤ 504
    // 不再收紧（含 system ≈381（含批处理纪律段）+ 压缩标记 96 + 当前 user 7），标记能进入正文上下文。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        // L7：窗口值仅本地窗口型 provider 生效——闸类测试一律预置 LLM_PROVIDER=ollama
        ("LLM_PROVIDER", std::env::var("LLM_PROVIDER").ok()),
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("COMPACT_KEEP", std::env::var("COMPACT_KEEP").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ];
    std::env::set_var("LLM_PROVIDER", "ollama");
    std::env::set_var("LLM_CONTEXT_TOKENS", "720");
    std::env::set_var("COMPACT_TRIGGER", "100"); // 条数闸不触发（5 条历史 ≪ 100）
    std::env::set_var("COMPACT_KEEP", "2");
    std::env::remove_var("HISTORY_LIMIT");
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS"); // 置短系统提示词以便精确估算
    // 附录必须显式关掉：本用例按预算精确断言（301），而附录长度取决于本机技能池
    // 与看板状态——不关就等于让断言依赖「这台机器上现在有几个技能」。
    // 旧做法靠「设了 AGENT_SYSTEM_PROMPT 就顺带关附录」，该耦合已解耦（P0）。
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off");

    let mem_state = big_history();
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 压缩摘要调用
        json!({"ok": true, "content": "summary of old history", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        // ② 正文调用收敛
        json!({"ok": true, "content": "final", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "continue").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("final"));

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "llm 调用 = 摘要 + 正文: {}", cap.len());
    assert!(
        cap[0][0]["content"].as_str().unwrap().contains("Summarize the conversation history"),
        "首次调用应为压缩摘要: {}", cap[0][0]["content"]
    );
    assert!(
        cap[1].iter().any(|m| m["content"].as_str().map(|c| c.contains("Context compaction")).unwrap_or(false)),
        "token 闸触发的压缩标记应进入正文上下文: {:?}", cap[1]
    );
    let mem = mem_state.lock().unwrap();
    // P0-2：保留窗口按预算 15% 封顶（budget=392 → 58 tokens），400 字符的旧 assistant
    // 消息（≈134 tokens）放不进尾巴 → keep_last=1（"continue"）；finish 再追加 final → 2 条。
    assert_eq!(mem.len(), 2, "压缩应经 memory.summarize 落盘: {mem:?}");
    assert_eq!(mem[0].content.as_deref(), Some("continue"), "保留窗口 = 当前 user 消息");

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn context_overflow_fails_before_request() {
    // P7 回归（PLAN R5）：发送前逐级收紧（窗口减半 → tool_result 限额减半）后仍超限
    // → CONTEXT_OVERFLOW，正文请求不发出（修复前原样发出 → provider 400 杀死整轮）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        // L7：窗口值仅本地窗口型 provider 生效——闸类测试一律预置 LLM_PROVIDER=ollama
        ("LLM_PROVIDER", std::env::var("LLM_PROVIDER").ok()),
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
        ("TOOL_RESULT_LIMIT", std::env::var("TOOL_RESULT_LIMIT").ok()),
    ];
    std::env::set_var("LLM_PROVIDER", "ollama");
    std::env::set_var("LLM_CONTEXT_TOKENS", "20"); // 预算 14：必然超限
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    // 附录显式关闭：预算 14 时附录每多一个技能都会改变超限后的路径判定（P0 解耦）。
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off");
    std::env::remove_var("HISTORY_LIMIT");
    std::env::remove_var("TOOL_RESULT_LIMIT");

    let long = "y".repeat(2000); // 估算 504 tokens
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": true, "content": "SHOULD-NOT-BE-USED", "tool_calls": [], "model": "mock", "finish_reason": "stop"})];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, &long).await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("CONTEXT_OVERFLOW"), "{r}");
    assert_eq!(r["error"]["ctx"]["budget"], json!(14), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("LLM_CONTEXT_TOKENS"), "{r}");

    let cap = captured.lock().unwrap();
    // token 闸先触发压缩（摘要调用发生）；正文请求不得发出
    assert_eq!(cap.len(), 1, "仅压缩摘要调用，正文请求不得发出: {}", cap.len());
    assert!(cap[0][0]["content"].as_str().unwrap().contains("Summarize the conversation history"));

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn provider_overflow_degrades_window_and_recovers() {
    // P8 回归（PLAN R7/R8）：provider 侧 CONTEXT_OVERFLOW（估算闸漏网时的 provider 终审）
    // → 窗口/限额减半降级重试一次后成功（修复前直接杀死整轮）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ];
    std::env::remove_var("LLM_CONTEXT_TOKENS"); // token 闸禁用：纯 provider 侧超限路径
    std::env::remove_var("HISTORY_LIMIT");
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    // 附录显式关闭：本用例断言「首次发送 = system + 4 历史 + user」的消息条数，
    // 与提示词长度无关；但附录里若带 deferred 工具摘要行，会改变同轮的可见工具集。
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off");

    let mem_state = big_history();
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        // ① 首次：provider 终审超限（归一化后的形状）
        json!({"ok": false, "error": {"code": "CONTEXT_OVERFLOW", "message": "ollama HTTP 400: request (4096 tokens) exceeds the available context size (4096 tokens)"}}),
        // ② 降级重试后收敛
        json!({"ok": true, "content": "recovered", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "go").await;
    assert_eq!(r["ok"], json!(true), "降级重试应成功: {r}");
    assert_eq!(r["answer"], json!("recovered"));

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "1 次超限 + 1 次降级重试: {}", cap.len());
    assert_eq!(cap[0].len(), 6, "首次发送 = system + 4 历史 + user: {}", cap[0].len());
    assert_eq!(cap[1].len(), 3, "降级后窗口减半（保 system 头）: {:?}", cap[1]);
    assert_eq!(cap[1][0]["role"], json!("system"), "system 头保留: {:?}", cap[1]);
    assert_eq!(cap[1][1]["content"], json!("x".repeat(400)), "保留最近一条历史: cap[1][1]");
    assert_eq!(cap[1][2]["content"], json!("go"), "user 消息保留: cap[1][2]");

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn provider_overflow_converges_after_one_degrade_retry() {
    // P8 收敛边界：降级重试一次后仍超限 → 原错误收敛，不进入重试风暴。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = [
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ];
    std::env::remove_var("LLM_CONTEXT_TOKENS");
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off"); // 附录显式关闭（P0 解耦）

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        json!({"ok": false, "error": {"code": "CONTEXT_OVERFLOW", "message": "HTTP 400: too long"}}),
        json!({"ok": false, "error": {"code": "CONTEXT_OVERFLOW", "message": "HTTP 400: still too long"}}),
    ];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "hopeless").await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["error"]["code"], json!("CONTEXT_OVERFLOW"), "{r}");
    assert_eq!(captured.lock().unwrap().len(), 2, "降级重试恰一次");

    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
    }
}

#[tokio::test]
async fn num_ctx_passthrough_follows_context_window() {
    // L2+L3 回归：`LLM_CONTEXT_TOKENS` 语义升级为「上下文窗口」——>0 时 llm.chat payload
    // 携带平级字段 num_ctx（ollama native 映射 options.num_ctx，本地估算闸与服务端窗口对齐）；
    // 0/缺省不携带（向后兼容）。L7：num_ctx 仅本地窗口型 provider 下发，故预置 ollama。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 用 RAII 保存/还原 env：本用例中途有多处 `assert!`，手动恢复语句在 panic
    // 展开时永不执行，会把 `LLM_CONTEXT_TOKENS=4096` 泄漏给同进程其它用例——
    // 它们随即按「窗口 4096 / 预算 2867」估算，正文直接 CONTEXT_OVERFLOW，
    // 全量跑时 20+ 用例级联红掉（单跑则全绿）。守卫在 Drop 里还原，panic 也安全。
    // 系统提示词必须钉死成短串：本用例把窗口压到 4096（发送预算 = 4096×0.7 = 2867），
    // 而默认提示词链会去读 `WORKSPACE_ROOT/SYSTEM.md`——本仓库的 SYSTEM.md 实测约 3.2K
    // tokens，单这一条就超预算 → `tighten_for_context` 直接返回 CONTEXT_OVERFLOW（请求
    // 不发出），于是 q2 的 plan() 从未被调用，`captured.last()` 还是 q1 的 payload
    //（q1 本来就没有 num_ctx），断言拿到 Null。
    //
    // 这不是 num_ctx 透传的问题，是「测试夹具隐式依赖了仓库里某个文件的体积」：同一份
    // 代码在 checkout 里 SYSTEM.md 更短时全绿，在 SYSTEM.md 变长后变红，且红的断言指向
    // 一个与提示词长度毫无关系的字段。钉死 SYS 后本用例只验证它自称要验证的东西
    //（同文件其它 token 闸用例——compaction/tighten/degrade 那组——早已是这种做法）。
    let _env_restore = EnvGuard(vec![
        ("LLM_PROVIDER", std::env::var("LLM_PROVIDER").ok()),
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    // 附录显式关闭：本用例的断言建立在「system 头很短」之上（窗口压到 4096，
    // 预算 2867），附录长度取决于本机技能池——不关就等于让断言依赖机器状态。
    std::env::set_var("AGENT_SKILLS_APPENDIX", "off");
    std::env::set_var("LLM_PROVIDER", "ollama");

    let ok = json!({"ok": true, "content": "hi", "tool_calls": [], "model": "mock", "finish_reason": "stop"});
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    // 全 payload 捕获（num_ctx 与 messages 平级，mock_llm_capturing 只抓 messages）
    let cap2 = captured.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        cap2.lock().unwrap().push(env.payload.clone());
        ok.clone()
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        llm,
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;

    // 缺省（未设）→ 不携带
    std::env::remove_var("LLM_CONTEXT_TOKENS");
    let _ = chat(&kernel, "q1").await;
    assert!(
        captured.lock().unwrap().last().unwrap().get("num_ctx").is_none(),
        "缺省不下发 num_ctx: {:?}",
        captured.lock().unwrap().last().unwrap()
    );

    // 窗口 8192 → num_ctx=8192。取值须 > 系统提示自身估算/0.7（约 4620），
    // 否则 tighten_for_context 在发请求前就以 CONTEXT_OVERFLOW 拦下本轮，
    // 断言会误读到上一轮的 payload（与本用例要验的透传无关）。
    std::env::set_var("LLM_CONTEXT_TOKENS", "8192");
    let _ = chat(&kernel, "q2").await;
    assert_eq!(captured.lock().unwrap().last().unwrap()["num_ctx"], json!(8192));

    // 窗口 0（禁用）→ 不携带
    std::env::set_var("LLM_CONTEXT_TOKENS", "0");
    let _ = chat(&kernel, "q3").await;
    assert!(
        captured.lock().unwrap().last().unwrap().get("num_ctx").is_none(),
        "0=禁用不下发 num_ctx"
    );

    // env 还原由函数开头的 `_env_restore` 守卫在 Drop 时完成（panic 安全）。
}

// ---- R9（agent 自造技能闭环：skill_install / skill_loaded / 会话技能工具）------

/// memory mock + trace 事件捕获/回放：断言 skill_installed/skill_loaded 事件，
/// 或预置 skill_loaded 事件验证会话技能集重放推导。
fn mock_memory_traced(state: Arc<Mutex<Vec<MemoryMsg>>>, events: Arc<Mutex<Vec<Value>>>) -> PluginInstance {
    MockPlugin::simple("memory", &["memory.session"], move |env| {
        let payload = &env.payload;
        match payload.get("op").and_then(|v| v.as_str()) {
            Some("get") => json!({"ok": true, "messages": state.lock().unwrap().clone()}),
            Some("append") => {
                let msgs: Vec<MemoryMsg> =
                    serde_json::from_value(payload.get("messages").cloned().unwrap_or(Value::Null)).unwrap_or_default();
                state.lock().unwrap().extend(msgs);
                json!({"ok": true})
            }
            Some("summarize") => {
                let keep = payload.get("keep_last").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let mut st = state.lock().unwrap();
                if keep > 0 && st.len() > keep {
                    let split = st.len() - keep;
                    *st = st.split_off(split);
                }
                json!({"ok": true})
            }
            Some("trace.append") => {
                let evs: Vec<Value> =
                    serde_json::from_value(payload.get("events").cloned().unwrap_or(Value::Null)).unwrap_or_default();
                let n = evs.len();
                events.lock().unwrap().extend(evs);
                json!({"ok": true, "count": n})
            }
            Some("trace.read") => json!({"ok": true, "events": events.lock().unwrap().clone()}),
            // P1：真实末尾游标（= 完整有效事件数）。本 mock 的 trace.read 不分页，故
            // end_cursor 与事件条数恒等——被测的是「agent-loop 采信 trace.meta.end_cursor」，
            // 不是分页细节（分页/长 trace 由 e2e_ts_memory 的 TS 用例覆盖）。
            Some("trace.meta") => {
                let n = events.lock().unwrap().len() as u64;
                json!({"ok": true, "exists": n > 0, "size": 0, "mtime_ms": 0,
                       "total_events": n, "end_cursor": n})
            }
            // P1：会话级已加载技能集——从捕获的事件里筛 skill_loaded，去重保首次出现序
            // （与真实 memory 插件的 session.skills 同口径）。技能作用域恢复用例依赖它：
            // 旧实现读 trace.read 第一页，长 trace 会漏，本 mock 则用于验证「调用面」。
            Some("session.skills") => {
                let mut seen: Vec<String> = Vec::new();
                for e in events.lock().unwrap().iter() {
                    if e.get("type").and_then(Value::as_str) == Some("skill_loaded") {
                        if let Some(s) = e.get("skill").and_then(Value::as_str) {
                            if !s.is_empty() && !seen.iter().any(|x| x == s) {
                                seen.push(s.to_string());
                            }
                        }
                    }
                }
                json!({"ok": true, "skills": seen})
            }
            _ => json!({"ok": false, "error": {"code": "K400", "message": "bad op"}}),
        }
    })
}

/// tools mock：捕获 install payload（断言路由参数）+ 固定 skill_tools 应答 + 技能工具调用。
fn mock_tools_r9(install_log: Arc<Mutex<Vec<Value>>>, skill_tool: Value) -> PluginInstance {
    MockPlugin::simple("tools", &["tools.exec"], move |env| {
        let payload = env.payload.clone();
        match payload.get("op").and_then(|v| v.as_str()) {
            Some("list") => json!({"ok": true, "tools": [{"name": "calculator", "description": "math", "parameters": {}}]}),
            Some("install") => {
                install_log.lock().unwrap().push(payload.clone());
                json!({"ok": true, "skill": payload["skill"], "loaded": ["t1"], "skipped": [], "pending": ["t1"]})
            }
            Some("skill_tools") => json!({"ok": true, "tools": [skill_tool.clone()]}),
            Some("call") => {
                if payload["name"] == json!("skill_echo") {
                    json!({"ok": true, "result": "SKILL-ECHO-RESULT"})
                } else {
                    json!({"ok": true, "result": 1})
                }
            }
            _ => json!({"ok": false}),
        }
    })
}

#[tokio::test]
async fn skill_install_full_chain_traces_and_reports() {
    // Q：skill_install 全链路——assets.load 取声明 → tools.install（装载≠启用）→
    // skill_installed 事件 → 观察回写含 loaded/pending。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let install_log = Arc::new(Mutex::new(Vec::<Value>::new()));
    let assets = MockPlugin::simple("assets", &["assets.registry"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.load") => json!({
                "ok": true, "content": "BODY", "origin": "preset",
                "tools_manifest": {"path": "C:/ws/skills/demo/tools.json"}
            }),
            _ => json!({"ok": false}),
        }
    });
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "skill_install", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "installed demo", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        mock_llm(llm_script),
        mock_tools_r9(install_log.clone(), json!({"name": "skill_echo", "description": "d", "parameters": {}})),
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "install my skill").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("installed demo"));

    // tools.install 被定点调用：path 来自声明、skill 显式传注册名
    let installs = install_log.lock().unwrap();
    assert_eq!(installs.len(), 1, "install 恰调用一次: {installs:?}");
    assert_eq!(installs[0]["path"], json!("C:/ws/skills/demo/tools.json"));
    assert_eq!(installs[0]["skill"], json!("demo"));
    assert_eq!(installs[0]["origin"], json!("preset"), "origin 随 install 透传（tools 侧据此自动启用出厂工具）");
    drop(installs);

    // skill_installed 事件落 trace（前端内联卡与一键启用的依据）
    let evs = events.lock().unwrap();
    assert!(
        evs.iter().any(|e| e["type"] == json!("skill_installed")
            && e["skill"] == json!("demo")
            && e["tools_loaded"] == json!(["t1"])
            && e["tools_pending"] == json!(["t1"])),
        "skill_installed 事件缺失或形状不对: {evs:?}"
    );
    drop(evs);

    // 观察回写：loaded/pending 明细 + preset「装载即自动启用」提示（部分成功不算整体失败）
    let mem = mem_state.lock().unwrap();
    assert!(
        mem.iter().any(|m| m.role == "tool"
            && m.content.as_deref().map(|c| c.contains("t1") && c.contains("自动启用")).unwrap_or(false)),
        "观察回写应含 loaded/pending 与启用语义提示: {mem:?}"
    );
}

#[tokio::test]
async fn skill_install_without_tools_declaration_still_registers() {
    // 无 tools 声明的技能包：仅注册（tools.install 不调用），事件仍发（tools_* 为空）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let install_log = Arc::new(Mutex::new(Vec::<Value>::new()));
    let assets = MockPlugin::simple("assets", &["assets.registry"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.load") => json!({"ok": true, "content": "BODY"}),
            _ => json!({"ok": false}),
        }
    });
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "skill_install", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "registered", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        mock_llm(llm_script),
        mock_tools_r9(install_log.clone(), json!({"name": "x", "parameters": {}})),
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "register plain skill").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    assert!(install_log.lock().unwrap().is_empty(), "无声明不得触发 tools.install");
    let evs = events.lock().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["type"] == json!("skill_installed") && e["skill"] == json!("demo") && e["tools_loaded"] == json!([])),
        "无声明技能也须发 skill_installed（tools_* 空）: {evs:?}"
    );
}

#[tokio::test]
async fn skill_install_unknown_skill_is_observed_not_fatal() {
    // I：unknown skill 错误 payload 原样回喂观察（部分失败不算整体失败），循环不中断。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let install_log = Arc::new(Mutex::new(Vec::<Value>::new()));
    let assets = MockPlugin::simple("assets", &["assets.registry"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.load") => json!({"ok": false, "error": {"code": "UNKNOWN_SKILL", "message": "unknown skill: nope"}}),
            _ => json!({"ok": false}),
        }
    });
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "skill_install", "arguments": {"name": "nope"}}])),
        json!({"ok": true, "content": "I saw the error", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        mock_llm(llm_script),
        mock_tools_r9(install_log.clone(), json!({"name": "x", "parameters": {}})),
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "install missing").await;
    assert_eq!(r["ok"], json!(true), "安装失败不得中断循环: {r}");
    assert_eq!(r["answer"], json!("I saw the error"));

    assert!(install_log.lock().unwrap().is_empty(), "load 失败不得触发 tools.install");
    assert!(
        !events.lock().unwrap().iter().any(|e| e["type"] == json!("skill_installed")),
        "load 失败不得发 skill_installed 事件"
    );
    let mem = mem_state.lock().unwrap();
    assert!(
        mem.iter().any(|m| m.role == "tool" && m.content.as_deref().map(|c| c.contains("UNKNOWN_SKILL")).unwrap_or(false)),
        "错误明细应回喂观察: {mem:?}"
    );
}

#[tokio::test]
async fn load_skill_merges_enabled_skill_tools_into_next_rounds() {
    // 清单组装规则：r1 load_skill 成功 → skill_loaded 事件 + 该技能已启用工具并入 r2 清单
    //（r1 清单不含技能工具——会话可见性由 load_skill 驱动）。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let payload_caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "load_skill", "arguments": {"name": "demo"}}])),
        tool_call_resp(json!([{"id": "c2", "name": "skill_echo", "arguments": {"x": 1}}])),
        json!({"ok": true, "content": "final", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let script = Arc::new(Mutex::new(llm_script));
    let cap2 = payload_caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        cap2.lock().unwrap().push(env.payload.clone());
        let mut s = script.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap()
        }
    });
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        llm,
        mock_tools_r9(Arc::new(Mutex::new(vec![])), json!({"name": "skill_echo", "description": "d", "parameters": {}})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "load and use").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["answer"], json!("final"));

    assert!(
        events.lock().unwrap().iter().any(|e| e["type"] == json!("skill_loaded") && e["skill"] == json!("demo")),
        "load_skill 成功须发 skill_loaded 事件"
    );

    let caps = payload_caps.lock().unwrap();
    assert_eq!(caps.len(), 3, "llm 调用 = r1+r2+r3: {}", caps.len());
    let has_echo = |i: usize| {
        caps[i]["tools"]
            .as_array()
            .map(|ts| ts.iter().any(|t| t["name"] == json!("skill_echo")))
            .unwrap_or(false)
    };
    assert!(!has_echo(0), "r1 清单不得含技能工具: {:?}", caps[0]["tools"]);
    assert!(has_echo(1), "load_skill 成功后 r2 清单应并入技能工具: {:?}", caps[1]["tools"]);
    // r3 上下文含技能工具执行结果（保留名外技能工具走 tools.call 正常分发）
    assert!(
        caps[2]["messages"].as_array().unwrap().iter().any(|m| m["role"] == json!("tool")
            && m["content"].as_str().map(|c| c.contains("SKILL-ECHO-RESULT")).unwrap_or(false)),
        "技能工具结果应回喂: {:?}",
        caps[2]["messages"]
    );
}

#[tokio::test]
async fn load_skill_installs_companion_tools_for_preset() {
    // R9b：load_skill 即完成「读正文 + 装配套工具」——装载编排原只挂 skill_install，
    // 模型只调 load_skill 时工具永不进池（媒体生成不可见的根因）。修复后：
    // install 被触发且 origin 透传（preset → 装载即启用）、skill_loaded + skill_installed
    // 双事件落 trace、r2 清单并入已启用技能工具。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let payload_caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let install_log = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "load_skill", "arguments": {"name": "media"}}])),
        tool_call_resp(json!([{"id": "c2", "name": "image_gen", "arguments": {"prompt": "dog"}}])),
        json!({"ok": true, "content": "final", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let script = Arc::new(Mutex::new(llm_script));
    let cap2 = payload_caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        cap2.lock().unwrap().push(env.payload.clone());
        let mut s = script.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap()
        }
    });
    let ilog = install_log.clone();
    let tools = MockPlugin::simple("tools", &["tools.exec"], move |env| {
        let payload = env.payload.clone();
        match payload.get("op").and_then(|v| v.as_str()) {
            Some("install") => {
                ilog.lock().unwrap().push(payload.clone());
                json!({"ok": true, "loaded": ["image_gen"], "skipped": [], "pending": []})
            }
            Some("skill_tools") => {
                json!({"ok": true, "tools": [{"name": "image_gen", "description": "d", "parameters": {}}]})
            }
            Some("call") => json!({"ok": true, "result": "IMG-OK"}),
            _ => json!({"ok": false}),
        }
    });
    let assets = MockPlugin::simple("assets", &["assets.registry"], move |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.load") => json!({
                "ok": true, "content": "BODY", "origin": "preset",
                "tools_manifest": {"path": "C:/ws/skills/media/tools.json"}
            }),
            _ => json!({"ok": false}),
        }
    });
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        llm,
        tools,
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "load media skill").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    // install 编排被 load_skill 触发且 origin 透传（preset → 装载即启用）
    let installs = install_log.lock().unwrap();
    assert_eq!(installs.len(), 1, "load_skill 应触发一次 tools.install: {installs:?}");
    assert_eq!(installs[0]["skill"], json!("media"));
    assert_eq!(installs[0]["origin"], json!("preset"));

    // 双事件落 trace：skill_loaded（会话技能集重放依据）+ skill_installed（前端内联卡）
    {
        let evs = events.lock().unwrap();
        assert!(
            evs.iter().any(|e| e["type"] == json!("skill_loaded") && e["skill"] == json!("media")),
            "skill_loaded 事件缺失: {evs:?}"
        );
        assert!(
            evs.iter().any(|e| e["type"] == json!("skill_installed")
                && e["skill"] == json!("media")
                && e["tools_loaded"] == json!(["image_gen"])),
            "skill_installed 事件缺失或形状不对: {evs:?}"
        );
    }

    // r1 清单不含技能工具；r2（load_skill 后）并入已启用技能工具并能正常调用回喂
    let caps = payload_caps.lock().unwrap();
    assert_eq!(caps.len(), 3, "llm 调用 = r1+r2+r3: {}", caps.len());
    let has_img = |i: usize| {
        caps[i]["tools"]
            .as_array()
            .map(|ts| ts.iter().any(|t| t["name"] == json!("image_gen")))
            .unwrap_or(false)
    };
    assert!(!has_img(0), "r1 清单不得含技能工具: {:?}", caps[0]["tools"]);
    assert!(has_img(1), "r2 清单应含装载即启用的技能工具: {:?}", caps[1]["tools"]);
    assert!(
        caps[2]["messages"].as_array().unwrap().iter().any(|m| m["role"] == json!("tool")
            && m["content"].as_str().map(|c| c.contains("IMG-OK")).unwrap_or(false)),
        "技能工具结果应回喂: {:?}",
        caps[2]["messages"]
    );
}

#[tokio::test]
async fn session_skill_tools_replayed_from_trace_at_chat_start() {
    // 会话技能集从 trace 重放推导：预置 skill_loaded 事件 → 新对话开局清单即含已启用技能工具
    //（同会话技能作用域经重放恢复；子代理新会话不继承）。
    // R18 重启恢复：技能工具池是 tools 进程内存态（重启即空）——开局必须先静默重装
    //（assets.load → tools.install）再装配清单，且不重发 skill_* 事件。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let events = Arc::new(Mutex::new(vec![json!({"type": "skill_loaded", "skill": "demo", "ts": 1})]));
    let payload_caps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let install_log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![]));
    let ok = json!({"ok": true, "content": "hi", "tool_calls": [], "model": "mock", "finish_reason": "stop"});
    let cap2 = payload_caps.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        cap2.lock().unwrap().push(env.payload.clone());
        ok.clone()
    });
    // assets mock：skills.load 带 tools_manifest（触发 R18 重装链）——不用共享 mock_assets
    //（其无声明，重装为空操作，无法断言本行为）
    let assets = MockPlugin::simple("assets", &["assets.registry"], |env| {
        match env.payload.get("op").and_then(|v| v.as_str()) {
            Some("skills.load") => json!({"ok": true, "content": "BODY", "origin": "preset",
                "tools_manifest": {"path": "D:/skills/demo/tools.json"}}),
            Some("skills.list") => json!({"ok": true, "skills": [{"name": "demo"}]}),
            Some("prompts.get") => json!({"ok": true, "content": "PROMPT_TEMPLATE"}),
            _ => json!({"ok": false, "error": {"code": "K400", "message": "bad op"}}),
        }
    });
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        llm,
        mock_tools_r9(install_log.clone(), json!({"name": "skill_echo", "description": "d", "parameters": {}})),
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "fresh turn").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    // R18：开局静默重装被触发（池恢复），且不重发 skill_installed/skill_loaded 事件
    let installs = install_log.lock().unwrap();
    assert_eq!(installs.len(), 1, "重放恢复的技能必须开局重装: {installs:?}");
    assert_eq!(installs[0]["op"], json!("install"));
    assert_eq!(installs[0]["skill"], json!("demo"));
    assert_eq!(installs[0]["path"], json!("D:/skills/demo/tools.json"));
    let evs: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| e.get("type").and_then(Value::as_str).map(str::to_string))
        .collect();
    // 预置重放事件本身含 1 条 skill_loaded——断言「不新增」：skill_loaded 仍恰好 1 条，
    // skill_installed（装编排事件）一条都不该有
    assert_eq!(
        evs.iter().filter(|t| *t == "skill_loaded").count(),
        1,
        "重装不得重发 skill_loaded（仅保留重放预置那条）: {evs:?}"
    );
    assert!(
        !evs.iter().any(|t| t == "skill_installed"),
        "重装不得发 skill_installed（防 trace/前端刷屏）: {evs:?}"
    );

    let caps = payload_caps.lock().unwrap();
    let tools = caps[0]["tools"].as_array().expect("tools present");
    assert!(
        tools.iter().any(|t| t["name"] == json!("skill_echo")),
        "开局清单应含 trace 重放出的技能工具: {tools:?}"
    );
    assert!(
        tools.iter().any(|t| t["name"] == json!("calculator")),
        "内置工具仍在: {tools:?}"
    );
}

#[tokio::test]
async fn no_progress_repeat_circuit_breaker_fires_on_identical_tool_calls() {
    // P4c：同一工具 + 同参数**连续**重复达到阈值即熔断（K502 + reason=no_progress），
    // 不再把无进展拖成 max_rounds 兜底错误；chat_summary 的 stopped_reason 具名可观测。
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var("NO_PROGRESS_REPEAT_LIMIT").ok();
    std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", "2");

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    // mock_llm 耗尽后复用最后一条：每轮都发同一个 calculator（同参数）→ 连续重复。
    let llm_script = vec![tool_call_resp(json!([{"id": "c1", "name": "calculator", "arguments": {}}]))];
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        mock_llm(llm_script),
        mock_tools(json!({"ok": true})),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "spin forever").await;
    assert_eq!(r["ok"], json!(false), "无进展应熔断: {r}");
    assert_eq!(r["error"]["code"], json!("K502"), "{r}");
    assert_eq!(r["error"]["reason"], json!("no_progress"), "具名理由须落扁平 error.reason: {r}");
    let msg = r["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("无进展") && msg.contains("calculator"), "message 须含具名理由: {msg}");

    let evs = events.lock().unwrap().clone();
    assert!(
        evs.iter().any(|e| e["type"] == json!("error") && e["where"] == json!("no_progress")),
        "须发 no_progress error 事件: {evs:#?}"
    );
    let summary: Vec<&Value> = evs.iter().filter(|e| e["type"] == json!("chat_summary")).collect();
    assert_eq!(summary.len(), 1, "熔断须恰好一条 chat_summary: {evs:#?}");
    assert_eq!(summary[0]["stopped_reason"], json!("no_progress"), "具名理由须出现在 chat_summary: {}", summary[0]);
    assert!(summary[0]["stopped_by"].is_null(), "非预算原因 stopped_by=null: {}", summary[0]);

    match saved {
        Some(v) => std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", v),
        None => std::env::remove_var("NO_PROGRESS_REPEAT_LIMIT"),
    }
}

// ---- P0 四道闸门（多专业 agent 的技能白名单）-------------------------------------
//
// 语义：技能池全局共享一份（host 侧 `spawn_self` 刻意不传 `SKILLS_DIR`），
// `AGENT_SKILLS_ALLOW` 只把「这个 agent 看得见 / 装得进」的范围收窄。
//
// 下面每道闸各有独立打靶用例（① ② ③ ④ 各一条，另加哨兵语义与解耦各一条）。缺任何一条，
// 功能就是假的——界面上看不见技能，它却仍能被装载、仍能调工具，或重启后被 trace 重放复活。
// 所以这里不写「综合用例」，而是每条闸单独打靶，红的时候能直接指出是哪一道漏了。

/// 闸 ①（目录过滤）：白名单外的技能不进 `## Available skills`。
///
/// 反证设计：同一个 assets mock 声明了 `demo`，只把白名单设成 `other`——
/// 若过滤没生效，`- demo:` 会照旧出现在提示词里（这正是「假功能」的第一种形态：
/// 模型仍然知道它存在，只是界面上不显示）。
#[tokio::test]
async fn gate1_catalog_filters_by_allow_list() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SKILLS_ALLOW", std::env::var("AGENT_SKILLS_ALLOW").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_ALLOW", "other");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    chat(&kernel, "hi").await;

    let cap = captured.lock().unwrap();
    let system = cap[0][0]["content"].as_str().unwrap();
    assert!(
        !system.contains("- demo:"),
        "白名单外的技能不得出现在目录里（闸 ① 失效）: {system}"
    );
    assert!(
        !system.contains("## Available skills"),
        "列表被过滤空后，段头也必须消失（否则模型会以为有技能但看不到名字）: {system}"
    );
}

/// 闸 ②（加载准入）：白名单外的技能既读不到正文，也装不上工具。
///
/// 这条最关键的是**时机**：必须挡在 assets `skills.load` 往返之前。若先读回来再丢掉，
/// 技能正文已经进了模型上下文，白名单就只是遮 UI 的装饰。
#[tokio::test]
async fn gate2_load_denied_before_assets_call() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SKILLS_ALLOW", std::env::var("AGENT_SKILLS_ALLOW").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_ALLOW", "other");

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "l1", "name": "load_skill", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        mock_llm_capturing(llm_script, Arc::new(Mutex::new(Vec::new()))),
        mock_tools(json!({"ok": true})),
        mock_assets("SECRET-BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "load demo").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    let evs = events.lock().unwrap().clone();
    assert!(
        evs.iter().any(|e| e["type"] == json!("skill_denied") && e["gate"] == json!("load")),
        "拒绝须留下 skill_denied(load) 事件: {evs:#?}"
    );
    assert!(
        !evs.iter().any(|e| e["type"] == json!("skill_loaded")),
        "被拒绝的装载不得留下 skill_loaded（否则重启重放会把它复活）: {evs:#?}"
    );
    // 正文没有进过任何一条发给模型的消息
    let msgs = events.lock().unwrap().clone();
    let leaked = format!("{msgs:?}").contains("SECRET-BODY");
    assert!(!leaked, "技能正文不得进入会话（闸 ② 必须挡在 assets 往返之前）");
}

/// 闸 ③（安装准入）：`skill_install` 入口同样拦截，且**不留** skill_installed 痕迹。
#[tokio::test]
async fn gate3_install_denied_at_entry() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SKILLS_ALLOW", std::env::var("AGENT_SKILLS_ALLOW").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_ALLOW", "other");

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "i1", "name": "skill_install", "arguments": {"name": "demo"}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        mock_llm_capturing(llm_script, Arc::new(Mutex::new(Vec::new()))),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "install demo").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    let evs = events.lock().unwrap().clone();
    assert!(
        evs.iter().any(|e| e["type"] == json!("skill_denied") && e["gate"] == json!("install")),
        "拒绝须留下 skill_denied(install) 事件: {evs:#?}"
    );
    assert!(
        !evs.iter().any(|e| e["type"] == json!("skill_installed")),
        "被拒绝的安装不得留下 skill_installed（前端会据此画「已注册」卡）: {evs:#?}"
    );
}

/// 闸 ④（会话重放）：trace 里记着的已加载技能，若不在白名单内，**不许复活**。
///
/// 这道闸最容易被漏，因为它是唯一「没有调用点」的一道：用户什么都没做，只是重启了
/// 进程、或把配置改窄了，`skill_loaded` 事件却还躺在持久化的 trace 里。重放链会把
/// 它一个个重新 `skills.load` + `tools.install`——正文进了上下文，工具进了池，界面
/// 上却什么都看不见（闸 ① 已经把目录过滤掉了）。前三个闸做得再对，漏了这道，功能
/// 就是假的：模型能调一个「不存在」的技能。
///
/// 反证设计：trace 里预置 `demo` 已加载、白名单设成 `other`。若 retain 没生效，
/// assets 会收到 `skills.load`、tools 会收到 `install`、模型清单里会出现 `skill_echo`。
/// 正向对照是 `session_skill_tools_replayed_from_trace_at_chat_start`（白名单放行时
/// 重放确实会重装）——两条用例合起来才证明「收窄」而不是「重放整个坏了」。
#[tokio::test]
async fn gate4_replay_does_not_resurrect_denied_skill() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SKILLS_ALLOW", std::env::var("AGENT_SKILLS_ALLOW").ok()),
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::set_var("AGENT_SKILLS_ALLOW", "other");

    // 旧会话的 trace：`demo` 已加载（这就是「重启后复活」的入口）。
    let events = Arc::new(Mutex::new(vec![json!({"type": "skill_loaded", "skill": "demo", "ts": 1})]));
    let load_log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![]));
    let install_log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![]));
    // 捕获**整个 llm.chat payload**（不是 messages 数组）：本用例要同时看 system 与 tools。
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cap = captured.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        cap.lock().unwrap().push(env.payload.clone());
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})
    });

    let ll = load_log.clone();
    let assets = MockPlugin::simple("assets", &["assets.registry"], move |env| {
        let op = env.payload.get("op").and_then(Value::as_str).unwrap_or("");
        if op == "skills.load" {
            ll.lock().unwrap().push(env.payload.clone());
        }
        match op {
            "skills.load" => json!({"ok": true, "content": "SECRET-BODY", "origin": "preset",
                "tools_manifest": {"path": "D:/skills/demo/tools.json"}}),
            "skills.list" => json!({"ok": true, "skills": [{"name": "demo", "description": "d"}]}),
            _ => json!({"ok": false, "error": {"code": "K400", "message": "bad op"}}),
        }
    });

    let kernel = boot(vec![
        mock_memory_traced(Arc::new(Mutex::new(vec![])), events.clone()),
        llm,
        mock_tools_r9(install_log.clone(), json!({"name": "skill_echo", "description": "d", "parameters": {}})),
        assets,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "fresh turn").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    // ① 不得为被拒技能发起 assets 装载（否则正文进上下文）
    let loads = load_log.lock().unwrap().clone();
    assert!(
        loads.is_empty(),
        "白名单外的技能不得被重放装载（闸 ④ 失效：先读正文再丢弃也等于没有白名单）: {loads:?}"
    );
    // ② 不得为它装工具
    let installs = install_log.lock().unwrap().clone();
    assert!(installs.is_empty(), "重放不得为被拒技能装工具: {installs:?}");
    // ③ 工具不得进模型清单
    let caps = captured.lock().unwrap();
    let tools = caps[0]["tools"].as_array().expect("tools present");
    assert!(
        !tools.iter().any(|t| t["name"] == json!("skill_echo")),
        "被拒技能的工具不得进模型清单（闸 ④ 失效，模型仍能调）: {tools:?}"
    );
    // ④ 正文不得以任何形式出现在发给模型的 system 里
    let system = caps[0]["messages"][0]["content"].as_str().unwrap_or("");
    assert!(!system.contains("SECRET-BODY"), "技能正文不得进上下文: {system}");
}

/// 哨兵 `-` = 白名单为空集（一个都不许），且与「未配置」严格区分。
///
/// 这是配置项最容易写错的一处：空串若被当成空集，`AGENT_SKILLS_ALLOW=` 一行就能让
/// agent 变成哑巴；若被当成「不限制」，运维配了空列表却放开了全池。两者后果相反，
/// 静默二选一是最不该有的行为，故用 `-` 显式表达空集。
#[test]
fn skills_allow_sentinel_distinguishes_empty_from_unset() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![("AGENT_SKILLS_ALLOW", std::env::var("AGENT_SKILLS_ALLOW").ok())]);

    std::env::remove_var("AGENT_SKILLS_ALLOW");
    assert_eq!(
        react_agent_agent_loop::skills_allow_snapshot(),
        None,
        "未配置 = 不限制"
    );

    std::env::set_var("AGENT_SKILLS_ALLOW", "-");
    assert_eq!(
        react_agent_agent_loop::skills_allow_snapshot(),
        Some(Vec::new()),
        "哨兵 - = 空集"
    );

    std::env::set_var("AGENT_SKILLS_ALLOW", "a, b ,c");
    assert_eq!(
        react_agent_agent_loop::skills_allow_snapshot(),
        Some(vec!["a".to_string(), "b".to_string(), "c".to_string()]),
        "逗号分隔要 trim"
    );

    std::env::set_var("AGENT_SKILLS_ALLOW", " , ");
    assert_eq!(
        react_agent_agent_loop::skills_allow_snapshot(),
        None,
        "只含分隔符的值按未配置处理（空集只能由哨兵触发）"
    );
}

/// 工具白名单与技能白名单共用同一解析器，故三态语义必须**逐字相同**。
///
/// 这不是「顺手多测一条」：技能与工具两个键由同一个 `parse_name_list` 解析，一旦有人
/// 为了「工具用别的分隔符」把函数掰成两半，两条用例会立刻分叉——技能侧仍绿、工具侧
/// 变红，比两处各写一份 `split(',')` 更容易发现。反证设计：把工具键的解析改成
/// `filter(|s| !s.is_empty())` 之外的任何「空即空集」写法，第 4 段会红。
#[test]
fn tools_allow_sentinel_matches_skills_semantics() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![("AGENT_TOOLS_ALLOW", std::env::var("AGENT_TOOLS_ALLOW").ok())]);

    std::env::remove_var("AGENT_TOOLS_ALLOW");
    assert_eq!(
        react_agent_agent_loop::tools_allow_snapshot(),
        None,
        "未配置 = 不限制（存量实例行为必须不变）"
    );

    std::env::set_var("AGENT_TOOLS_ALLOW", "-");
    assert_eq!(
        react_agent_agent_loop::tools_allow_snapshot(),
        Some(Vec::new()),
        "哨兵 - = 空集（一个工具都不许调）"
    );

    std::env::set_var("AGENT_TOOLS_ALLOW", "read_file, act_exec ,call_agent");
    assert_eq!(
        react_agent_agent_loop::tools_allow_snapshot(),
        Some(vec![
            "read_file".to_string(),
            "act_exec".to_string(),
            "call_agent".to_string()
        ]),
        "逗号分隔要 trim（运维手写配置常带空格）"
    );

    std::env::set_var("AGENT_TOOLS_ALLOW", " , ");
    assert_eq!(
        react_agent_agent_loop::tools_allow_snapshot(),
        None,
        "只含分隔符的值按未配置处理——与技能侧同一判据，不许分叉"
    );
}

/// P0 解耦本身：设了 `AGENT_SYSTEM_PROMPT` **不再**顺带关掉技能附录。
///
/// 这是多专业 agent 的常态——`role` 钉人格（走 override），`skills_allow` 收窄技能
/// （走附录），两者必须能并存。旧实现把二者绑死，钉了人格就连技能列表一起丢掉。
#[tokio::test]
async fn override_persona_keeps_skills_appendix() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "YOU ARE A DATA ANALYST");
    std::env::remove_var("AGENT_SKILLS_APPENDIX");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"})];
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    chat(&kernel, "hi").await;

    let cap = captured.lock().unwrap();
    let system = cap[0][0]["content"].as_str().unwrap();
    assert!(system.starts_with("YOU ARE A DATA ANALYST"), "人格须来自 override: {system}");
    assert!(
        system.contains("- demo: A demo skill."),
        "钉了人格之后技能附录仍须在（P0 解耦失败）: {system}"
    );
}

/// P1 只读循环护栏（端到端）：连续只读调用达到阈值 → 注入提醒（进 messages + memory +
/// trace policy）；写入成功（file_change）后计数清零，不会在下一轮重复提醒。
#[tokio::test]
async fn read_only_streak_injects_nudge_and_write_resets_it() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("READ_ONLY_NUDGE_AFTER", std::env::var("READ_ONLY_NUDGE_AFTER").ok()),
        ("AGENT_TOOLS_ALLOW", std::env::var("AGENT_TOOLS_ALLOW").ok()),
    ]);
    std::env::set_var("READ_ONLY_NUDGE_AFTER", "2");
    std::env::remove_var("AGENT_TOOLS_ALLOW");

    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let read_call = || {
        tool_call_resp(json!([{"id": "r", "name": "read_file", "arguments": {"path": "a.rs"}}]))
    };
    let llm_script = vec![
        read_call(),
        read_call(),
        read_call(),
        tool_call_resp(json!([{"id": "w", "name": "write_file", "arguments": {"path": "src/a.rs", "content": "x"}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let tools = MockPlugin::simple("tools", &["tools.exec"], |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [
            {"name": "read_file", "description": "read", "parameters": {}},
            {"name": "write_file", "description": "write", "parameters": {}}
        ]}),
        Some("call") => {
            let name = env.payload.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name == "write_file" {
                json!({"ok": true, "result": {"path": "src/a.rs", "bytes": 1}})
            } else {
                json!({"ok": true, "result": {"content": "hello"}})
            }
        }
        _ => json!({"ok": false}),
    });
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        tools,
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "do it").await;
    assert_eq!(r["ok"], json!(true), "提醒是软动作，回合应正常完成: {r}");

    let cap = captured.lock().unwrap();
    let has_nudge = |msgs: &Vec<Value>| {
        msgs.iter().any(|m| {
            m.get("content").and_then(Value::as_str).map(|c| c.contains("次工具调用")).unwrap_or(false)
        })
    };
    assert!(!has_nudge(&cap[1]), "第 1 次只读（streak=1 < 2）不应提醒");
    assert!(has_nudge(&cap[2]), "第 2 次只读后（streak=2）应注入提醒: {:?}", cap[2].last());
    let nudge_count = cap[4]
        .iter()
        .filter(|m| m.get("content").and_then(Value::as_str).map(|c| c.contains("次工具调用")).unwrap_or(false))
        .count();
    assert_eq!(nudge_count, 1, "写入后计数清零，不应重复提醒（累计仅 1 条）");

    let mem = mem_state.lock().unwrap();
    assert!(
        mem.iter().any(|m| m.content.as_deref().map(|c| c.contains("次工具调用")).unwrap_or(false)),
        "提醒须落 memory（下一轮/压缩后仍可见）"
    );
}


/// 只读硬上限（端到端）：软提醒可被模型无视，连续无产出调用达到 READ_ONLY_STOP_AFTER
/// 后必须转入强制收敛轮（剥离工具、注入收敛指令、正常交付结论而非继续循环）。
#[tokio::test]
async fn read_only_streak_hard_stop_forces_convergence() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("READ_ONLY_NUDGE_AFTER", std::env::var("READ_ONLY_NUDGE_AFTER").ok()),
        ("READ_ONLY_STOP_AFTER", std::env::var("READ_ONLY_STOP_AFTER").ok()),
        ("AGENT_TOOLS_ALLOW", std::env::var("AGENT_TOOLS_ALLOW").ok()),
    ]);
    std::env::set_var("READ_ONLY_NUDGE_AFTER", "2");
    std::env::set_var("READ_ONLY_STOP_AFTER", "3");
    std::env::remove_var("AGENT_TOOLS_ALLOW");

    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let saw_tools = Arc::new(Mutex::new(Vec::<bool>::new()));
    let read_call = || tool_call_resp(json!([{"id": "r", "name": "read_file", "arguments": {"path": "a.rs"}}]));
    let seq = Arc::new(Mutex::new(vec![
        read_call(),
        read_call(),
        read_call(),
        json!({"ok": true, "content": "结论：已完成只读分析。", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ]));
    let (captured2, saw2) = (captured.clone(), saw_tools.clone());
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        if let Some(msgs) = env.payload.get("messages").and_then(|m| m.as_array()) {
            captured2.lock().unwrap().push(msgs.clone());
        }
        saw2.lock().unwrap().push(env.payload.get("tools").is_some());
        let mut s = seq.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap_or_else(|| json!({"ok": false}))
        }
    });
    let tools = MockPlugin::simple("tools", &["tools.exec"], |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [
            {"name": "read_file", "description": "read", "parameters": {}}
        ]}),
        Some("call") => json!({"ok": true, "result": {"content": "hello"}}),
        _ => json!({"ok": false}),
    });
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        llm,
        tools,
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "分析一下").await;
    assert_eq!(r["ok"], json!(true), "硬上限是软收敛，回合应正常交付: {r}");
    assert_eq!(r["answer"], json!("结论：已完成只读分析。"));
    let cap = captured.lock().unwrap();
    let st = saw_tools.lock().unwrap();
    assert_eq!(cap.len(), 4, "第 3 次只读后进入收敛轮，不再继续工具循环: {}", cap.len());
    assert_eq!(&st[..3], &[true, true, true], "前三轮带工具");
    assert_eq!(st[3], false, "收敛轮必须剥离工具");
    assert!(
        cap[3].iter().any(|m| m.get("content").and_then(Value::as_str).map(|c| c.contains("[policy:read_only_wrap_up]")).unwrap_or(false)),
        "收敛轮必须注入只读硬上限指令: {:?}",
        cap[3].last()
    );
    let evs = events.lock().unwrap();
    assert!(
        evs.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("policy") && e.get("where").and_then(Value::as_str) == Some("read_only_wrap_up")),
        "trace 应记录 read_only_wrap_up 策略事件"
    );
    let summary = evs.iter().find(|e| e.get("type").and_then(Value::as_str) == Some("chat_summary")).cloned().unwrap_or(Value::Null);
    assert_eq!(summary["stopped_by"], json!("read_only"), "chat 摘要应标记 read_only: {summary}");
}

/// 单回合轮次软上限（端到端）：即使中间有写入会让只读计数复位，达到 TURN_ROUND_LIMIT
/// 也必须转入强制收敛轮，而不是继续无限循环。
#[tokio::test]
async fn turn_round_limit_forces_convergence() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("TURN_ROUND_LIMIT", std::env::var("TURN_ROUND_LIMIT").ok()),
        ("READ_ONLY_NUDGE_AFTER", std::env::var("READ_ONLY_NUDGE_AFTER").ok()),
        ("READ_ONLY_STOP_AFTER", std::env::var("READ_ONLY_STOP_AFTER").ok()),
        ("AGENT_TOOLS_ALLOW", std::env::var("AGENT_TOOLS_ALLOW").ok()),
    ]);
    std::env::set_var("TURN_ROUND_LIMIT", "2");
    std::env::set_var("READ_ONLY_NUDGE_AFTER", "0");
    std::env::set_var("READ_ONLY_STOP_AFTER", "0");
    std::env::remove_var("AGENT_TOOLS_ALLOW");

    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let saw_tools = Arc::new(Mutex::new(Vec::<bool>::new()));
    let read_call = || tool_call_resp(json!([{"id": "r", "name": "read_file", "arguments": {"path": "a.rs"}}]));
    let seq = Arc::new(Mutex::new(vec![
        read_call(),
        read_call(),
        json!({"ok": true, "content": "阶段结论：已收敛。", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ]));
    let saw2 = saw_tools.clone();
    let llm = MockPlugin::simple("llm-adapter", &["llm.chat"], move |env| {
        saw2.lock().unwrap().push(env.payload.get("tools").is_some());
        let mut s = seq.lock().unwrap();
        if s.len() > 1 {
            s.remove(0)
        } else {
            s.first().cloned().unwrap_or_else(|| json!({"ok": false}))
        }
    });
    let tools = MockPlugin::simple("tools", &["tools.exec"], |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [
            {"name": "read_file", "description": "read", "parameters": {}}
        ]}),
        Some("call") => json!({"ok": true, "result": {"content": "hello"}}),
        _ => json!({"ok": false}),
    });
    let kernel = boot(vec![
        mock_memory_traced(mem_state.clone(), events.clone()),
        llm,
        tools,
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "分析一下").await;
    assert_eq!(r["ok"], json!(true), "轮次软上限应正常收敛: {r}");
    assert_eq!(r["answer"], json!("阶段结论：已收敛。"));
    let st = saw_tools.lock().unwrap();
    assert_eq!(st.len(), 3, "第 2 轮后进入收敛轮: {:?}", *st);
    assert_eq!(&st[..], &[true, true, false], "收敛轮必须剥离工具");
    let evs = events.lock().unwrap();
    assert!(
        evs.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("policy") && e.get("where").and_then(Value::as_str) == Some("round_limit_wrap_up")),
        "trace 应记录 round_limit_wrap_up 策略事件"
    );
    let summary = evs.iter().find(|e| e.get("type").and_then(Value::as_str) == Some("chat_summary")).cloned().unwrap_or(Value::Null);
    assert_eq!(summary["stopped_by"], json!("round_limit"), "chat 摘要应标记 round_limit: {summary}");
}

/// P1 行为护栏（端到端）：模型只回一句「现在开始撰写方案稿。」且不调用工具 →
/// 注入 act_nudge 续跑，第二次正常作答才算最终答复（实测 lane-5010-0 零产出收尾）。
#[tokio::test]
async fn announcement_without_tool_call_gets_act_nudge() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        json!({"ok": true, "content": "现在开始撰写方案稿。", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        json!({"ok": true, "content": "已完成，产物在 outputs/report.md。", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let kernel = boot(vec![
        mock_memory(mem_state.clone()),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "写方案").await;
    assert_eq!(r["ok"], json!(true), "提醒续跑后应正常完成: {r}");
    assert_eq!(r["answer"], json!("已完成，产物在 outputs/report.md。"), "最终答复应是第二次的真实答复");
    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "宣告式收尾应触发一次续跑: {}", cap.len());
    assert!(
        cap[1].iter().any(|m| m.get("content").and_then(Value::as_str).map(|c| c.contains("只宣布了接下来要做什么")).unwrap_or(false)),
        "第二次请求应包含 act_nudge 提醒: {:?}",
        cap[1].last()
    );
}

/// P0 prompt caching（0.3.6）：system 前缀跨用户轮次必须**字节一致**（不再按用户文本
/// 切换技能附录 brief/full）；动态环境上下文（含 context_note）只在每次请求尾部临时
/// 追加，不进入持久历史，下一轮请求里不得残留上一轮的动态段。
#[tokio::test]
async fn system_prefix_stable_across_turns_and_env_tail_transient() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
        ("LLM_CONTEXT_TOKENS", std::env::var("LLM_CONTEXT_TOKENS").ok()),
        ("CTX_BUDGET_TOKENS", std::env::var("CTX_BUDGET_TOKENS").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::remove_var("AGENT_SKILLS_APPENDIX");

    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        json!({"ok": true, "content": "ok1", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
        json!({"ok": true, "content": "ok2", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let mem_state = Arc::new(Mutex::new(Vec::<MemoryMsg>::new()));
    let kernel = boot(vec![
        mock_memory(mem_state),
        mock_llm_capturing(llm_script, captured.clone()),
        mock_tools(json!({"ok": true})),
        mock_assets("BODY"),
        agent_loop(8),
    ])
    .await;

    let send = |text: &str, note: &str| {
        let k = kernel.clone();
        let payload = json!({
            "op": "chat", "session_id": "s1", "user_text": text, "context_note": note
        });
        async move {
            k.dispatch(Envelope::new(PluginId::new("agent-loop"), payload)).await.expect("dispatch chat")
        }
    };
    let r1 = send("在吗", "NOTE-A").await;
    assert_eq!(r1["ok"], json!(true), "{r1}");
    let r2 = send("帮我实现一个技能", "NOTE-B").await;
    assert_eq!(r2["ok"], json!(true), "{r2}");

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "两轮各一次 LLM 调用: {}", cap.len());
    assert_eq!(cap[0][0]["content"], cap[1][0]["content"], "system 前缀跨轮必须字节一致");
    // 动态环境段只在本轮请求尾部出现
    let tail1 = cap[0].last().and_then(|m| m["content"].as_str()).unwrap_or("");
    assert!(tail1.contains("[环境上下文") && tail1.contains("NOTE-A"), "首轮尾部应含动态段: {tail1}");
    assert!(
        cap[1].iter().all(|m| m["content"].as_str().map(|c| !c.contains("NOTE-A")).unwrap_or(true)),
        "上一轮动态段不得残留在下一轮请求历史里: {:?}",
        cap[1]
    );
    let tail2 = cap[1].last().and_then(|m| m["content"].as_str()).unwrap_or("");
    assert!(tail2.contains("NOTE-B"), "次轮尾部应含本轮动态段: {tail2}");
    assert!(
        !cap[1][0]["content"].as_str().unwrap_or("").contains("NOTE-B"),
        "context_note 不得进 system（否则前缀每轮漂移）"
    );
    assert_eq!(cap[1][1], cap[0][1], "历史中的首条 user 消息保持原样（前缀连续）");
}

/// P0 prompt caching（0.3.6）：轮内历史只追加——旧工具结果不再被逐轮就地折叠
/// （旧实现每轮改写更早的 tool 消息，使历史前缀漂移、缓存反复失效）。
#[tokio::test]
async fn round_history_is_append_only_and_old_tool_results_not_folded() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
        ("TOOL_RESULT_LIMIT", std::env::var("TOOL_RESULT_LIMIT").ok()),
        ("CTX_BUDGET_TOKENS", std::env::var("CTX_BUDGET_TOKENS").ok()),
        ("COMPACT_TRIGGER", std::env::var("COMPACT_TRIGGER").ok()),
        ("HISTORY_LIMIT", std::env::var("HISTORY_LIMIT").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::remove_var("AGENT_SKILLS_APPENDIX");
    std::env::remove_var("TOOL_RESULT_LIMIT");
    std::env::remove_var("CTX_BUDGET_TOKENS");
    std::env::remove_var("HISTORY_LIMIT");

    let big = "L".repeat(800);
    let big2 = big.clone();
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let calls = json!([
        {"id": "c1", "name": "calculator", "arguments": {"n": 1}},
        {"id": "c2", "name": "calculator", "arguments": {"n": 2}},
        {"id": "c3", "name": "calculator", "arguments": {"n": 3}},
        {"id": "c4", "name": "calculator", "arguments": {"n": 4}}
    ]);
    let llm_script = vec![
        tool_call_resp(calls),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let tools = MockPlugin::simple("tools", &["tools.exec"], move |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [{"name": "calculator", "description": "math", "parameters": {}}]}),
        Some("call") => json!({"ok": true, "result": big2}),
        _ => json!({"ok": false}),
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        tools,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "do it").await;
    assert_eq!(r["ok"], json!(true), "{r}");

    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 2, "r1 + r2 两次 LLM 调用: {}", cap.len());
    assert_eq!(cap[0][0], cap[1][0], "system 字节在轮内保持一致");
    assert_eq!(cap[0][1], cap[1][1], "首条 user 消息在轮内保持不变（前缀只追加）");
    let tool_msgs: Vec<&str> = cap[1]
        .iter()
        .filter(|m| m["role"] == json!("tool"))
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(tool_msgs.len(), 4, "4 个工具结果都应回喂");
    assert!(
        tool_msgs.iter().all(|c| !c.contains("旧工具结果已折叠")),
        "旧工具结果不得被逐轮就地折叠: {tool_msgs:?}"
    );
    assert!(tool_msgs[0].contains(&big), "最旧工具结果应保持全文");
}

/// P2 同回合去重：同一只读工具 + 完全相同参数在同一回合重复调用时复用首次结果，
/// 不重复执行工具（第二轮不再真正调用 tools.exec 的 call）。
#[tokio::test]
async fn same_turn_duplicate_readonly_tool_reuses_cached_result() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = EnvGuard(vec![
        ("AGENT_SYSTEM_PROMPT", std::env::var("AGENT_SYSTEM_PROMPT").ok()),
        ("AGENT_SKILLS_APPENDIX", std::env::var("AGENT_SKILLS_APPENDIX").ok()),
        ("NO_PROGRESS_REPEAT_LIMIT", std::env::var("NO_PROGRESS_REPEAT_LIMIT").ok()),
        ("CTX_BUDGET_TOKENS", std::env::var("CTX_BUDGET_TOKENS").ok()),
    ]);
    std::env::set_var("AGENT_SYSTEM_PROMPT", "SYS");
    std::env::remove_var("AGENT_SKILLS_APPENDIX");
    std::env::remove_var("NO_PROGRESS_REPEAT_LIMIT");

    let call_count = Arc::new(AtomicUsize::new(0));
    let cc = call_count.clone();
    let captured = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let llm_script = vec![
        tool_call_resp(json!([{"id": "c1", "name": "read_file", "arguments": {"path": "a.rs"}}])),
        tool_call_resp(json!([{"id": "c2", "name": "read_file", "arguments": {"path": "a.rs"}}])),
        json!({"ok": true, "content": "done", "tool_calls": [], "model": "mock", "finish_reason": "stop"}),
    ];
    let tools = MockPlugin::simple("tools", &["tools.exec"], move |env| match env.payload.get("op").and_then(|v| v.as_str()) {
        Some("list") => json!({"ok": true, "tools": [{"name": "read_file", "description": "read", "parameters": {}}]}),
        Some("call") => {
            cc.fetch_add(1, Ordering::SeqCst);
            json!({"ok": true, "result": {"content": "CACHED-BODY"}})
        }
        _ => json!({"ok": false}),
    });
    let kernel = boot(vec![
        mock_memory(Arc::new(Mutex::new(vec![]))),
        mock_llm_capturing(llm_script, captured.clone()),
        tools,
        agent_loop(8),
    ])
    .await;
    let r = chat(&kernel, "read it twice").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(call_count.load(Ordering::SeqCst), 1, "重复的只读调用只应真正执行一次");
    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 3, "两轮工具 + 一轮收尾: {}", cap.len());
    let tool_msgs: Vec<&str> = cap[2]
        .iter()
        .filter(|m| m["role"] == json!("tool"))
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(tool_msgs.len(), 2, "两次调用都要回喂结果");
    assert!(tool_msgs.iter().all(|c| c.contains("CACHED-BODY")), "{tool_msgs:?}");
}
