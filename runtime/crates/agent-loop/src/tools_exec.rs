//! 工具波次与产物/来源登记（R12 拆分自 lib.rs）。
//!
//! 职责：`act_begin` / `act_exec` / `act_end`（行动三段：观测 / 执行 / 回喂观测，
//! P4 并行波次的执行单元）、产物检测（`detect_artifacts` / `scan_artifact_paths` /
//! `output_dir` / `fresh_artifact`）、来源登记（`detect_sources` / `extract_sources`）、
//! 字符截断（`truncate_chars`）。

use super::config::AgentLoopConfig;
use super::*;
use std::time::Instant;

// ── R16：观测计划（胸牌驱动） ────────────────────────────────────────────────

/// 从工具胸牌（`ToolSpec.obs`）解析出的观测策略。编排层据此分派产物/变更/来源
/// 登记，对工具名**零知识**——换工具集、改工具名不再弄瞎前端卡片。
#[derive(Debug, Default, Clone)]
pub(super) struct ObsPlan {
    artifacts: Option<ObsArtifacts>,
    changes: Option<ObsChanges>,
    sources: Option<ObsSources>,
}

#[derive(Debug, Clone, Copy)]
enum ObsArtifacts {
    /// result.path/bytes 结构化承载（write_file 形态）
    Structured,
    /// result.output 自由文本启发式扫描（bash 形态）
    OutputText,
}

#[derive(Debug, Clone)]
struct ObsChanges {
    /// file_change 事件的 op 值（前端变更 chip 标签）
    op: String,
    /// true = result.changes[] 逐条展开（每条自带 path/undo）；false = 结果即一次变更
    list: bool,
}

#[derive(Debug, Clone, Copy)]
enum ObsSources {
    /// result.results[]{title,url}（web_search 形态）
    ResultList,
    /// result.url 单链接（web_read 形态）
    SingleUrl,
}

impl ObsPlan {
    /// 解析观测计划：胸牌优先，沉默才查遗留注册表。未知取值按未声明处理
    /// （胸牌新增枚举值对旧编排层透明降级，不 panic 不误登记）。
    pub(super) fn resolve(name: &str, obs: Option<&ToolObs>) -> Self {
        let Some(o) = obs else {
            return Self::legacy(name);
        };
        Self {
            artifacts: match o.artifacts.as_deref() {
                Some("structured") => Some(ObsArtifacts::Structured),
                Some("output_text") => Some(ObsArtifacts::OutputText),
                _ => None,
            },
            changes: o.changes.as_ref().map(|c| ObsChanges {
                op: c.op.clone(),
                list: c.from.as_deref() == Some("change_list"),
            }),
            sources: match o.sources.as_deref() {
                Some("result_list") => Some(ObsSources::ResultList),
                Some("single_url") => Some(ObsSources::SingleUrl),
                _ => None,
            },
        }
    }

    /// 遗留注册表（obs 未声明时的回落，仅覆盖五个内置名）。**只减不增**——
    /// 新工具/改名工具必须经 ToolSpec.obs 声明（胸牌），否则不产生卡片事件。
    fn legacy(name: &str) -> Self {
        match name {
            "write_file" => Self {
                artifacts: Some(ObsArtifacts::Structured),
                changes: Some(ObsChanges { op: "write".into(), list: false }),
                sources: None,
            },
            "edit_file" => Self {
                artifacts: Some(ObsArtifacts::Structured),
                changes: Some(ObsChanges { op: "edit".into(), list: false }),
                sources: None,
            },
            "bash" => Self {
                artifacts: Some(ObsArtifacts::OutputText),
                changes: Some(ObsChanges { op: "bash".into(), list: true }),
                sources: None,
            },
            "web_search" => Self { sources: Some(ObsSources::ResultList), ..Default::default() },
            "web_read" => Self { sources: Some(ObsSources::SingleUrl), ..Default::default() },
            _ => Self::default(),
        }
    }
}

/// 按字符截断（UTF-8 安全）。超限时追加省略标记——模型必须能感知结果被裁剪，
/// 而非把残缺内容当作完整事实。
pub(super) fn truncate_chars(s: &str, max: usize) -> String {
    let total = s.chars().count();
    if max == 0 || total <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str(&format!("\n…[truncated, {total} chars total, showing first {max}]"));
    out
}

