//! 原生 Agent 预设（借鉴 DeepSeek Harness preset 机制，跑在 rsi-agent 自己的 agent-loop 内，
//! 不依赖外部 `dsh` 进程）：
//! - `standard`：标准原生工具模式（默认，行为与改造前逐字节一致）；
//! - `ptc`：程序化工具调用（Programmatic Tool Calling）——模型只看到 `run_code` 工具，
//!   写 TypeScript/JS 程序在独立 Node 子进程里通过 `tools.<name>(args)` 调底层工具，
//!   中间结果留在程序内做循环/过滤/并发，只把精简 `return` 结果带回上下文；
//! - `minimal`：极简模式，只给 `bash` 一个工具；
//! - `chat`：纯对话模式，不下发任何工具；
//! - `plan`：计划模式——工具清单保持稳定（保前缀缓存），执行闸强制只读
//!   （write_file/edit_file/bash/todo 等一律拒绝），用 `exit_plan_mode` 提交计划并结束本轮等待确认。
//!
//! 工具呈现方式（`tool_presentation`）可与预设组合：`native` / `ptc` / `both`。

use super::config::AgentLoopConfig;
use super::*;
use futures::{FutureExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub(super) const RESERVED_RUN_CODE: &str = "run_code";
pub(super) const RESERVED_EXIT_PLAN_MODE: &str = "exit_plan_mode";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentPreset {
    Standard,
    Ptc,
    Minimal,
    Chat,
    Plan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Presentation {
    Native,
    Ptc,
    Both,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PresetPlan {
    pub preset: AgentPreset,
    pub presentation: Presentation,
}

impl PresetPlan {
    pub fn resolve(req_preset: Option<&str>, req_pres: Option<&str>) -> Self {
        let p_name = req_preset
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("AGENT_PRESET").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "standard".into())
            .to_ascii_lowercase();
        let preset = match p_name.as_str() {
            "ptc" => AgentPreset::Ptc,
            "minimal" => AgentPreset::Minimal,
            "chat" => AgentPreset::Chat,
            "plan" => AgentPreset::Plan,
            _ => AgentPreset::Standard,
        };
        let explicit_pres = req_pres
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("AGENT_TOOL_PRESENTATION").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
            .map(|s| s.to_ascii_lowercase());
        let presentation = match explicit_pres.as_deref() {
            Some("native") => Presentation::Native,
            Some("ptc") => Presentation::Ptc,
            Some("both") => Presentation::Both,
            _ if preset == AgentPreset::Ptc => Presentation::Ptc,
            _ => Presentation::Native,
        };
        // minimal 是原生单终端工具面，强制 native；chat 不下发工具。
        let presentation = if preset == AgentPreset::Minimal { Presentation::Native } else { presentation };
        Self { preset, presentation }
    }

    pub fn no_tools(&self) -> bool {
        self.preset == AgentPreset::Chat
    }

    pub fn plan_read_only(&self) -> bool {
        self.preset == AgentPreset::Plan
    }

    /// 常驻「项目开发口径」注入（**与 `prompt_section()` 分开**，这是有意的）：
    ///
    /// `prompt_section()` 对 standard+native 必须返回 `None`——那条是「默认提示词逐字节
    /// 不变」的契约（见 `default_standard_is_unchanged`），把口径塞进去等于打破它。
    /// 但用户**在标准模式做项目**时恰恰拿不到 project-dev 的思想：plan 模式内置了模式判定
    /// 与 P/Q/I，standard/ptc/both 没有，只剩「skills 目录里有一条描述被模型偶然 load」。
    /// 这条缺口就是本函数要补的。
    ///
    /// 覆盖面：standard / ptc / both（presentation 三相）与 minimal（原生单终端，可带）。
    /// **chat 不给**（无工具，load_skill 不存在，写了是假承诺）；**plan 不给**（PLAN_PROMPT
    /// 已内置模式判定 + P/Q/I，再注一段是重复烧 token）。
    pub fn project_dev_hint(&self) -> Option<&'static str> {
        match self.preset {
            AgentPreset::Chat | AgentPreset::Plan => None,
            _ => Some(PROJECT_DEV_HINT),
        }
    }

    pub fn prompt_section(&self) -> Option<String> {
        if self.preset == AgentPreset::Standard && self.presentation == Presentation::Native {
            return None; // 默认行为与既有提示词逐字节一致
        }
        let sec = match self.preset {
            AgentPreset::Chat => {
                "### 模式：纯对话（chat）\n当前处于纯对话模式，不提供任何工具。请基于已有上下文与用户输入直接回答，不要声称自己执行了文件、命令或检索操作。".to_string()
            }
            AgentPreset::Minimal => {
                "### 模式：极简终端（minimal）\n当前只提供 `bash` 一个工具。读写、搜索、运行等所有操作都通过 bash 完成。\n注意：每次 bash 调用都是独立的新 shell（不保留上一条 cd），路径请用绝对路径或用 `cd \"目录\" && ...` 串联在一条命令内。".to_string()
            }
            AgentPreset::Plan => PLAN_PROMPT.to_string(),
            _ => match self.presentation {
                Presentation::Native => return None,
                Presentation::Both => PTC_BOTH_PROMPT.to_string(),
                Presentation::Ptc => PTC_ONLY_PROMPT.to_string(),
            },
        };
        Some(format!("\n\n{sec}"))
    }

    /// 调整下发工具目录，返回 `run_code` 内部可调用工具表（按名字排序）。
    pub fn shape_catalog(&self, tools: &mut Vec<ToolSpec>, visible: &mut Vec<ToolSpec>) -> Vec<ToolSpec> {
        if self.preset == AgentPreset::Minimal {
            tools.retain(|t| t.name == "bash");
            visible.retain(|t| t.name == "bash");
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            visible.sort_by(|a, b| a.name.cmp(&b.name));
            return Vec::new();
        }
        if self.preset == AgentPreset::Chat {
            visible.clear();
            return Vec::new();
        }

        if self.preset == AgentPreset::Plan {
            let spec = exit_plan_mode_spec();
            if !tools.iter().any(|t| t.name == spec.name) {
                tools.push(spec.clone());
            }
            if !visible.iter().any(|t| t.name == spec.name) {
                visible.push(spec);
            }
        }

        if self.presentation == Presentation::Native {
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            visible.sort_by(|a, b| a.name.cmp(&b.name));
            return Vec::new();
        }

        let mut inner: Vec<ToolSpec> = tools
            .iter()
            .filter(|t| t.deferred != Some(true) && is_inner_callable(&t.name))
            .filter(|t| !self.plan_read_only() || plan_allows_tool(&t.name))
            .cloned()
            .collect();
        inner.sort_by(|a, b| a.name.cmp(&b.name));

        if self.presentation != Presentation::Native {
            let spec = run_code_spec(&build_sdk(&inner));
            if !tools.iter().any(|t| t.name == RESERVED_RUN_CODE) {
                tools.push(spec.clone());
            }
            if self.presentation == Presentation::Ptc {
                visible.retain(|t| {
                    t.name == RESERVED_RUN_CODE
                        || t.name == RESERVED_ASK_USER
                        || t.name == RESERVED_EXIT_PLAN_MODE
                });
            }
            if !visible.iter().any(|t| t.name == RESERVED_RUN_CODE) {
                visible.push(spec);
            }
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        visible.sort_by(|a, b| a.name.cmp(&b.name));
        inner
    }
}

pub(super) struct PresetRuntime {
    pub plan: PresetPlan,
    pub inner_map: Arc<HashMap<String, ToolSpec>>,
    /// 纯 PTC 模式下被隐藏的底层工具名：模型若绕过清单直接调这些名字，执行闸引导回 run_code。
    pub pure_ptc_hidden: std::collections::HashSet<String>,
    /// 请求级 `tools_allow` 覆盖后的有效白名单（None = 不设限），保证闸⑤与工具清单过滤同口径。
    pub tools_allow: Option<Vec<String>>,
    /// 本轮是别的 agent 派来的活（`ChatReq.from_dispatch`）：执行闸禁用 dispatch_agent。
    /// 与清单收窄（chat.rs 摘掉同名 spec）配对——只挡清单等于白名单是装饰，历史里的
    /// 工具名 / deferred 报名仍可能把它调回来（同闸⑤的既有教训）。
    pub from_dispatch: bool,
}

impl PresetRuntime {
    pub fn new(plan: PresetPlan, inner: Vec<ToolSpec>, tools: &[ToolSpec], visible: &[ToolSpec], tools_allow: Option<Vec<String>>) -> Self {
        let inner_map = Arc::new(inner.into_iter().map(|t| (t.name.clone(), t)).collect());
        let mut pure_ptc_hidden = std::collections::HashSet::new();
        if plan.presentation == Presentation::Ptc {
            for t in tools {
                if !visible.iter().any(|v| v.name == t.name) {
                    pure_ptc_hidden.insert(t.name.clone());
                }
            }
        }
        Self { plan, inner_map, pure_ptc_hidden, tools_allow, from_dispatch: false }
    }

    pub fn plan_read_only(&self) -> bool {
        self.plan.plan_read_only()
    }
}

/// `run_code` 与 `exit_plan_mode` 属于预设元工具：外层 `tools_allow` 是底层执行工具白名单，
/// 不对它们重复卡名单（`run_code` 内部每个工具仍会独立过 `tools_allow` 与只读闸）。
pub(super) fn is_meta_transport_tool(name: &str) -> bool {
    matches!(name, RESERVED_RUN_CODE | RESERVED_EXIT_PLAN_MODE)
}

fn is_reserved_non_ptc(name: &str) -> bool {
    matches!(
        name,
        RESERVED_TASK
            | RESERVED_CALL_AGENT
            | RESERVED_DISPATCH_AGENT
            | RESERVED_LOAD_SKILL
            | RESERVED_SKILL_INSTALL
            | RESERVED_LOAD_TOOLS
            | RESERVED_ASK_USER
            | RESERVED_RUN_CODE
            | RESERVED_EXIT_PLAN_MODE
    )
}

fn is_inner_callable(name: &str) -> bool {
    !is_reserved_non_ptc(name)
}

/// 计划模式只读准入表（白名单制，未知/新工具默认拒绝，fail-closed）。
pub(super) fn plan_allows_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_dir"
            | "grep"
            | "symbols_search"
            | "web_search"
            | "web_read"
            | RESERVED_ASK_USER
            | RESERVED_LOAD_SKILL
            | RESERVED_LOAD_TOOLS
            | RESERVED_RUN_CODE
            | RESERVED_EXIT_PLAN_MODE
    )
}

fn exit_plan_mode_spec() -> ToolSpec {
    ToolSpec {
        name: RESERVED_EXIT_PLAN_MODE.into(),
        description: "提交最终实施计划并结束本轮（仅计划模式可用）。作为本轮唯一且最后一个工具调用，传入完整 Markdown 计划；提交后向用户展示计划并等待确认，不要在调用前后附带其它工具。".into(),
        parameters: json!({
            "type": "object",
            "required": ["plan"],
            "properties": {
                "plan": {"type": "string", "description": "完整 Markdown 计划（以 # 标题开头，含目标、改动分组、接口/数据流变化、边界与测试验收）"}
            }
        }),
        obs: None,
        deferred: None,
    }
}

fn run_code_spec(sdk: &str) -> ToolSpec {
    ToolSpec {
        name: RESERVED_RUN_CODE.into(),
        description: format!(
            "运行一段 TypeScript/JavaScript 程序（async 函数体，支持顶层 await / return）批量调用宿主工具。\n\
             通过 `tools.<name>(args)` 异步调用工具（返回 Promise）：resolve 值为该工具的 `result` 字段（注意 `read_file` 的 `result` 是带行号字符串、bash 的输出在 `.output`，严格按下方 SDK 的 Promise 返回类型取值，不要臆造 `.content` 等字段）；\n\
             若工具返回 `ok:false` 则抛出 Error（message 为错误信息，可用 try/catch 捕获处理）。\n\
             并行调用用 `await Promise.all([...])`。`console.log` 输出收集到结果的 `logs`；`return` 的值放入 `result.value` 返回给你。\n\
             规则：① 把循环、过滤、聚合、多步依赖留在代码里完成，只 return 最终需要的小结果（避免把大段原始文件/日志全量 return 回上下文）；\n\
             ② 程序运行在全新隔离 Node 进程，跨 run_code 调用不保留变量状态；不要读取/打印 process.env 或访问网络泄露信息。\n\
             可调用的底层工具签名（SDK）：\n{sdk}"
        ),
        parameters: json!({
            "type": "object",
            "required": ["program"],
            "properties": {
                "program": {"type": "string", "description": "async 函数体源码（JS/TS 可擦除语法外的纯 JS 最稳），如 `const r = await tools.read_file({path:'a.txt'}); return r.content;`"},
                "timeout_ms": {"type": "integer", "minimum": 1000, "maximum": 180000, "description": "整体执行超时毫秒数（默认 60000，上限 180000）"}
            }
        }),
        obs: None,
        deferred: None,
    }
}