/// 回喂预算按工具分化（PLAN tools §十一 v5）：统一 8000 字符会把 read_file / grep /
/// symbols_search 的大结果腰斩，agent 被迫多轮 offset 续读（效率根因 #1）。
/// 信息密集型工具按基线（TOOL_RESULT_LIMIT，0=禁用语义不变）放大倍数放行，其余维持基线。
pub(super) fn effective_result_limit(tool: &str, cfg: &AgentLoopConfig) -> usize {
    if cfg.tool_result_limit == 0 {
        return 0;
    }
    let mult = match tool {
        "read_file" => 2,                       // 一次 ~16K 字符（约 500 行），更大文件走 offload + read_file 分页
        "web_read" => 2,                        // 网页正文一次读全；仍保留 offload 原文
        "grep" | "symbols_search" => 2,         // 命中块 / 引用清单不被腰斩
        _ => 1,
    };
    cfg.tool_result_limit * mult
}

/// 执行闸（`from_dispatch`）：被别的 agent 派来的活，**这一轮禁止再派**。
///
/// 只摘清单（`chat.rs::strip_dispatch_agent_tool`）等于白名单是装饰：历史里的工具名、
/// deferred 报名都能把它调回来。所以这里独立成函数，在 `act_exec` 最前面拦，
/// 并给模型一条能读懂原因的 K400——否则它会就地兜圈子找别的 agent。
fn dispatch_denied(preset_rt: &super::presets::PresetRuntime, tc: &ToolCall) -> Option<Value> {
    if !preset_rt.from_dispatch || tc.name != super::RESERVED_DISPATCH_AGENT {
        return None;
    }
    Some(json!({
        "ok": false,
        "error": {
            "code": "K400",
            "field": "dispatch_agent",
            "message": "这条活是别的 agent 派给你的：本轮禁止再派（dispatch_agent 已禁用），请自己做完并把结果作为回答返回。"
        }
    }))
}

impl AgentLoopPlugin {
    /// 行动前奏：登记 tool_call 观测（trace + tracing 日志）。
    /// 并行波次开始前由 chat_body 按**声明顺序**统一发出（trace 顺序稳定）。
    pub(super) async fn act_begin(&self, src: &Envelope, session_id: &str, round: u32, tc: &ToolCall) {
        tracing::info!(target: "react_progress", round, tool = %tc.name, "▶ round {round}: {}", tc.name);
        // W18 安全边界：tool_call 事件的 args 也脱敏（read_file/bash 的 path 含密钥时；
        // LLM 自身发的 args 理论上不含明文，但 bash 命令如 cat config.json 不经此闸
        // 的话输出仍会泄露——args 脱敏是双重保险，且对前端内联 diff 一视同仁）。
        let mut safe_args = tc.arguments.clone();
        super::secrets::scrub_value(&mut safe_args);
        self.trace(src, session_id, json!({"type": "tool_call", "round": round, "name": tc.name, "id": tc.id, "args": safe_args}))
            .await;
    }