fn ts_type(s: &Value, depth: usize) -> String {
    if depth > 3 {
        return "any".into();
    }
    if let Some(arr) = s.get("enum").and_then(Value::as_array) {
        let parts: Vec<String> = arr
            .iter()
            .map(|v| match v {
                Value::String(x) => format!("\"{x}\""),
                other => other.to_string(),
            })
            .collect();
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    match s.get("type").and_then(Value::as_str) {
        Some("string") => "string".into(),
        Some("integer") | Some("number") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("array") => {
            let inner = s.get("items").map(|i| ts_type(i, depth + 1)).unwrap_or_else(|| "any".into());
            format!("Array<{inner}>")
        }
        Some("object") => {
            let props = s.get("properties").and_then(Value::as_object);
            let req: Vec<&str> = s
                .get("required")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            match props {
                Some(p) if !p.is_empty() => {
                    let mut keys: Vec<&String> = p.keys().collect();
                    keys.sort();
                    let mut fields: Vec<String> = Vec::new();
                    for k in keys {
                        let opt = if req.contains(&k.as_str()) { "" } else { "?" };
                        let ty = ts_type(&p[k], depth + 1);
                        fields.push(format!("{k}{opt}: {ty}"));
                    }
                    format!("{{ {} }}", fields.join("; "))
                }
                _ => "Record<string, any>".into(),
            }
        }
        _ => "any".into(),
    }
}

fn inner_result_ts_type(name: &str) -> &'static str {
    match name {
        "read_file" | "list_dir" => "string",
        "bash" => "{ exit_code: number | null; output: string; timeout: boolean }",
        _ => "any",
    }
}

fn build_sdk(specs: &[ToolSpec]) -> String {
    let mut out = String::new();
    for sp in specs {
        let desc = sp.description.lines().next().unwrap_or("").trim();
        let short: String = desc.chars().take(140).collect();
        let params = if sp.parameters.get("properties").is_some() {
            ts_type(&sp.parameters, 0)
        } else {
            "Record<string, any>".into()
        };
        let ret = inner_result_ts_type(&sp.name);
        let ret_note = if sp.name == "read_file" {
            r#"（resolve 的是带行号文本如 "     1\t正文"，无 .content；取纯文本必须去掉行号：s.replace(/^\s*\d+\t/gm, '')，不要直接 parseInt 行首）"#
        } else if sp.name == "bash" {
            "（标准输出在 .output 字段，不是 .stdout）"
        } else {
            ""
        };
        out.push_str(&format!("- `tools.{name}(args: {params}): Promise<{ret}>`{ret_note} — {short}\n", name = sp.name));
    }
    out
}

/// 常驻「项目开发口径」最小注入（project-dev 内置化）——见 `PresetPlan::project_dev_hint`。
///
/// 为什么 3–8 行而不是把 SKILL.md 抄进来：这段每轮随 system 重发，长文本是纯 token 开销
/// （还把前缀缓存撑大）；**判据与去处**写清楚就够了，细则由模型自己 `load_skill` 取。
///
/// 为什么必须常驻而不是靠 `Available skills` 那一行描述：实测缺口正是「用户选标准模式做
/// 项目时，模型只在技能列表里看到一条 description，偶然才 load」——plan 模式内置了模式判定
/// 与 P/Q/I，standard/ptc/both 没有，同一个方法论在两档下是两种待遇。
const PROJECT_DEV_HINT: &str = "### 项目开发口径（常驻，不用等用户提醒）\n\
- **判据（L 档）**：要动的对象 ≥2 个模块，或要跨文件定契约，或这是新项目 / 逆向解读 / 重构方案，\
或用户说「做产品 / 做项目 / 帮我设计一下」——**动手之前**先 load_skill `project-dev`，按它的\
模式判定（正向从零 / 逆向解读 / 迭代优化）与业务对齐 DA1–DA4（需求书 · 数据词典 · 节点接口表 · \
工作流图）走；没对齐就先出方案，不要直接写代码。\n\
- **M 档不强制 load**：一个模块里改几个文件、验收一句话说得清 —— 读→改→验即可；只有发现\
模块边界被跨过（共享构建目录、契约被破坏、用户要方案）才升级去 load。\n\
- **收敛按 P/Q/I 三口径**：测试没全绿不得宣称完成；口径由用户拍板，不由你自编。\n";

const PLAN_PROMPT: &str = "### 模式：计划模式（plan）\n你现在处于计划模式。你的任务是先勘察、后给出可直接实施的计划，**不要执行修改**。\n\
- 执行闸已强制只读：`write_file`、`edit_file`、`bash`、`todo` 等任何修改型/执行型工具都会被拒绝，只能使用只读工具（`read_file`、`list_dir`、`grep`、`symbols_search`、`web_search`、`web_read`）和 `exit_plan_mode`。\n\
- 先探索再写计划：用只读工具核实代码位置与现状，不要凭猜测写路径；能自己查到的事实不要反问用户，`ask_user` 只用于用户才能拍板的选择或重大歧义。\n\
- 不要用 `todo` 记录计划本身。\n\
- 开干之前先判定工作模式（三选一，并说明本任务为什么是这一种）：**从零开发**（正向，从零生成）／**逆向阅读**（从现有源码还原设计）／**迭代优化**（存量项目按方案迭代）；不明确时用 `ask_user` 反问用户，不要自己猜。\n\
- 模式判定的结论作为计划开头一节给出：选中的是哪种模式，以及本任务为什么判成这一种（判据写事实，不写口号）。\n\
- 计划必须写进 `PLAN.md`（随代码走的演进轨迹，文件放在被改动的模块目录内），按轮次迭代——不是只在对话里说一遍。\n\
- 迭代按轮次推进：Phase 1 更新 PLAN（目标/方案）→ Phase 2 代码 → Phase 3 测试 + 保留/回退决策 → PLAN 追加本轮迭代记录；评估过但不做的方案记入 PLAN「已评估不做」，避免重复尝试。\n\
- 每轮收尾按 P/Q/I 三闸给出验收（口径沿用 project-dev 技能原文）：**P 前置**=环境/依赖/基线就绪；**Q 后置**=功能正确、指标达标；**I 不变量**=既有测试不回归、接口兼容、无泄漏/死锁/越界。\n\
- P❌ 阻断，先修前置再进验证；Q❌ 或 I❌ 一律回退；三闸全 ✅ 才保留（commit/交付）。\n\
- 提交计划时（`exit_plan_mode`）计划正文需含：模式判定结论、`PLAN.md` 路径、首轮迭代目标与 P/Q/I 验收标准。\n\
- 计划必须决策完备：目标与验收标准、按子系统分组的改动点、公开 API/数据结构/数据流变化、边界与失败处理、测试与验收方法、关键假设；简洁但足以让另一个工程师不再做设计决策即可实施。\n\
- 准备好后调用 `exit_plan_mode(plan=...)`，**必须作为本轮唯一且最后一个工具调用**，参数以 `# ` 标题开头。不要把最终计划直接作为普通文本回复；提交后本轮结束，等待用户确认后再实施。";

const PTC_ONLY_PROMPT: &str = "### 模式：程序化工具调用（PTC）\n当前工具呈现为 PTC 模式：**文件/命令/搜索等底层工具只能通过 `run_code` 调用**（它们不会以独立函数列出，绕过直接调用会被拒绝）；`ask_user` 等保留工具可直接调用。\n\
- 在 `run_code` 的 `program` 里直接写语句并用顶层 `return` 返回结果（不要把整段包成未调用的 `async function main(){...}`），例如 `const rs = await Promise.all(['a.txt','b.txt'].map(p => tools.read_file({path:p}))); return rs.join('\\n');`。\n\
- 把循环遍历、批量读取后的筛选/聚合、多步管道放在一次程序里完成；相互独立的调用用 `await Promise.all([...])` 并发，减少等待。\n\
- 只把模型真正需要看的小结果 `return`（例如汇总后的字段、匹配行、统计值），大段中间数据留在程序变量里处理。\n\
- 出错抛异常：可用 try/catch 对单个失败做降级；`console.log` 仅作简短调试输出，会放进 `logs` 返回。";

const PTC_BOTH_PROMPT: &str = "### 工具呈现：同时提供原生工具与 `run_code`（both）\n除了直接调用原生工具，你还可以用 `run_code` 在一段程序里通过 `tools.<name>(args)` 批量、循环或并发调用底层工具（SDK 见 `run_code` 描述）。当任务涉及「读很多文件再筛选」「循环处理一批条目」「多步中间结果很大但结论很小」时优先用 `run_code`，只把精简结论 return 出来以节省上下文；单步精确读写直接调原生工具更直观。";

// ══════════════════════════════════════════════════════════════════════════
// PTC Node 子进程运行时：stdio JSON-lines 双向桥（程序经 stdin 下发，不经命令行参数）
// ══════════════════════════════════════════════════════════════════════════

const PTC_RUNNER_JS: &str = r#"'use strict';
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const pending = new Map();
let nextId = 1;
const logs = [];
let logChars = 0;
let calls = 0;
const MAX_LOG_CHARS = 16000;
const fakeConsole = {};
for (const k of ['log', 'info', 'warn', 'error', 'debug']) {
  fakeConsole[k] = (...args) => {
    if (logChars >= MAX_LOG_CHARS) return;
    const s = args.map(a => {
      if (typeof a === 'string') return a;
      try { return JSON.stringify(a); } catch (_) { return String(a); }
    }).join(' ');
    logs.push(s);
    logChars += s.length;
  };
}
function cleanVal(v, depth) {
  if (typeof v === 'number' && !Number.isFinite(v)) return String(v);
  if (v === undefined) return null;
  if (depth > 8) return String(v);
  if (Array.isArray(v)) return v.map(x => cleanVal(x, depth + 1));
  if (v && typeof v === 'object') {
    const o = {};
    for (const k of Object.keys(v)) o[k] = cleanVal(v[k], depth + 1);
    return o;
  }
  return v;
}
function normalizeProgram(raw) {
  let src = String(raw || '').trim();
  src = src.replace(/^```(?:ts|typescript|js|javascript)?\s*/i, '').replace(/\s*```$/, '').trim();
  // 常见容错：模型写了 async function main() {...} 却忘了调用 -> 调用一次并 return 其结果（绝不重复执行）
  const decl = src.match(/^(?:async\s+)?function\s+([A-Za-z_$][\w$]*)\s*\(/);
  if (decl) {
    const fnName = decl[1];
    // 末尾已是 return await main(...) / return main(...) -> 保持原样
    const retCall = new RegExp('return\\s+(?:await\\s+)?' + fnName + '\\s*\\([^)]*\\)\\s*;?\\s*$');
    if (retCall.test(src)) return src;
    // 末尾是裸调用 main(...) -> 改写为 return await main(...)
    const bareCall = new RegExp('(?:^|\\n)([ \\t]*)' + fnName + '\\s*\\(([^)]*)\\)\\s*;?\\s*$');
    if (bareCall.test(src)) return src.replace(bareCall, '\nreturn await ' + fnName + '($2);');
    return src + '\n;return await ' + fnName + '();';
  }
  // 裸箭头函数块未调用：async () => { ... } 或 () => { ... }
  if (/^(?:async\s*\(|\(\s*\)\s*=>)/.test(src) && /=>\s*\{[\s\S]*\}\s*;?$/.test(src)) {
    return 'return await (' + src.replace(/;\s*$/, '') + ')();';
  }
  if (/^(?:async\s+)?function\s*\([^)]*\)\s*\{[\s\S]*\}\s*;?$/.test(src)) {
    return 'return await (' + src.replace(/;\s*$/, '') + ')();';
  }
  return src;
}
function badRequire() {
  throw new Error('PTC 程序内不可用 require()：请用 tools.read_file / tools.list_dir / tools.bash 等工具访问文件与执行命令');
}
function send(obj) {
  return new Promise((resolve) => process.stdout.write(JSON.stringify(cleanVal(obj, 0)) + '\n', resolve));
}
function rpc(tool, args) {
  const id = nextId++;
  calls++;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    process.stdout.write(JSON.stringify({ type: 'call', id, tool, args: args === undefined ? {} : args }) + '\n');
  });
}
const tools = new Proxy(Object.create(null), {
  get(_t, prop) {
    if (typeof prop !== 'string' || prop === 'then' || prop === 'toJSON' || prop === 'constructor') return undefined;
    return (args) => rpc(prop, args);
  },
  has(_t, prop) { return typeof prop === 'string' && prop !== 'then'; },
  ownKeys() { return []; },
});
let started = false;
rl.on('line', (line) => {
  let msg;
  try { msg = JSON.parse(line); } catch (_) { return; }
  if (!started) {
    if (!msg || msg.type !== 'start') return;
    started = true;
    try {
      const AsyncFn = Object.getPrototypeOf(async function () {}).constructor;
      const fn = new AsyncFn('tools', 'console', 'require', normalizeProgram(msg.program));
      fn(tools, fakeConsole, badRequire).then((value) => {
        send({ type: 'done', value: value === undefined ? null : value, logs, calls }).then(() => process.exit(0));
      }).catch((err) => {
        send({ type: 'error', message: String((err && (err.stack || err.message)) || err), logs, calls }).then(() => process.exit(1));
      });
    } catch (err) {
      send({ type: 'error', message: String(err && (err.stack || err.message) || err), logs, calls }).then(() => process.exit(1));
    }
    return;
  }
  if (msg && msg.id !== undefined) {
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    if (msg.ok) {
      p.resolve(msg.value);
    } else {
      const em = msg.error;
      p.reject(new Error(typeof em === 'string' ? em : (em && em.message) ? String(em.message) : JSON.stringify(em)));
    }
  }
});
process.stdin.on('end', () => process.exit(0));
process.stdin.on('close', () => process.exit(0));
"#;