    /// 行动执行：保留名 `task` 路由子代理（07 §2.2），`load_skill` 路由 assets（07 §2.2），
    /// 其余走 tools.exec。失败合成 ok:false 结果回喂（不中断循环）。
    /// 不含事件发射——并行执行时事件顺序由 chat_body 统一编排（声明顺序，稳定）。
    /// 返回 (工具结果, 耗时ms)。`depth` 为当前链上的委派深度（0=顶层，随链传播）；
    /// `budget_snap` 为传给子代理的预算快照（T4 + P4b：剩余 token 已是按本批派发个数
    /// 切分后的额度，任务根让子链把用量写进同一本花费账；P4 另带切分前的父剩余，
    /// 供 `run_subagent` 做第二道钳制）。
    pub(super) async fn act_exec(
        &self,
        src: &Envelope,
        session_id: &str,
        depth: u32,
        tc: &ToolCall,
        budget_snap: Option<super::subagent::BudgetSnap>,
        deferred: &[String],
        round: u32,
        preset_rt: &super::presets::PresetRuntime,
    ) -> (Value, u64) {
        let started = Instant::now();
        // 闸⑤（工具白名单 `AGENT_TOOLS_ALLOW`）：白名单外的工具**不许执行**，不只是不许看见。
        //
        // 与技能白名单同一教训（`skills.rs` 的四闸）：`chat.rs` 里对下发清单做的收窄只决定
        // 「模型看得见什么」。会话历史里可能已经有这个名字（白名单改窄之前用过）、
        // deferred 报名（`load_tools`）也可能把它重新并进清单——只挡清单等于白名单是装饰。
        //
        // 保留工具（`task` / `load_skill` / `skill_install` / `load_tools` / `ask_user`）
        // **同样受约束**：委派与装载本身就是最强的能力，不该被悄悄豁免；profile 想给就该
        // 显式列出。这条取舍的代价是「收窄的工具白名单必须把保留工具也写进去」，
        // 换来的是「白名单就是全部可调工具」这一个可验证的语义。
        let mut gate_cfg = AgentLoopConfig::from_env(self.max_rounds);
        if preset_rt.tools_allow.is_some() {
            gate_cfg.tools_allow = preset_rt.tools_allow.clone();
        }
        if let Some(denied) = dispatch_denied(preset_rt, tc) {
            return (denied, started.elapsed().as_millis() as u64);
        }
        if !super::presets::is_meta_transport_tool(&tc.name) && !super::skills::tool_allowed(&gate_cfg, &tc.name) {
            let allow = gate_cfg.tools_allow.clone().unwrap_or_default();
            self.trace(
                src,
                session_id,
                json!({"type": "tool_denied", "tool": tc.name.trim(), "gate": "exec", "allow": allow}),
            )
            .await;
            let mut denied = super::skills::tool_denied(tc.name.trim(), &allow);
            super::secrets::scrub_value(&mut denied);
            return (denied, started.elapsed().as_millis() as u64);
        }
        if preset_rt.pure_ptc_hidden.contains(&tc.name) {
            let denied = json!({
                "ok": false,
                "error": {
                    "code": "PTC_USE_RUN_CODE",
                    "message": format!("当前为纯 PTC 模式，{} 不能直接调用。请改用 run_code，在 program 里写 `const r = await tools.{}(...); return ...;`。", tc.name, tc.name),
                }
            });
            return (denied, started.elapsed().as_millis() as u64);
        }
        if preset_rt.plan_read_only() && !super::presets::plan_allows_tool(&tc.name) {
            let denied = json!({
                "ok": false,
                "error": {
                    "code": "PLAN_MODE_READ_ONLY",
                    "message": format!("计划模式为只读模式：{} 已被执行闸禁用。请用 read_file / list_dir / grep 勘察后通过 exit_plan_mode 提交计划。", tc.name),
                }
            });
            return (denied, started.elapsed().as_millis() as u64);
        }
        let result = if tc.name == super::presets::RESERVED_RUN_CODE {
            self.run_ptc_code(src, session_id, round, tc, preset_rt).await
        } else if tc.name == super::presets::RESERVED_EXIT_PLAN_MODE {
            let p = tc.arguments.get("plan").and_then(Value::as_str).unwrap_or("").trim();
            if p.is_empty() {
                json!({"ok": false, "error": {"code": "K400", "field": "plan", "message": "exit_plan_mode 需非空参数 {\"plan\": Markdown 计划}"}})
            } else {
                json!({"ok": true, "exit_plan_mode": true, "plan": p})
            }
        } else if tc.name == RESERVED_ASK_USER {
            // G 轮：向用户提问并暂停回合。此处只**校验并回显**问题文本——真正的
            // 暂停由 chat 侧在波次末判定（act_exec 单条工具不知道本轮还有没有别
            // 的调用要跑，也不该知道：暂停是回合级决策，不是工具级副作用）。
            // 返回 `paused: true` 作为 chat 侧的信号位。
            let q = tc.arguments.get("question").and_then(Value::as_str).unwrap_or("").trim();
            if q.is_empty() {
                json!({"ok": false, "error": {"code": "K400", "field": "question",
                    "message": "ask_user 需非空参数 {\"question\": str}（要问用户的问题）"}})
            } else {
                json!({"ok": true, "paused": true, "question": q, "tool_call_id": tc.id})
            }
        } else if tc.name == RESERVED_LOAD_TOOLS {
            // G 轮：按需装载报名。结果只回名字——schema 下一轮随工具清单下发，回喂一遍
            // 等于同一条信息花两遍 token（且 tool_result 另有 8000 字符回喂上限，大
            // schema 会被腰斩成残缺 JSON，比不回更糟）。
            tools_defer::load_tools_result(tc, deferred)
        } else if tc.name == RESERVED_TASK {
            // 子代理委派（Phase 3-3）：全新会话复用 agent.chat 全链路，仅回传最终答案
            let task_text = tc.arguments.get("task").and_then(Value::as_str).unwrap_or("");
            if task_text.trim().is_empty() {
                json!({"ok": false, "error": {"code": "K400", "field": "task", "message": "task 工具需非空参数 {\"task\": str}（子任务自包含描述）"}})
            } else {
                // P4 交接单：可选。空白 = 没给（模型常把可选参数填成 ""），
                // 由 `run_subagent` 统一 trim 后再判空——判空只放一处，避免「这里当空、
                // 那里当非空」两套语义。
                let handoff = tc.arguments.get("handoff").and_then(Value::as_str);
                self.run_subagent(src, session_id, task_text, handoff, depth, budget_snap).await
            }
        } else if tc.name == RESERVED_CALL_AGENT {
            // P2 跨 agent 派活：交给另一个 agent 实例。与 task 的差别（同一 agent-loop
            // vs 另一个窗口的人格/模型/技能集）见 call_agent.rs 头注释。
            // 预算：不随链衰减——对面的墙钟预算由 timeout_ms 表达（对面是独立进程，
            // 有自己的 env 预算），把本会话的 token 余额搬过去没有意义。
            self.run_call_agent(src, session_id, depth, tc).await
        } else if tc.name == RESERVED_DISPATCH_AGENT {
            // S 轮异步派活：与 call_agent 并列（同一个 capability `agents.call`，op 换成
            // `dispatch`），差别只在**不等**。故闸①（白名单）与闸⑤（深度）对两者同样生效——
            // 一个「派完就走」的工具如果比「派了要等」的更宽松，白名单就变成了只挡慢的那条路。
            self.run_dispatch_agent(src, session_id, depth, tc).await
        } else if tc.name == RESERVED_SKILL_INSTALL {
            // R9 技能安装编排（不进 tools 分发）
            let name = tc.arguments.get("name").and_then(Value::as_str).unwrap_or("");
            self.skill_install(src, session_id, name).await
        } else if tc.name == RESERVED_LOAD_SKILL {
            // assets 路由；成功时发 skill_loaded 事件（会话技能集重放推导依据，R9）。
            // R9b：load_skill 即完成「读正文 + 装配套工具」——装载编排原只挂 skill_install，
            // 模型按习惯只调 load_skill 时工具永不进池（媒体生成不可见的根因），故在此合并；
            // preset 装载即启用，下一轮起并入会话清单。
            let name = tc.arguments.get("name").and_then(Value::as_str).unwrap_or("");
            // 闸 ②（加载准入）：白名单外的技能既不许读正文，也不许装工具。
            // 必须挡在 assets 往返**之前**——`skills.load` 的返回体里带技能正文，
            // 「先读回来再丢掉」等于把白名单变成了只遮 UI 的装饰。
            let cfg = AgentLoopConfig::from_env(self.max_rounds);
            if !super::skills::skill_allowed(&cfg, name) {
                let allow = cfg.skills_allow.clone().unwrap_or_default();
                self.trace(
                    src,
                    session_id,
                    json!({"type": "skill_denied", "skill": name.trim(), "gate": "load", "allow": allow}),
                )
                .await;
                let mut denied = super::skills::skill_denied(name.trim(), &allow, "加载准入");
                super::secrets::scrub_value(&mut denied);
                return (denied, started.elapsed().as_millis() as u64);
            }
            let mut v = match self
                .call(src, CAP_ASSETS, json!({"op": "skills.load", "name": name}), ASSETS_DEADLINE)
                .await
            {
                Ok(v) => v,
                Err(e) => json!({"ok": false, "error": {"code": e.code(), "message": e.to_string()}}),
            };
            if v.get("ok") == Some(&json!(true)) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    self.trace(src, session_id, json!({"type": "skill_loaded", "skill": trimmed})).await;
                    let (tools_loaded, tools_pending, issues) =
                        self.install_skill_tools(src, trimmed, &v).await;
                    if v.get("tools_manifest").is_some() {
                        // 有声明才发安装事件（前端内联卡依据；纯文档技能不刷卡）
                        self.trace(
                            src,
                            session_id,
                            json!({"type": "skill_installed", "skill": trimmed, "tools_loaded": tools_loaded, "tools_pending": tools_pending}),
                        )
                        .await;
                    }
                    // 装载结果并入回喂：模型可感知工具就绪（loaded）/待启用（pending）
                    v["tools_loaded"] = json!(tools_loaded);
                    v["tools_pending"] = json!(tools_pending);
                    if !issues.is_empty() {
                        v["tool_issues"] = json!(issues);
                    }
                }
            }
            v
        } else {
            match self
                .call(
                    src,
                    CAP_TOOLS,
                    json!({"op": "call", "name": tc.name, "args": tc.arguments, "session_id": session_id}),
                    tools_deadline(),
                )
                .await
            {
                Ok(v) => v,
                Err(e) => json!({"ok": false, "error": {"code": e.code(), "message": e.to_string()}}),
            }
        };
        // W18 安全边界：结果进入历史/事件/trace 前统一密钥脱敏——LLM 从未见过明文
        // 就吐不出明文（read_file config.json / bash cat+printenv / grep 等所有路径
        // 共用此咽喉，一处闸全覆盖）。
        let mut result = result;
        super::secrets::scrub_value(&mut result);
        (result, started.elapsed().as_millis() as u64)
    }

    /// 行动收尾：tool_result 观测。`ms` 为该工具自身耗时（并行下与墙钟无关）；
    /// `memory_truncated` 表明回喂进 memory 的内容是否被截断（PLAN R2 后全文不再入库）。
    /// `obs` 为该工具的胸牌（ToolSpec.obs，R16）——观测分派按胸牌走，未声明回落遗留注册表。
    pub(super) async fn act_end(
        &self,
        src: &Envelope,
        session_id: &str,
        round: u32,
        tc: &ToolCall,
        result: &Value,
        ms: u64,
        cfg: &AgentLoopConfig,
        obs: Option<&ToolObs>,
    ) -> bool {
        let plan = ObsPlan::resolve(&tc.name, obs);
        tracing::info!(target: "react_progress", round, tool = %tc.name, ms, "✓ round {round}: {} ({}ms)", tc.name, ms);
        // 事件日志：结果截断（防大输出撑爆审计文件），memory 侧另有按工具分化的预算
        // （effective_result_limit，与 chat.rs 回喂点口径一致）
        // P4 降开销（序列化协议统一）：结果只 `to_string()` 一次，紧随其后的
        // 一次扫描同时得出总字符数与截断前缀——避免全量序列化后再 `chars().count()`
        // 与 `chars().take().collect()` 各扫一遍的重复成本（大结果上尤为明显）。
        let result_str = result.to_string();
        let limit = effective_result_limit(&tc.name, cfg);
        let mut full_chars = 0usize;
        let mut truncated = String::new();
        for (i, ch) in result_str.chars().enumerate() {
            if i < 2000 {
                truncated.push(ch);
            }
            full_chars = i + 1;
        }
        self.trace(
            src,
            session_id,
            json!({
                "type": "tool_result", "round": round, "name": tc.name, "id": tc.id, "ms": ms,
                "ok": result.get("ok") == Some(&json!(true)),
                "result_truncated": truncated,
                "memory_truncated": limit > 0 && full_chars > limit,
            }),
        )
        .await;
        // 产物登记：给用户的成品文件在事件流里结构化落账，前端渲染可点击文件卡片
        self.detect_artifacts(src, session_id, tc, result, cfg, &plan).await;
        // 来源登记：web 检索/阅读的引用链接结构化落账，前端渲染溯源卡（信息溯源）
        self.detect_sources(src, session_id, tc, result, &plan).await;
        // 变更登记（V2 执行可见性）：写/编辑成功 → file_change 事件结构化落账，
        // 前端聚合为头部「📝 文件变更」chip + 抽屉（随时可答「agent 动了哪些文件」）
        // P1 只读循环护栏：返回本次是否登记了 file_change（写/编辑/bash 改文件）。
        self.detect_file_changes(src, session_id, round, result, &plan).await
    }

    /// 产物检测（R16 元数据驱动）：按胸牌 `artifacts` 分派——structured 直接取
    /// result.path/bytes；output_text 从输出文本扩展名启发式扫描（python-docx 等
    /// 子进程产物）。误报无害——前端点击由 /files 服务兜底 404；漏报仅少一张卡片。
    pub(super) async fn detect_artifacts(
        &self,
        src: &Envelope,
        session_id: &str,
        tc: &ToolCall,
        result: &Value,
        cfg: &AgentLoopConfig,
        plan: &ObsPlan,
    ) {
        if result.get("ok") != Some(&json!(true)) {
            return;
        }
        let inner = result.get("result").cloned().unwrap_or(json!({}));
        match plan.artifacts {
            Some(ObsArtifacts::Structured) => {
                if let Some(p) = inner.get("path").and_then(Value::as_str) {
                    // 路径归一为正斜杠：Windows 下 _display 产出反斜杠，卡片展示/URL/跨平台一致性统一
                    let p = p.replace('\\', "/");
                    // 只登记「给用户的成品」：脚本/数据/自扩展文件是中间产物，不上卡片
                    let name = p.rsplit('/').next().unwrap_or("");
                    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                    let is_product = Self::PRODUCT_EXTS.contains(&ext.as_str());
                    let is_meta = name == "SKILL.md" || name == "tools.json";
                    if is_product && !is_meta {
                        self.trace(
                            src,
                            session_id,
                            json!({
                                "type": "artifact", "path": p, "tool": tc.name,
                                "bytes": inner.get("bytes").and_then(Value::as_u64),
                            }),
                        )
                        .await;
                    }
                }
            }
            Some(ObsArtifacts::OutputText) => {
                let out = inner.get("output").and_then(Value::as_str).unwrap_or("");
                for p in Self::scan_artifact_paths(out, &cfg.output_dir) {
                    if !self.fresh_artifact(session_id, &p) {
                        continue; // 历史文件：ls/git 输出误报，不上卡
                    }
                    self.trace(src, session_id, json!({"type": "artifact", "path": p, "tool": tc.name}))
                        .await;
                }
            }
            None => {}
        }
    }

    /// 变更登记（执行可见性 V2 + W16，R16 元数据驱动）：按胸牌 `changes` 分派——
    /// single_path 单事件（path/undo 透传）；change_list 从 `result.changes[]` 展开多事件
    /// （新增/修改/删除 + undo 引用）。事件进既有 trace（只追加）、SSE 透传、schema 只增
    /// 不改。区外改动（噪音/流/产物/工作区外）不产生事件。子代理变更经 trace 镜像自动
    /// 汇入父会话（打 sub 标签）。
    pub(super) async fn detect_file_changes(
        &self,
        src: &Envelope,
        session_id: &str,
        round: u32,
        result: &Value,
        plan: &ObsPlan,
    ) -> bool {
        // P1：返回本次是否产生了**产出文件**变更（chat.rs 只读循环护栏据此清零连续无改动计数）。
        // .scratch 下的临时脚本/草稿属于勘察工具，不算产出，不重置连续计数。
        let mut wrote = false;
        for mut ev in Self::file_change_events_for(result, plan) {
            let path = ev.get("path").and_then(Value::as_str).unwrap_or("");
            let scratch = path.starts_with(".scratch/")
                || path.contains("/.scratch/")
                || path.contains(".scratch\\");
            if !scratch {
                wrote = true;
            }
            ev["round"] = json!(round);
            self.trace(src, session_id, ev).await;
        }
        wrote
    }

    /// 多事件版（W16 + R16）：single_path 单事件（path 归一正斜杠，undo 原样透传——
    /// 回滚撤销与 diff 视图协议）；change_list 从 `result.changes[]` 展开逐条转发。
    /// op 取自胸牌声明；失败的执行不登记。
    pub(super) fn file_change_events_for(result: &Value, plan: &ObsPlan) -> Vec<Value> {
        if result.get("ok") != Some(&json!(true)) {
            return Vec::new();
        }
        let Some(c) = &plan.changes else {
            return Vec::new();
        };
        if !c.list {
            let inner = result.get("result").cloned().unwrap_or(json!({}));
            let Some(path) = inner.get("path").and_then(Value::as_str) else {
                return Vec::new();
            };
            let mut ev = json!({"type": "file_change", "path": path.replace('\\', "/"), "op": c.op});
            if let Some(u) = inner.get("undo") {
                ev["undo"] = u.clone();
            }
            vec![ev]
        } else {
            result
                .get("result")
                .and_then(|r| r.get("changes"))
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|ch| {
                            let path = ch.get("path").and_then(Value::as_str)?.replace('\\', "/");
                            let mut ev = json!({"type": "file_change", "path": path, "op": c.op});
                            if let Some(u) = ch.get("undo") {
                                ev["undo"] = u.clone();
                            }
                            Some(ev)
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    /// 兜底扫描路径的「新鲜度」闸：文件真实存在且 mtime ≥ 回合开始（容差 2s，吸收
    /// 文件系统时间精度）才登记——ls/git 列出的历史文件不再刷成产物卡。
    /// WORKSPACE_ROOT 未设置（e2e host 进程）或回合起点缺失 → 跳过校验保持旧行为。
    pub(super) fn fresh_artifact(&self, session_id: &str, path: &str) -> bool {
        let Some(ws) = std::env::var_os("WORKSPACE_ROOT").map(std::path::PathBuf::from) else {
            return true;
        };
        let started = self
            .turn_starts
            .lock()
            .unwrap()
            .get(session_id)
            .copied();
        let Some(started) = started else { return true };
        let p = std::path::Path::new(path);
        let full = if p.is_absolute() { p.to_path_buf() } else { ws.join(p) };
        match std::fs::metadata(&full).and_then(|m| m.modified()) {
            Ok(mt) => mt + std::time::Duration::from_secs(2) >= started,
            Err(_) => false,
        }
    }

    /// 来源登记（信息溯源，R16 元数据驱动）：按胸牌 `sources` 分派提取形状，引用链接
    /// 以 `sources` 事件结构化落账，前端在最终答案之后渲染「来源」卡。与产物登记同款
    /// 纪律：误报无害（仅多一条链接），漏报仅少一卡。
    pub(super) async fn detect_sources(&self, src: &Envelope, session_id: &str, tc: &ToolCall, result: &Value, plan: &ObsPlan) {
        if result.get("ok") != Some(&json!(true)) {
            return;
        }
        let inner = result.get("result").cloned().unwrap_or(json!({}));
        let items = Self::extract_sources(&inner, plan);
        if items.is_empty() {
            return;
        }
        let items: Vec<Value> = items
            .into_iter()
            .map(|(title, url)| json!({"title": title, "url": url}))
            .collect();
        self.trace(src, session_id, json!({"type": "sources", "tool": tc.name, "items": items}))
            .await;
    }

    /// 按胸牌 `sources` 形状提取 (title, url) 列表：http/https 白名单、URL 去重、上限 10 条
    /// （溯源卡是索引不是快照）。无 title 时用 URL 自身充作显示文本。
    pub(super) fn extract_sources(inner: &Value, plan: &ObsPlan) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut push = |title: &str, url: &str| {
            let url = url.trim();
            if !url.starts_with("http") || out.iter().any(|(_, u)| u == url) || out.len() >= 10 {
                return;
            }
            let title = title.trim();
            out.push((
                if title.is_empty() { url.to_string() } else { title.to_string() },
                url.to_string(),
            ));
        };
        match plan.sources {
            Some(ObsSources::ResultList) => {
                for r in inner.get("results").and_then(Value::as_array).into_iter().flatten() {
                    push(
                        r.get("title").and_then(Value::as_str).unwrap_or(""),
                        r.get("url").and_then(Value::as_str).unwrap_or(""),
                    );
                }
            }
            Some(ObsSources::SingleUrl) => push("", inner.get("url").and_then(Value::as_str).unwrap_or("")),
            None => {}
        }
        out
    }

    /// 自由文本（bash 输出 / 最终答案）扫描「疑似产物路径」：产物扩展名 + 路径字符，
    /// 去重保序。启发式：误报无害（/files 404 兜底）；含空格的绝对路径会被空白截断——
    /// 借 WORKSPACE_ROOT 的目录名把「…/工作区目录名/xxx」截成工作区相对路径。
    /// 双闸收紧（2026-09-06 实测回归：一次 bash 列目录把整仓 .md 刷成 30+ 张卡）：
    /// 二进制成品扩展名放行；文本类扩展（md/html/txt…）仅产物目录内放行——bash 输出
    /// 里 rg/ls/git 列出的源码与文档路径高频出现，不设此闸必刷屏。文本类成品仍可经
    /// write_file 结构化登记（PRODUCT_EXTS 全集，不受此限）。
    pub(super) fn scan_artifact_paths(text: &str, output_dir: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        // 工作区目录名（如 react-agent）：用于截掉绝对路径前缀（含空格路径被空白切断的场景）
        let root_name = std::env::var("WORKSPACE_ROOT")
            .ok()
            .and_then(|ws| std::path::Path::new(&ws).file_name().map(|n| n.to_string_lossy().into_owned()));
        let out_dir_prefix = format!("{}/", output_dir);
        for tok in text.split_whitespace() {
            let t = tok.trim_matches(|c: char| "()[]{}<>\"'`，。；：！？）【】、".contains(c));
            // 截前缀：token 中含「<sep>工作区目录名<sep>」→ 取其后的相对路径
            let mut t = t.to_string();
            if let Some(rn) = &root_name {
                for sep in ['\\', '/'] {
                    let marker = format!("{sep}{rn}{sep}");
                    if let Some(idx) = t.find(&marker) {
                        t = t[idx + marker.len()..].to_string();
                        break;
                    }
                }
            }
            let Some(dot) = t.rfind('.') else { continue };
            let (stem, ext) = t.split_at(dot);
            let ext = &ext[1..];
            if !Self::PRODUCT_EXTS.contains(&ext.to_ascii_lowercase().as_str())
                || stem.is_empty()
                || !stem.chars().all(|c| c.is_alphanumeric() || "\\/_-.~".contains(c))
            {
                continue;
            }
            let ext_l = ext.to_ascii_lowercase();
            let norm = t.replace('\\', "/");
            if !Self::SCAN_DOC_EXTS.contains(&ext_l.as_str()) && !norm.starts_with(&out_dir_prefix) {
                continue;
            }
            if !out.iter().any(|s| s.eq_ignore_ascii_case(&t)) {
                out.push(t);
            }
        }
        out
    }

    /// 成品扩展名白名单：卡片只收「给用户的交付物」，json/py 等中间脚本与数据不上卡。
    const PRODUCT_EXTS: &[&str] = &[
        "docx", "xlsx", "pptx", "pdf", "html", "htm", "md", "txt", "csv", "zip",
        "png", "jpg", "jpeg", "gif", "webp", "svg",
    ];

    /// 文本兜底扫描（bash 输出 / 最终答案）的扩展名闸：只认「二进制成品」。文本类
    /// 成品（md/html/txt…）仍可经 write_file 结构化登记、或写入产物目录（output_dir
    /// 前缀放行），避免把 rg/ls/git 输出里的整仓文档刷成产物卡。
    const SCAN_DOC_EXTS: &[&str] = &[
        "docx", "xlsx", "pptx", "pdf", "zip", "png", "jpg", "jpeg", "gif", "webp",
        "mp4", "webm", "mov",
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(from_dispatch: bool) -> super::super::presets::PresetRuntime {
        let plan = super::super::presets::PresetPlan::resolve(None, None);
        let mut rt = super::super::presets::PresetRuntime::new(plan, vec![], &[], &[], None);
        rt.from_dispatch = from_dispatch;
        rt
    }

    fn call(name: &str) -> ToolCall {
        ToolCall { id: "c1".into(), name: name.into(), arguments: json!({}) }
    }

    /// from_dispatch 的执行闸：被派来的活再调 dispatch_agent → K400，别的工具放行。
    /// 与清单收窄（chat.rs）配对——只挡清单等于白名单是装饰。
    #[test]
    fn from_dispatch_blocks_dispatch_agent_with_k400() {
        let rt = runtime(true);
        let denied = dispatch_denied(&rt, &call(super::super::RESERVED_DISPATCH_AGENT))
            .expect("from_dispatch 下必须拦 dispatch_agent");
        assert_eq!(denied["ok"], json!(false));
        assert_eq!(denied["error"]["code"], json!("K400"));
        assert_eq!(denied["error"]["field"], json!("dispatch_agent"));
        let msg = denied["error"]["message"].as_str().unwrap();
        assert!(msg.contains("禁止再派"), "必须说明为什么被拒: {msg}");
        assert!(msg.contains("自己做完"), "必须给出替代动作: {msg}");

        // 其余工具不受影响；非 from_dispatch 时 dispatch_agent 照常放行
        assert!(dispatch_denied(&rt, &call("read_file")).is_none());
        assert!(dispatch_denied(&runtime(false), &call(super::super::RESERVED_DISPATCH_AGENT)).is_none());
    }
}