async fn kill_child_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(target_os = "windows")]
    if let Some(p) = pid {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &p.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = child.kill().await;
}

fn clean_workspace_cwd() -> std::path::PathBuf {
    let raw = std::env::var("WORKSPACE_ROOT").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| ".".into())
    });
    std::path::PathBuf::from(raw.strip_prefix(r"\\?\").unwrap_or(&raw))
}

fn scrubbed_env() -> Vec<(String, String)> {
    const KEYS: &[&str] = &[
        "PATH", "PATHEXT", "COMSPEC", "SystemRoot", "windir", "TEMP", "TMP", "TMPDIR",
        "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "HOME", "OS", "LANG",
        "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE",
    ];
    KEYS.iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_string(), v)))
        .collect()
}

fn join_logs(v: Option<&Value>) -> String {
    let mut s = String::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr {
            let line = item.as_str().map(str::to_string).unwrap_or_else(|| item.to_string());
            if s.chars().count() >= 12_000 {
                s.push_str("\n…[logs truncated]");
                break;
            }
            s.push_str(&line);
            s.push('\n');
        }
    }
    s
}

/// 在独立 Node 子进程执行 PTC 程序。`bridge(tool, args)` 返回 Ok(工具结果值) 或 Err(错误对象)。
/// 泛型 bridge 借用外部引用即可（不跨 tokio::spawn 派生任务，未来在单任务内 select 驱动）。
pub(super) async fn run_ptc_process<F, Fut>(program: &str, timeout_ms: u64, bridge: F) -> Value
where
    F: Fn(String, Value) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = std::result::Result<Value, Value>> + Send,
{
    let started_at = Instant::now();
    let runner_path = std::env::temp_dir().join("rsi-ptc-runner-v1.cjs");
    let need_write = std::fs::read_to_string(&runner_path).map(|s| s != PTC_RUNNER_JS).unwrap_or(true);
    if need_write {
        if let Err(e) = std::fs::write(&runner_path, PTC_RUNNER_JS) {
            return json!({"ok": false, "error": {"code": "PTC_RUNTIME_ERROR", "message": format!("写入 PTC runner 失败: {e}")}});
        }
    }

    let node_bin = std::env::var("NODE_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "node".into());

    let mut cmd = tokio::process::Command::new(&node_bin);
    cmd.arg("--max-old-space-size=128")
        .arg(&runner_path)
        .current_dir(clean_workspace_cwd())
        .env_clear()
        .envs(scrubbed_env())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({"ok": false, "error": {"code": "PTC_NO_NODE", "message": format!("无法启动 Node 运行时（{node_bin}）：{e}。PTC 模式需要本机安装 Node.js。")}});
        }
    };
    let pid = child.id();

    // 持续排空 stderr 防管道写满阻塞，仅保留尾部 8KB 供异常诊断。
    let stderr_tail = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(err_pipe) = child.stderr.take() {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(err_pipe);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match tokio::io::AsyncBufReadExt::read_until(&mut reader, b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        let mut g = tail.lock().unwrap();
                        g.push_str(&line);
                        if g.len() > 8000 {
                            let cut = g.len() - 8000;
                            let cut = (0..=cut).rev().find(|i| g.is_char_boundary(*i)).unwrap_or(cut);
                            g.drain(..cut);
                        }
                    }
                }
            }
        });
    }

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut lines = BufReader::new(stdout).lines();

    let start_line = format!("{}\n", json!({"type": "start", "program": program}));
    if stdin.write_all(start_line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
        kill_child_tree(&mut child, pid).await;
        return json!({"ok": false, "error": {"code": "PTC_RUNTIME_ERROR", "message": "向 PTC 子进程写入程序失败（子进程提前退出）"}});
    }

    let timeout_ms = timeout_ms.clamp(1_000, 180_000);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    type InflightOut = (Value, std::result::Result<Value, Value>);
    let mut inflight: futures::stream::FuturesUnordered<futures::future::BoxFuture<'_, InflightOut>> =
        futures::stream::FuturesUnordered::new();

    let done_result: Value = loop {
        tokio::select! {
            line_res = tokio::time::timeout_at(deadline, lines.next_line()) => {
                match line_res {
                    Err(_) => {
                        kill_child_tree(&mut child, pid).await;
                        return json!({"ok": false, "error": {"code": "PTC_TIMEOUT", "message": format!("run_code 超过 {timeout_ms}ms 未结束，已终止执行环境。请缩小单次任务规模或分批执行。")}});
                    }
                    Ok(Ok(Some(line))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                        match v.get("type").and_then(Value::as_str).unwrap_or("") {
                            "call" => {
                                let id = v.get("id").cloned().unwrap_or(Value::Null);
                                let tool = v.get("tool").and_then(Value::as_str).unwrap_or("").to_string();
                                let args = v.get("args").cloned().unwrap_or_else(|| json!({}));
                                if inflight.len() < 64 {
                                    inflight.push(async {
                                        let r = bridge(tool, args).await;
                                        (id, r)
                                    }.boxed());
                                } else {
                                    let msg = format!("{}\n", json!({"id": id, "ok": false, "error": {"code": "PTC_BUSY", "message": "并发工具回调过多（>64），请减小 Promise.all 批量"}}));
                                    let _ = stdin.write_all(msg.as_bytes()).await;
                                    let _ = stdin.flush().await;
                                }
                            }
                            "done" => {
                                let value = v.get("value").cloned().unwrap_or(Value::Null);
                                let logs = join_logs(v.get("logs"));
                                let calls = v.get("calls").and_then(Value::as_u64).unwrap_or(0);
                                let val = value.to_string();
                                let truncated = val.chars().count() > 400_000;
                                let value_out = if truncated {
                                    let head: String = val.chars().take(400_000).collect();
                                    Value::String(format!("{head}\n…[value too large, 400k chars cap]"))
                                } else {
                                    value
                                };
                                break json!({
                                    "ok": true,
                                    "result": {
                                        "value": value_out,
                                        "logs": logs,
                                        "tool_calls": calls,
                                        "ms": started_at.elapsed().as_millis() as u64,
                                    }
                                });
                            }
                            "error" => {
                                let msg = v.get("message").and_then(Value::as_str).unwrap_or("程序执行异常").to_string();
                                let logs = join_logs(v.get("logs"));
                                let calls = v.get("calls").and_then(Value::as_u64).unwrap_or(0);
                                let short_msg: String = msg.chars().take(4000).collect();
                                break json!({
                                    "ok": false,
                                    "error": {"code": "PTC_EXCEPTION", "message": short_msg},
                                    "logs": logs,
                                    "tool_calls": calls,
                                });
                            }
                            _ => {}
                        }
                    }
                    Ok(Ok(None)) => {
                        let status = child.wait().await.ok();
                        let err_text = stderr_tail.lock().map(|g| g.clone()).unwrap_or_default();
                        let msg = format!("PTC 子进程提前退出（status={:?}）{}，未完成程序。若代码中有未捕获的进程退出请移除。", status.and_then(|s| s.code()), if err_text.trim().is_empty() { String::new() } else { format!("：{}", err_text.chars().take(500).collect::<String>()) });
                        kill_child_tree(&mut child, pid).await;
                        break json!({"ok": false, "error": {"code": "PTC_EXIT", "message": msg}});
                    }
                    Ok(Err(e)) => {
                        kill_child_tree(&mut child, pid).await;
                        break json!({"ok": false, "error": {"code": "PTC_RUNTIME_ERROR", "message": format!("读取 PTC 输出失败: {e}")}});
                    }
                }
            }
            Some((id, outcome)) = inflight.next(), if !inflight.is_empty() => {
                let resp = match outcome {
                    Ok(val) => json!({"id": id, "ok": true, "value": val}),
                    Err(err) => json!({"id": id, "ok": false, "error": err}),
                };
                let line = format!("{}\n", resp);
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    // 子进程已断开，下一轮 next_line 会收到 EOF 或退出状态
                }
            }
        }
    };

    kill_child_tree(&mut child, pid).await;
    let _ = stdin.shutdown().await;
    done_result
}

impl AgentLoopPlugin {
    pub(super) async fn run_ptc_code(
        &self,
        src: &Envelope,
        session_id: &str,
        round: u32,
        tc: &ToolCall,
        rt: &PresetRuntime,
    ) -> Value {
        let program = tc.arguments.get("program").and_then(Value::as_str).unwrap_or("");
        if program.trim().is_empty() {
            return json!({"ok": false, "error": {"code": "K400", "field": "program", "message": "run_code 需要非空参数 program（JS async 函数体）"}});
        }
        let timeout_ms = tc.arguments.get("timeout_ms").and_then(Value::as_u64).unwrap_or(60_000).clamp(1_000, 180_000);
        let inner_map = rt.inner_map.clone();
        let plan_ro = rt.plan_read_only();
        let cfg = Arc::new(AgentLoopConfig::from_env(self.max_rounds));
        let seq = std::sync::atomic::AtomicUsize::new(0);
        let outer_id = tc.id.clone();

        run_ptc_process(program, timeout_ms, |tool_name: String, args: Value| {
            let inner_map = inner_map.clone();
            let cfg = cfg.clone();
            let seq = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let inner_id = format!("{outer_id}-c{seq}");
            async move {
                let Some(spec) = inner_map.get(&tool_name) else {
                    return Err(json!({"code": "PTC_TOOL_NOT_ALLOWED", "message": format!("工具 '{tool_name}' 不在当前模式 run_code 可调用工具范围内")}));
                };
                if plan_ro && !plan_allows_tool(&tool_name) {
                    return Err(json!({"code": "PLAN_MODE_READ_ONLY", "message": format!("计划模式只读：'{tool_name}' 在 run_code 内同样被禁用")}));
                }
                let gate_cfg = AgentLoopConfig::from_env(self.max_rounds);
                if !super::skills::tool_allowed(&gate_cfg, &tool_name) {
                    return Err(json!({"code": "K400", "message": format!("工具 '{tool_name}' 不在 AGENT_TOOLS_ALLOW 白名单内")}));
                }
                let inner_tc = ToolCall { id: inner_id, name: tool_name.clone(), arguments: args };
                self.act_begin(src, session_id, round, &inner_tc).await;
                let t0 = Instant::now();
                let mut result = match self
                    .call(
                        src,
                        CAP_TOOLS,
                        json!({"op": "call", "name": inner_tc.name, "args": inner_tc.arguments, "session_id": session_id}),
                        tools_deadline(),
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(e) => json!({"ok": false, "error": {"code": e.code(), "message": e.to_string()}}),
                };
                super::secrets::scrub_value(&mut result);
                let ms = t0.elapsed().as_millis() as u64;
                self.act_end(src, session_id, round, &inner_tc, &result, ms, &cfg, spec.obs.as_ref()).await;
                if result.get("ok") == Some(&json!(true)) {
                    if let Some(inner) = result.get("result") {
                        Ok(inner.clone())
                    } else {
                        Ok(result)
                    }
                } else {
                    Err(result.get("error").cloned().unwrap_or(result))
                }
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("desc of {name}"),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            obs: None,
            deferred: None,
        }
    }

    fn base_tools() -> Vec<ToolSpec> {
        vec![
            spec("write_file"), spec("read_file"), spec("grep"), spec("bash"), spec("edit_file"),
            ToolSpec { name: RESERVED_TASK.into(), description: "task".into(), parameters: json!({}), obs: None, deferred: None },
            ToolSpec { name: RESERVED_ASK_USER.into(), description: "ask".into(), parameters: json!({}), obs: None, deferred: None },
            ToolSpec { name: "mcp_x".into(), description: "mcp".into(), parameters: json!({}), obs: None, deferred: Some(true) },
        ]
    }

    #[test]
    fn default_standard_is_unchanged() {
        let p = PresetPlan::resolve(None, None);
        assert_eq!(p.preset, AgentPreset::Standard);
        assert_eq!(p.presentation, Presentation::Native);
        assert!(p.prompt_section().is_none());
        let mut t = base_tools();
        let mut v = t.clone();
        let inner = p.shape_catalog(&mut t, &mut v);
        assert_eq!(t.len(), base_tools().len());
        assert_eq!(v.len(), t.len());
        assert!(inner.is_empty());
    }

    #[test]
    fn ptc_presents_only_run_code_and_compact_sdk() {
        let p = PresetPlan::resolve(Some("ptc"), None);
        let mut t = base_tools();
        let mut v = t.clone();
        let inner = p.shape_catalog(&mut t, &mut v);
        assert!(v.iter().any(|s| s.name == RESERVED_RUN_CODE));
        assert!(!v.iter().any(|s| s.name == "read_file"), "native tools must not be in PTC visible");
        assert!(!inner.iter().any(|s| s.name == RESERVED_TASK || s.name == RESERVED_RUN_CODE || s.name == "mcp_x"));
        assert!(inner.windows(2).all(|w| w[0].name < w[1].name), "inner tools sorted");
        let rs = v.iter().find(|s| s.name == RESERVED_RUN_CODE).unwrap();
        assert!(rs.description.contains("tools.read_file("));
        assert!(rs.description.contains("tools.grep("));
    }

    #[test]
    fn both_keeps_native_and_adds_run_code() {
        let p = PresetPlan::resolve(Some("standard"), Some("both"));
        let mut t = base_tools();
        let mut v = t.clone();
        p.shape_catalog(&mut t, &mut v);
        assert!(v.iter().any(|s| s.name == RESERVED_RUN_CODE));
        assert!(v.iter().any(|s| s.name == "read_file"));
    }

    #[test]
    fn minimal_and_chat_catalogs() {
        let m = PresetPlan::resolve(Some("minimal"), None);
        let mut t = base_tools();
        let mut v = t.clone();
        m.shape_catalog(&mut t, &mut v);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "bash");

        let c = PresetPlan::resolve(Some("chat"), None);
        assert!(c.no_tools());
        c.shape_catalog(&mut t, &mut v);
        assert!(v.is_empty());
        assert!(c.prompt_section().unwrap().contains("纯对话"));
    }

    #[test]
    fn plan_blocks_mutation_tools_and_keeps_catalog_stable() {
        let p = PresetPlan::resolve(Some("plan"), None);
        assert!(p.plan_read_only());
        let mut t = base_tools();
        let mut v = t.clone();
        let n_before = v.len();
        p.shape_catalog(&mut t, &mut v);
        assert_eq!(v.len(), n_before + 1, "only exit_plan_mode added; catalog otherwise unchanged");
        assert!(plan_allows_tool("read_file"));
        assert!(plan_allows_tool(RESERVED_RUN_CODE));
        assert!(!plan_allows_tool("write_file"));
        assert!(!plan_allows_tool("bash"));
        assert!(!plan_allows_tool("todo"));
    }

    /// project-dev 内置化：常驻「项目开发口径」必须出现在**标准模式**的最终 system 里。
    ///
    /// 为什么这条值得钉住：缺口本身就是静默的——`prompt_section()` 对 standard+native 返回
    /// `None`（默认提示词逐字节不变的契约，见 `default_standard_is_unchanged`），于是「标准
    /// 模式做项目」拿不到 project-dev 思想，只剩技能列表里一行 description 等模型偶然 load。
    /// 两条契约必须同时成立，才算真的补上而不是互相拆台：
    ///   ① `prompt_section()` 仍为 None（不破逐字节契约）；
    ///   ② 口径段仍进 system（走独立出口 `project_dev_hint`）。
    #[test]
    fn project_dev_hint_reaches_standard_system_prompt() {
        // ① 默认档（standard + native）——默认提示词不得变，但口径段必须到
        let p = PresetPlan::resolve(None, None);
        assert_eq!(p.preset, AgentPreset::Standard);
        assert_eq!(p.presentation, Presentation::Native);
        assert!(
            p.prompt_section().is_none(),
            "standard+native 的 prompt_section 必须仍为 None（逐字节契约）"
        );
        let hint = p.project_dev_hint().expect("标准模式必须有 project-dev 常驻口径");
        // ② 最终 system 的拼装形态：chat.rs 是 `format!("{}{}", base, apx)` 后再
        //    `append_to_system("\n\n{dev}")`——这里按同一形态拼一遍，断言该段在里面。
        let system = format!("{}\n\n{}", DEFAULT_SYSTEM_PROMPT, hint);
        // 关键词四个都不能少：技能名、模式判定、业务对齐、P/Q/I 收敛口径
        for k in ["project-dev", "模式判定", "业务对齐", "P/Q/I"] {
            assert!(system.contains(k), "标准模式 system 缺少 {k}:\n{system}");
        }
        // 业务对齐必须点到 DA1–DA4 且不写死细则（细则归 load_skill，写这里纯烧 token）
        assert!(hint.contains("DA1–DA4"), "口径必须点到业务对齐 DA1–DA4:\n{hint}");
        assert!(hint.contains("load_skill"), "必须点明去哪儿取细则:\n{hint}");
        assert!(hint.contains("不用等用户提醒"), "必须写明不等用户提醒:\n{hint}");
        // M 档不强制 load——写清判据，否则每轮小改也去 load 技能，白烧 token
        assert!(hint.contains("M 档不强制"), "必须写清 M 档不强制 load 的判据:\n{hint}");
        // 3–8 行：上限约束，防有人把 SKILL.md 整段抄进来（每轮随 system 重发）
        let nl = hint.matches('\n').count();
        assert!(nl <= 8, "常驻口径不得超过 8 行，实际 {nl} 行:\n{hint}");

        // ③ 覆盖面：ptc / both / minimal 都要带；chat（无工具）与 plan（PLAN_PROMPT 已内置）
        //    不得重复注入——重复是纯 token 开销，且 chat 里 load_skill 根本不存在。
        for pres in ["ptc", "both"] {
            let q = PresetPlan::resolve(Some("standard"), Some(pres));
            assert!(q.project_dev_hint().is_some(), "presentation={pres} 必须带口径");
        }
        assert!(
            PresetPlan::resolve(Some("minimal"), None).project_dev_hint().is_some(),
            "minimal 可带（唯一工具 bash，仍能读技能）"
        );
        assert!(
            PresetPlan::resolve(Some("chat"), None).project_dev_hint().is_none(),
            "chat 不下发工具，写 load 承诺是假话"
        );
        assert!(
            PresetPlan::resolve(Some("plan"), None).project_dev_hint().is_none(),
            "plan 的 PLAN_PROMPT 已内置模式判定与 P/Q/I，不得重复注入"
        );

        // ④ 接线不是只写常量：chat.rs 必须真的调用这个出口（源码级，防「改了常量忘接上」）
        let chat_src = include_str!("chat.rs");
        assert!(
            chat_src.contains("project_dev_hint()"),
            "chat.rs 必须调用 project_dev_hint()，否则口径段进不了 system"
        );
    }

    #[test]
    fn plan_prompt_embeds_project_dev_mode_and_plan_md() {
        for k in ["从零开发", "逆向阅读", "迭代优化", "PLAN.md"] {
            assert!(PLAN_PROMPT.contains(k), "PLAN_PROMPT 缺少 {k}");
        }
        // 走 preset 出口也要能看到（防止常量改了但没接上 prompt_section）
        let p = PresetPlan::resolve(Some("plan"), None);
        let sec = p.prompt_section().unwrap();
        assert!(sec.contains("PLAN.md") && sec.contains("迭代优化"));
    }

    #[test]
    fn meta_transport_tools_bypass_outer_allowlist() {
        assert!(is_meta_transport_tool(RESERVED_RUN_CODE));
        assert!(is_meta_transport_tool(RESERVED_EXIT_PLAN_MODE));
        assert!(!is_meta_transport_tool("write_file"));
    }

    #[tokio::test]
    async fn ptc_real_node_runtime_bridge_concurrency_and_return() {
        if std::process::Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
            return; // 无 Node 环境跳过
        }
        let out = run_ptc_process(
            "const [a, b] = await Promise.all([tools.echo({v: 1}), tools.echo({v: 2})]); console.log('got', a.n, b.n); return { sum: a.n + b.n, inner: a.extra };",
            30_000,
            |tool, args| async move {
                if tool != "echo" {
                    return Err(json!({"message": "not allowed"}));
                }
                Ok(json!({"n": args["v"].as_i64().unwrap_or(0) * 10, "extra": {"k": "v"}}))
            },
        )
        .await;
        assert_eq!(out.get("ok").and_then(Value::as_bool), Some(true), "out={out}");
        assert_eq!(out["result"]["value"]["sum"], json!(30));
        assert_eq!(out["result"]["value"]["inner"]["k"], json!("v"));
        assert_eq!(out["result"]["tool_calls"], json!(2));
        assert!(out["result"]["logs"].as_str().unwrap_or("").contains("got 10 20"));
    }

    #[tokio::test]
    async fn ptc_real_node_catches_tool_error_and_reports_exceptions_and_timeout() {
        if std::process::Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
            return;
        }
        // try/catch 捕获工具错误继续
        let ok_out = run_ptc_process(
            "let recovered = false; try { await tools.bad({}); } catch (e) { recovered = e.message.length > 0; } return { recovered };",
            30_000,
            |_tool, _args| async move { Err(json!({"code": "K400", "message": "denied by test"})) },
        )
        .await;
        assert_eq!(ok_out["result"]["value"]["recovered"], json!(true), "out={ok_out}");

        // 容错形态：未调用的 async function main、Markdown 围栏、裸箭头函数表达式
        let wrapper_out = run_ptc_process(
            "```js\nasync function main() { const r = await tools.echo({}); return 6 * 7; }\n```",
            30_000,
            |_t, _a| async move { Ok(json!({})) },
        )
        .await;
        assert_eq!(wrapper_out["result"]["value"], json!(42), "out={wrapper_out}");
        let arrow_out = run_ptc_process("async () => { return 'arrow-ok'; }", 30_000, |_t, _a| async move { Ok(json!({})) }).await;
        assert_eq!(arrow_out["result"]["value"], json!("arrow-ok"), "out={arrow_out}");

        // main(); 裸调用在末尾只执行一次且拿到返回值（防二次执行）
        let once_out = run_ptc_process(
            "async function main() { const r = await tools.ping({}); return r.v; }\nmain();",
            30_000,
            |_t, _a| async move { Ok(json!({"v": 99})) },
        )
        .await;
        assert_eq!(once_out["result"]["value"], json!(99), "out={once_out}");
        assert_eq!(once_out["result"]["tool_calls"], json!(1), "main must run exactly once: {once_out}");

        // 未捕获异常 -> ok:false PTC_EXCEPTION
        let bad_out = run_ptc_process("throw new Error('boom-test');", 30_000, |_t, _a| async move { Ok(json!({})) }).await;
        assert_eq!(bad_out.get("ok"), Some(&json!(false)));
        assert!(bad_out["error"]["message"].as_str().unwrap_or("").contains("boom-test"), "out={bad_out}");

        // 死循环 -> 超时强制收敛并杀子进程
        let t0 = Instant::now();
        let to_out = run_ptc_process("while (true) {}", 1_200, |_t, _a| async move { Ok(json!({})) }).await;
        assert_eq!(to_out.get("ok"), Some(&json!(false)));
        assert_eq!(to_out["error"]["code"], json!("PTC_TIMEOUT"), "out={to_out}");
        assert!(t0.elapsed().as_secs() < 15);
    }
}
