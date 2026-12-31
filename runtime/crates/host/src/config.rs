//! 宿主配置：一律读环境变量（内核 Init 不传 config；子进程继承 env）。

use serde_json::{Map, Value};
use std::path::PathBuf;

/// 主机启动期 config 迁移：出厂收窄清单（与 config.example.json 的 agent 段逐项一致）。
/// 只补「键不存在或为 null」的存量升级用户；用户显式写过的任何值（含 [] 与 "-" 哨兵）不动。
pub(crate) const DEFAULT_TOOLS_ALLOW: &[&str] = &[
    "read_file", "list_dir", "grep", "bash", "web_search", "web_read", "todo",
    "task", "ask_user", "call_agent", "dispatch_agent", "load_skill", "load_tools",
];
pub(crate) const DEFAULT_BASH_ALLOW: &[&str] = &[
    "python scripts/board.py", "python scripts/profile.py", "python scripts/index.py",
    "python scripts/memory_consolidate.py", "curl -s http://127.0.0.1:8710/api/instances",
    "curl -s -X POST http://127.0.0.1:8710/api/instances",
];

/// 工作模式：dispatch = 调度台 + 任务 agent（原默认）；solo = 单 agent 直接干活（无调度层）。
pub const MODE_DISPATCH: &str = "dispatch";
pub const MODE_SOLO: &str = "solo";
/// 调度台人格的具名模板（assets/prompts/dispatch-chief.md 首行 `# name`）。
pub const DISPATCH_PROMPT: &str = "调度台（Dispatch Chief）";

/// solo 模式工具清单：完整干活工具，去掉 dispatch_agent（没有调度层可派）。
/// 与 dispatch 收窄清单相比：补回 write_file / edit_file / symbols_search，去掉 dispatch_agent。
pub const SOLO_TOOLS_ALLOW: &[&str] = &[
    "read_file", "write_file", "edit_file", "list_dir", "grep", "symbols_search",
    "bash", "web_search", "web_read", "todo", "task", "ask_user", "call_agent",
    "load_skill", "load_tools", "run_tests",
];

/// 模式预设：把 mode 展开为 prompt / tools_allow / bash_allow 三项。
/// solo 的 prompt/bash 都是 None（= 清掉 env：走内置默认提示词、bash 不设前缀白名单）。
#[derive(Debug, Clone, PartialEq)]
pub struct ModePreset {
    pub prompt: Option<&'static str>,
    pub tools_allow: &'static [&'static str],
    pub bash_allow: Option<&'static [&'static str]>,
}

pub fn normalize_mode(mode: &str) -> Option<&'static str> {
    match mode.trim().to_ascii_lowercase().as_str() {
        MODE_SOLO | "single" => Some(MODE_SOLO),
        MODE_DISPATCH => Some(MODE_DISPATCH),
        _ => None,
    }
}

pub fn mode_preset(mode: &str) -> Option<ModePreset> {
    match normalize_mode(mode)? {
        MODE_SOLO => Some(ModePreset {
            prompt: None,
            tools_allow: SOLO_TOOLS_ALLOW,
            bash_allow: None,
        }),
        _ => Some(ModePreset {
            prompt: Some(DISPATCH_PROMPT),
            tools_allow: DEFAULT_TOOLS_ALLOW,
            bash_allow: Some(DEFAULT_BASH_ALLOW),
        }),
    }
}

/// 0.3.2：当前生效模式（env 优先；缺失时按 PROMPT / tools_allow 推断，与设置面板回显同口径）。
pub fn current_mode() -> &'static str {
    match std::env::var("AGENT_MODE") {
        Ok(v) if !v.trim().is_empty() => normalize_mode(&v).unwrap_or(MODE_SOLO),
        _ => {
            let prompt_dispatch = std::env::var("PROMPT")
                .map(|p| p.trim() == DISPATCH_PROMPT)
                .unwrap_or(false);
            let has_dispatch = std::env::var("AGENT_TOOLS_ALLOW")
                .map(|v| v.split(',').any(|s| s.trim() == "dispatch_agent"))
                .unwrap_or(false);
            if prompt_dispatch || has_dispatch {
                MODE_DISPATCH
            } else {
                MODE_SOLO
            }
        }
    }
}

/// 从 agent 段推断当前模式：显式 mode 优先；老配置看 prompt / tools_allow 是否带调度特征，
/// 都没有就按 solo（= 改造前「无调度台」的单 agent 行为）。
pub fn mode_from_config(agent: &Value) -> &'static str {
    if let Some(m) = agent.get("mode").and_then(Value::as_str) {
        if let Some(n) = normalize_mode(m) {
            return n;
        }
    }
    let dispatch_prompt = agent
        .get("prompt")
        .and_then(Value::as_str)
        .map(|p| p.trim() == DISPATCH_PROMPT)
        .unwrap_or(false);
    let has_dispatch_tool = agent
        .get("tools_allow")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().any(|v| v.as_str() == Some("dispatch_agent")))
        .unwrap_or(false);
    if dispatch_prompt || has_dispatch_tool {
        MODE_DISPATCH
    } else {
        MODE_SOLO
    }
}

/// 把模式预设写到 env（热生效）：没有预设的键要**移除** env，否则 solo 会继续继承旧的
/// PROMPT / BASH_COMMAND_ALLOW（切换模式后行为不变 = 最隐蔽的 bug）。
pub fn apply_mode_env(mode: &str) -> Result<(), String> {
    let Some(p) = mode_preset(mode) else {
        return Err(format!("未知 mode: {mode}（可选 solo / dispatch）"));
    };
    let normalized = if p.prompt.is_some() { MODE_DISPATCH } else { MODE_SOLO };
    std::env::set_var("AGENT_MODE", normalized);
    match p.prompt {
        Some(s) => std::env::set_var("PROMPT", s),
        None => std::env::remove_var("PROMPT"),
    }
    std::env::set_var("AGENT_TOOLS_ALLOW", p.tools_allow.join(","));
    match p.bash_allow {
        Some(list) => std::env::set_var("BASH_COMMAND_ALLOW", list.join(",")),
        None => std::env::remove_var("BASH_COMMAND_ALLOW"),
    }
    Ok(())
}

/// 判定单个键是否需要补默认值：缺键或显式 null 才补，其余（含 [] / 字符串 "—"）一律不动。
fn allowlist_needs_seed(obj: &Map<String, Value>, key: &str) -> bool {
    matches!(obj.get(key), None | Some(Value::Null))
}

/// 纯函数：把缺失/为 null 的 `agent.tools_allow` / `agent.bash_allow` 补成出厂默认。
/// 返回 (新配置, 注入的 [(键名, 条数)])；无需注入时原样返回且注入列表为空。
///
/// 为什么必须是纯函数：真实迁移要改文件、写标记、打日志，无法直接做单测；把「该不该注入、
/// 注入什么」抽成纯函数后，四条语义（缺键 / 自定义 / 空数组 / 幂等）都能在无副作用的
/// 单测里逐条断言，而不必去动进程级 CONFIG_FILE env（那批测试已有 env_lock 争用）。
fn migrate_config_for_allowlists(cfg: &Value) -> (Value, Vec<(&'static str, usize)>) {
    let mut out = cfg.clone();
    let mut injected: Vec<(&'static str, usize)> = Vec::new();
    let explicit_solo = out
        .get("agent")
        .and_then(|a| a.get("mode"))
        .and_then(Value::as_str)
        .and_then(normalize_mode)
        == Some(MODE_SOLO);
    let Some(agent) = out.get_mut("agent").and_then(Value::as_object_mut) else {
        return (out, injected);
    };
    // solo 模式：缺 tools_allow 就补「干活工具集」；bash_allow 不补（= 不设限，不能补成调度台白名单）。
    let seed_sets: &[(&str, &[&str])] = if explicit_solo {
        &[("tools_allow", SOLO_TOOLS_ALLOW)]
    } else {
        &[("tools_allow", DEFAULT_TOOLS_ALLOW), ("bash_allow", DEFAULT_BASH_ALLOW)]
    };
    for (key, defaults) in seed_sets {
        if !allowlist_needs_seed(agent, key) {
            continue;
        }
        agent.insert(
            key.to_string(),
            Value::Array(defaults.iter().map(|s| Value::String((*s).to_string())).collect()),
        );
        injected.push((key, defaults.len()));
    }
    (out, injected)
}

/// 在指定路径上执行一次迁移：先备份 → 再写回 → 最后落标记文件（只用于日志去重）。
///
/// 判定始终以「键是否存在/为 null」为准，标记文件只决定要不要再打一次 info 日志：
/// 用户手删了键但标记还在，下次启动仍会重新注入（只是不重复刷日志）。
/// 返回值：(是否注入, 注入摘要)——写盘/备份失败只返回 Err 给调用方 warn，绝不 panic。
fn migrate_config_value_at(
    path: &std::path::Path,
    version: &str,
    cfg: &Value,
) -> anyhow::Result<(bool, Vec<(&'static str, usize)>)> {
    let (next, injected) = migrate_config_for_allowlists(cfg);
    if injected.is_empty() {
        return Ok((false, injected));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // 备份：config.json.bak-<版本>，已存在则加序号，绝不覆盖历史备份。
    let base = path.with_extension(format!("json.bak-{version}"));
    let mut backup = base.clone();
    for i in 1..=99 {
        if !backup.exists() {
            break;
        }
        let mut name = base.file_name().unwrap().to_os_string();
        name.push(format!("-{i}"));
        backup = base.with_file_name(name);
    }
    std::fs::copy(path, &backup)?;

    let tmp = path.with_extension("json.migrating");
    std::fs::write(&tmp, serde_json::to_string_pretty(&next)? + "\n")?;
    std::fs::rename(&tmp, path)?;
    Ok((true, injected))
}

/// 主机启动期入口：对 config_file() 指向的配置补出厂白名单。
/// 失败（文件不存在 / 损坏 / 只读）只 warn，不影响启动——配置坏了不能让 app 起不来。
pub fn migrate_config_file_for_allowlists(version: &str) {
    // v0.2.11：子实例不迁移，直接返回。
    //
    // 为什么缺键在子窗是正常、在主窗才是 bug：子窗 config 由 copy_config_without_persona
    // （instances.rs:186-204）刻意摘掉 tools_allow/bash_allow——人格与能力收窄都是 per-window
    // 的，子窗天生不带主窗那份 13+6 收窄清单，这样派出去的窗才能拿到全工具、真的干活。
    // 主窗缺键才是存量用户没升级到 0.2.10 的 bug，需要在这里注入出厂收窄白名单。
    // 不加这个 return 的后果：每个子窗启动时都被注入主窗的 13 项收窄，全部退化成「只派活
    // 不干活」的调度台，而且没有任何报错——比不修还糟。
    //
    // 判据只认 REACT_INSTANCE_NAME（instances.rs:364 spawn_self 显式下发，主窗没有）：
    // 不用「config 路径含 .instances」做判据，路径形态会变，env 才是契约。
    if std::env::var_os("REACT_INSTANCE_NAME").is_some() {
        return;
    }
    let path = config_file();
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => return, // 干净的新安装/无配置文件：交给既有 SeedConfig，不在这里造文件
    };
    let cfg: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("config 白名单迁移跳过（JSON 解析失败，不阻断启动）: {e}");
            return;
        }
    };
    match migrate_config_value_at(&path, version, &cfg) {
        Ok((false, _)) => {}
        Ok((true, injected)) => {
            let marker = path.parent().unwrap_or(std::path::Path::new("."))
                .join(".rsi")
                .join(format!("config-migrated-{version}"));
            let first_time = !marker.exists();
            if first_time {
                if let Some(dir) = marker.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&marker, b"ok\n");
            }
            if first_time {
                let summary: Vec<String> = injected
                    .iter()
                    .map(|(k, n)| format!("{k}={n}"))
                    .collect();
                tracing::info!(
                    "config 白名单迁移：已注入 {}（版本 {version}，原文件已备份）",
                    summary.join(", ")
                );
            }
        }
        Err(e) => tracing::warn!("config 白名单迁移失败（不阻断启动）: {e}"),
    }
}
/// F4：进程级 env 互斥锁——凡是读改 `std::env` 的测试都必须先拿这把锁。
///
/// 为什么必须有：`cargo test` 默认多线程，而 `std::env` 是**整个进程共享**的。
/// 三个测试（`config::config_agent_section_applies_to_env`、
/// `config::config_media_section_applies_to_env`、`api::config::agent_config_applies_to_env_and_validates_numbers`）
/// 各自「保存 → 改 → 断言 → 还原」同一批键（MAX_ROUNDS / CONFIG_FILE / …），
/// 只要两条并发，A 的还原就会踩掉 B 刚设的值——测试随即随机失败，且失败信息
/// 指向断言处，看起来像逻辑错误。以前靠 `--test-threads=1` 规避，那是**用跑法
/// 掩盖缺陷**：CI 或 IDE 单点运行一次就复现。
///
/// 这把锁把「隐式的跑法要求」变成「显式的代码约束」：谁改 env 谁先 `env_lock()`。
/// 只在本 crate 的测试内使用，不进生产路径。
#[cfg(test)]
pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    use std::sync::{Mutex, OnceLock};
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let m = LOCK.get_or_init(|| Mutex::new(()));
    // 某条测试 panic 后锁会被投毒；这里恢复而不是让后续测试全部连锁失败
    // ——env 类测试的失败信息本来就够定位，不需要再用投毒放大成雪崩。
    m.lock().unwrap_or_else(|e| e.into_inner())
}


/// bash 沙箱策略解析结果（BASH_SANDBOX，05 §2.1 宿主层 fail-closed）。
#[derive(Debug, Clone, PartialEq)]
pub enum BashSandbox {
    /// 走 sandbox-run 助手（受限令牌，fail-closed）
    Sandboxed { helper: PathBuf },
    /// 显式 BASH_SANDBOX=off：无沙箱直跑（诚实声明）
    ExplicitOff,
    /// fail-closed：bash 移出 TOOLS_ENABLED，拒绝执行
    Denied(String),
}

/// 解析 BASH_SANDBOX 策略。`helper` 为宿主进程旁的 sandbox-run 候选路径。
/// fail-closed 铁律：默认要求沙箱可用；助手缺失/取值非法一律 Denied，绝不静默降级为无沙箱直跑。
pub fn resolve_bash_sandbox(mode: &str, helper: Option<PathBuf>) -> BashSandbox {
    match mode.trim().to_ascii_lowercase().as_str() {
        "off" => BashSandbox::ExplicitOff,
        "on" | "" => match helper {
            Some(h) => BashSandbox::Sandboxed { helper: h },
            None => BashSandbox::Denied("sandbox-run 助手未找到（应与宿主二进制同目录）".into()),
        },
        other => BashSandbox::Denied(format!("BASH_SANDBOX={other} 非法（合法值: on, off）")),
    }
}

#[derive(Debug, Clone)]
pub struct HostConfig {
    /// mock | openai | anthropic | ollama
    pub llm_provider: String,
    pub llm_model: String,
    /// openai 兼容端点（openai provider 用；可指 DeepSeek 等）
    pub llm_base_url: String,
    pub ollama_host: String,
    /// ollama 传输通道：native（/api/chat，缺省）| v1（OpenAI 兼容层回退）
    pub ollama_endpoint: String,
    pub max_rounds: usize,
    /// 内核仓库 checkout（供 PYTHONPATH / TS shim 解析）
    pub kernel_repo: PathBuf,
    /// guest 插件脚本目录
    pub plugins_dir: PathBuf,
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

impl HostConfig {
    pub fn from_env() -> Self {
        // crates/host → crates → workspace root
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("host crate under workspace")
            .to_path_buf();
        let kernel_repo = std::env::var_os("AGENT_KERNEL_REPO")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                workspace
                    .parent()
                    .map(|p| p.join("agent-kernel"))
                    .unwrap_or_else(|| PathBuf::from("../agent-kernel"))
            });
        let plugins_dir = std::env::var_os("PLUGINS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("plugins"));

        let llm_provider = env_or("LLM_PROVIDER", "mock");
        let model_default = match llm_provider.as_str() {
            "openai" => "gpt-4o-mini",
            "anthropic" => "claude-3-5-sonnet-latest",
            "ollama" => "qwen2.5:7b",
            _ => "mock-1",
        };
        Self {
            llm_provider,
            llm_model: env_or("LLM_MODEL", model_default),
            llm_base_url: env_or("LLM_BASE_URL", "https://api.openai.com/v1"),
            ollama_host: env_or("OLLAMA_HOST", "localhost:11434"),
            ollama_endpoint: env_or("OLLAMA_ENDPOINT", "native"),
            max_rounds: env_or("MAX_ROUNDS", "8").parse().unwrap_or(8),
            kernel_repo,
            plugins_dir,
        }
    }

    /// llm-adapter 子进程需要的环境变量。
    pub fn llm_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("LLM_PROVIDER".into(), self.llm_provider.clone()),
            ("LLM_MODEL".into(), self.llm_model.clone()),
            ("LLM_BASE_URL".into(), self.llm_base_url.clone()),
            ("OLLAMA_HOST".into(), self.ollama_host.clone()),
            ("OLLAMA_ENDPOINT".into(), self.ollama_endpoint.clone()),
        ];
        if let Some(k) = std::env::var_os("OPENAI_API_KEY") {
            env.push(("OPENAI_API_KEY".into(), k.to_string_lossy().into()));
        }
        if let Some(k) = std::env::var_os("ANTHROPIC_API_KEY") {
            env.push(("ANTHROPIC_API_KEY".into(), k.to_string_lossy().into()));
        }
        if let Some(k) = std::env::var_os("ANTHROPIC_BASE_URL") {
            env.push(("ANTHROPIC_BASE_URL".into(), k.to_string_lossy().into()));
        }
        if let Some(k) = std::env::var_os("MOCK_SCRIPT") {
            env.push(("MOCK_SCRIPT".into(), k.to_string_lossy().into()));
        }
        // A1：推理强度随 llm 段下发到 llm-adapter guest（未设不下发 = 老行为）。
        if let Some(k) = std::env::var_os("LLM_REASONING_EFFORT") {
            env.push(("LLM_REASONING_EFFORT".into(), k.to_string_lossy().into()));
        }
        // A4：账户钉死（llm.pin_account）与账户记账端点同源下发；未设 = 不钉。
        if let Some(k) = std::env::var_os("LLM_PIN_ACCOUNT") {
            env.push(("LLM_PIN_ACCOUNT".into(), k.to_string_lossy().into()));
        }
        env
    }

    /// 从父进程透传给 guest 的可选环境变量（存在才传；guest 内部各自读缺省）。
    pub fn passthrough_env(&self) -> Vec<(String, String)> {
        const KEYS: &[&str] = &[
            // tools：工作区边界 / scope / 搜索链 / MCP server 声明
            "WORKSPACE_ROOT",
            "WORKSPACE_EXTRA_DIRS",
            // v10：工具能力锚点 = 看板/画像 CLI 所在的**代码根**（不是工作区）。
            // 子实例由 instances.rs 显式传入；这里透传给 tools/assets，
            // 保证三个进程看到同一个锚点。
            "RSI_HOME",
            "TOOLS_ENABLED",
            "ALLOW_CORE_WRITE",
            "MCP_SERVERS",
            "SEARCH_REGION",
            "SEARCH_BACKEND",
            "BOCHA_API_KEY",
            "BAIDU_API_KEY",
            "TAVILY_API_KEY",
            // 语音陪练：voice 插件（env_preset=tools → passthrough）读这些选引擎；
            // 本地 faster-whisper / Windows SAPI 与云端 OpenAI 兼容端点二选一（面板可选）。
            "VOICE_ASR_ENGINE",
            "VOICE_TTS_ENGINE",
            "VOICE_CLOUD_BASE_URL",
            "VOICE_CLOUD_API_KEY",
            "VOICE_CLOUD_ASR_MODEL",
            "VOICE_CLOUD_TTS_MODEL",
            "VOICE_CLOUD_VOICE",
            "VOICE_TTS_VOICE",
            "VOICE_ASR_MODEL",
            // assets：资产目录
            "SKILLS_DIR",
            "PROMPTS_DIR",
            // tools（files.py 变更快照落盘目录，与 memory 同源）
            "MEMORY_DATA_DIR",
            // embedding（RAG 底座）：技能脚本直接 HTTP 调 embedding 端点时读这三个
            "EMBEDDING_BASE_URL",
            "EMBEDDING_MODEL",
            "EMBEDDING_KEY",
            "EMBEDDING_EXTRA_BODY",
            // agent-loop（InProcess 自读，但 WSL/远程场景下保持子进程一致）
            "AGENT_SYSTEM_PROMPT",
            "PROMPT",
            "HISTORY_LIMIT",
            // A2：成本闸三键（墙钟 / token / credits）——与前面「InProcess 自读」同款理由：
            // 只要 agent-loop 以子进程形态运行（WSL / 远程 / e2e），预算就必须一起过去，
            // 漏一个的症状是「面板填了额度，子进程侧完全不设限」且无任何报错。
            "CHAT_BUDGET_SECS",
            "CHAT_TOKEN_BUDGET",
            "CHAT_CREDIT_BUDGET",
            // 多专业 agent（P0/P1）：人格与能力收窄三件套。
            //
            // 这三组键**必须**在这里登记，理由不是「顺手透传」，而是它们的消费方
            // 决定的：`AGENT_SKILLS_ALLOW` 的判据落在 agent-loop 内（`skill_allowed`），
            // 而 agent-loop 是 InProcess 插件、直接读宿主进程 env；可 `AGENT_SKILLS_APPENDIX`
            // 影响的是 assets 段渲染（技能目录过滤），`AGENT_ROLE`/`AGENT_SYSTEM_PROMPT_FILE`
            // 又要能被 WSL/远程形态的子进程看到。少登记一个，症状是「设置了没反应」，
            // 且没有任何报错——这类静默失效比报错难查得多。
            "AGENT_SKILLS_ALLOW",
            "AGENT_SKILLS_APPENDIX",
            "AGENT_TOOLS_ALLOW",
            // bash 命令级白名单（消费方是 tools 插件的 bash.py，经 env 传递）；
            // 漏登记的症状同样是「配了 bash_allow 却没生效」，且无任何报错。
            "BASH_COMMAND_ALLOW",
            "AGENT_ROLE",
            "AGENT_SYSTEM_PROMPT_FILE",
            // embedding（B 通道）：技能脚本不经 agent loop，直接读 env 打 /embeddings。
            // 与 MEDIA_* 同款持久通道语义——改后需重启 host。
            "EMBEDDING_BASE_URL",
            "EMBEDDING_MODEL",
            "EMBEDDING_KEY",
            "EMBEDDING_EXTRA_BODY",
        ];
        KEYS
            .iter()
            .filter_map(|k| std::env::var_os(k).map(|v| (k.to_string(), v.to_string_lossy().into_owned())))
            .collect()
    }
}

/// WORKSPACE_ROOT：未设置时取宿主进程 cwd（tools 文件工具的越界拦截根）。
pub fn workspace_root() -> String {
    std::env::var("WORKSPACE_ROOT").unwrap_or_else(|_| std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned())
}

/// 项目根目录（crates/host → crates → workspace root）。
pub fn workspace_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("host crate under workspace")
        .to_path_buf()
}

/// 代码根（能力锚点）：`scripts/board.py` / `scripts/profile.py` 所在目录。
///
/// 为什么必须有这个函数（NW2 的真缺陷）：
/// `instances.rs` 注释写的是「显式给代码根，与主窗口同源」，实际传的却是
/// `workspace_dir()`——而它的 `nth(2)` 落在 **`runtime/`**（`runtime/crates/host`
/// 上溯两级），那里没有 `scripts/`。子实例于是拿着错锚点，
/// `board_ctx::board_cli_path()` 的 `is_file()` 探测失败 → 提示词里看板段整段消失、
/// CLI 也调不到 → **子窗口永远收不到任务**。
///
/// 主窗口之所以正常，是巧合：`run.cmd` 把 `WORKSPACE_ROOT` 设成仓库根，
/// `rsi_home()` 的祖先探测恰好命中。子窗口把 `WORKSPACE_ROOT` 换成用户项目，
/// 这条巧合就断了。
///
/// 判定顺序（与 `agent-loop/src/config.rs::rsi_home` 同源，改一侧必须改另一侧）：
///   1. `RSI_HOME`（子实例由 instances.rs 显式传入；测试靠它隔离）
///   2. `WORKSPACE_ROOT` 及其祖先——仅当其中真有 `scripts/` 下的 CLI
///   3. 从 exe 与 cwd 向上找含 CLI 的祖先目录
/// 全部落空则退化到 `workspace_dir()`（不 panic：能力可以缺，进程不能起不来）。
pub fn rsi_home() -> PathBuf {
    fn has_cli(p: &std::path::Path) -> bool {
        p.join("scripts").join("board.py").is_file()
            || p.join("scripts").join("profile.py").is_file()
    }
    if let Some(v) = std::env::var_os("RSI_HOME") {
        let p = PathBuf::from(v);
        if !p.as_os_str().is_empty() && has_cli(&p) {
            return p;
        }
    }
    if let Some(ws) = std::env::var_os("WORKSPACE_ROOT") {
        let ws = PathBuf::from(ws);
        if let Some(hit) = ws.ancestors().find(|p| has_cli(p)) {
            return hit.to_path_buf();
        }
    }
    let mut seeds: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            seeds.push(d.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    seeds
        .iter()
        .flat_map(|s| s.ancestors())
        .find(|p| has_cli(p))
        .map(|p| p.to_path_buf())
        .unwrap_or_else(workspace_dir)
}

/// rsi-agent 发行形态布局自动锚定：裸 `cargo run -p react-agent-host` 也能正确启动。
///
/// react-agent 的 kernel 检出与运行时同级（`../agent-kernel`），config 缺省值恰好命中；
/// rsi-agent 把运行时与 kernel 内嵌在 `runtime/`，缺省值会落到 `runtime/` 下、且
/// `AGENT_KERNEL_REPO` 指向不存在的 `../agent-kernel`——Python guest 找不到
/// `agent_kernel` 模块直接退出（K700）。
///
/// 仅在检测到内嵌布局（`runtime/kernel/bindings/python` + 上级 `skills/` 与
/// `config.json`）时，按「仓库根 = runtime 父目录」补齐未设置的 env；
/// 显式 env 仍最优先。单独复制出的 react-agent 快照（无此布局）行为完全不变。
///
/// 返回 true = 命中内嵌布局并完成锚定。
pub fn apply_rsi_layout_defaults() -> bool {
    let runtime_root = workspace_dir();
    let Some(rsi_root) = runtime_root.parent().map(PathBuf::from) else {
        return false;
    };
    if !runtime_root.join("kernel").join("bindings").join("python").is_dir() {
        return false;
    }
    if !rsi_root.join("skills").is_dir() || !rsi_root.join("config.json").is_file() {
        return false;
    }
    let set_if_absent = |key: &str, val: PathBuf| {
        let absent = std::env::var_os(key).map(|v| v.is_empty()).unwrap_or(true);
        if absent {
            std::env::set_var(key, val);
        }
    };
    set_if_absent("AGENT_KERNEL_REPO", runtime_root.join("kernel"));
    set_if_absent("PLUGINS_DIR", runtime_root.join("plugins"));
    set_if_absent("SKILLS_DIR", rsi_root.join("skills"));
    set_if_absent("WORKSPACE_ROOT", rsi_root.clone());
    set_if_absent("CONFIG_FILE", rsi_root.join("config.json"));
    set_if_absent("RSI_LEDGER_DIR", rsi_root.join("ledger"));
    true
}

/// 流式旁路目录：llm-adapter 边生成边写增量，本进程 tail 后经 SSE 推前端。
/// 缺省 `<项目根>/.stream`；可用 AGENT_STREAM_DIR 覆盖。
pub fn stream_dir() -> PathBuf {
    std::env::var_os("AGENT_STREAM_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| workspace_dir().join(".stream"))
}

/// 旁路文件路径。session 名来自 URL 参数，必须过安全校验（防路径穿越）；
/// 非法即 None（退化为无流式）。规则须与 agent-loop 的 stream_file_for 完全一致。
pub fn stream_file(session: &str) -> Option<PathBuf> {
    let safe = !session.is_empty()
        && session.len() <= 64
        && !session.contains("..")
        && session.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !safe {
        return None;
    }
    Some(stream_dir().join(format!("{session}.jsonl")))
}

/// skills 根目录（Web 技能 CRUD 的写入位置；与 assets guest 同源：SKILLS_DIR env 或缺省同目录）。
pub fn skills_dir() -> PathBuf {
    std::env::var_os("SKILLS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_dir().join("plugins").join("assets").join("skills"))
}

// ───────────────────────── config.json（08 §2.2 活配置持久态） ─────────────────────────
//
// 形状：{"llm":{...},"tools":{"enabled":[...]},"agent":{...}}
//   agent 段（P5/E1 收编）：{"max_rounds","system_prompt","prompt","history_limit",
//   "compact_trigger","compact_keep","tool_result_limit","budget_secs","token_budget",
//   "retry_attempts","retry_base_ms","llm_context_tokens","no_progress_repeat_limit"}
//   —— 键名即 agent-loop 运行参数，
//   应用为同名 env。
// 持久通道：启动时 apply → env（agent-loop InProcess 自读，spawn 下发复用现有机制，零改动）；
// 热通道：PUT /api/config 转发成功后 env 热应用（下轮对话生效）+ 落盘。
// api_key 明文落 config.json（本机文件），线上回显只给尾 4 位。

/// config.json 路径（CONFIG_FILE env 或 `<项目根>/config.json`）。
pub fn config_file() -> PathBuf {
    std::env::var_os("CONFIG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_dir().join("config.json"))
}

/// 读 config.json；缺失/损坏 → Null（启动不因坏配置失败，warn 由调用方记）。
pub fn load_config() -> Value {
    match std::fs::read_to_string(config_file()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

/// board 段默认值：doing 任务多久没更新算 stale。
/// 与 `scripts/board.py::stale_minutes`（:226-231）同源，改一侧必须改另一侧。
pub const DEFAULT_BOARD_STALE_MINUTES: u64 = 20;

/// 解析 stale 阈值字面量（`RSI_BOARD_STALE_MINUTES` 或 config.json `board.stale_minutes`）。
///
/// 语义与 `scripts/board.py::stale_minutes` 逐字同源：
/// - 整数字面量 → `max(1, v)`（0 与负数是「没意义的值」，下限 1 分钟）；
/// - 非整数 / 空串 / 缺失 → 默认 20，**绝不 panic**（坏配置不能让看板白屏）。
pub fn parse_board_stale_minutes(raw: Option<&str>) -> u64 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_BOARD_STALE_MINUTES;
    };
    match s.parse::<i64>() {
        Ok(v) => v.max(1) as u64,
        Err(_) => DEFAULT_BOARD_STALE_MINUTES,
    }
}

/// 当前生效的 stale 阈值（分钟）：env 优先，其次 config.json 的 `board.stale_minutes`，最后 20。
///
/// 为什么 env 排在最前：`board.py` 在 guest 子进程里只读 `RSI_BOARD_STALE_MINUTES`。
/// 宿主若先读 config 再读 env，两侧就可能给出不同阈值——同一个任务在 UI 里标 stale、
/// 在 CLI 里不标（或反之），「两个答案」比不标更糟。故 env 覆盖 config。
pub fn board_stale_minutes() -> u64 {
    if let Ok(v) = std::env::var("RSI_BOARD_STALE_MINUTES") {
        if !v.trim().is_empty() {
            return parse_board_stale_minutes(Some(&v));
        }
    }
    let cfg = load_config();
    let raw = cfg
        .get("board")
        .and_then(|b| b.get("stale_minutes"))
        .map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        });
    parse_board_stale_minutes(raw.as_deref())
}

/// 写 config.json（PUT /api/config 全成后调用）。
pub fn persist_config(v: &Value) -> anyhow::Result<()> {
    let path = config_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(v)? + "\n")?;
    Ok(())
}

/// agent 段键 → env 名映射（P5/E1）。单一事实来源：持久通道（启动 apply）
/// 与热通道（PUT /api/config）共用。
pub const AGENT_ENV_MAP: &[(&str, &str)] = &[
    ("max_rounds", "MAX_ROUNDS"),
    ("system_prompt", "AGENT_SYSTEM_PROMPT"),
    ("prompt", "PROMPT"),
    ("history_limit", "HISTORY_LIMIT"),
    ("compact_trigger", "COMPACT_TRIGGER"),
    ("compact_keep", "COMPACT_KEEP"),
    ("ctx_budget_tokens", "CTX_BUDGET_TOKENS"),
    ("compact_summary_tokens", "COMPACT_SUMMARY_TOKENS"),
    ("read_only_nudge_after", "READ_ONLY_NUDGE_AFTER"),
    ("read_only_stop_after", "READ_ONLY_STOP_AFTER"),
    ("turn_round_limit", "TURN_ROUND_LIMIT"),
    ("tool_result_limit", "TOOL_RESULT_LIMIT"),
    ("tool_offload_chars", "TOOL_OFFLOAD_CHARS"),
    ("budget_secs", "CHAT_BUDGET_SECS"),
    ("token_budget", "CHAT_TOKEN_BUDGET"),
    // A2：credits 成本闸（0 = 禁用；当日额度，见 agent-loop budget.rs::usage_today_credits）。
    ("budget_credits", "CHAT_CREDIT_BUDGET"),
    ("retry_attempts", "LLM_RETRY_ATTEMPTS"),
    ("retry_base_ms", "LLM_RETRY_BASE_MS"),
    ("llm_context_tokens", "LLM_CONTEXT_TOKENS"),
    ("output_dir", "AGENT_OUTPUT_DIR"),
    // Q 轮 Phase 3：并发槽位可配置（缺省仍为 8 / 32，assemble 单测断言不变）。
    ("max_inflight", "AGENT_MAX_INFLIGHT"),
    ("max_total_inflight", "AGENT_MAX_TOTAL_INFLIGHT"),
    // 前端 Agent 页全量暴露：此前只存在于 agent-loop 的 env，面板改不了。
    ("text_attach_limit", "TEXT_ATTACH_LIMIT"),
    ("max_call_depth", "AGENT_MAX_CALL_DEPTH"),
    ("ctx_handoff_limit", "CTX_HANDOFF_LIMIT"),
    // P4c：无进展同参重复熔断阈值（缺省 4；0=禁用）。设置面板走此映射落 env。
    ("no_progress_repeat_limit", "NO_PROGRESS_REPEAT_LIMIT"),
    // 多专业 agent（P1）：人格与附录开关是**标量**，可以走这张表。
    // `skills_allow` / `tools_allow` 是数组，**不得**进这里（见 AGENT_LIST_ENV_MAP 的注释）。
    ("role", "AGENT_ROLE"),
    ("system_prompt_file", "AGENT_SYSTEM_PROMPT_FILE"),
    ("appendix", "AGENT_SKILLS_APPENDIX"),
    // 原生 DeepSeek Harness 风格 Agent 预设与工具呈现（standard/ptc/minimal/chat/plan；native/ptc/both）。
    ("agent_preset", "AGENT_PRESET"),
    ("tool_presentation", "AGENT_TOOL_PRESENTATION"),
];

/// agent 段的**数组型**键 → env（P1）：`skills_allow` / `tools_allow` / `bash_allow`。
///
/// 为什么必须与 [`AGENT_ENV_MAP`] 分开：那张表是标量通道，兜底分支 `other.to_string()`
/// 会把数组变成字面量文本 `["a","b"]`，消费方按逗号切出来是 `["a"` 与 `"b"]` 两个不存在
/// 的名字——白名单「生效了」却把东西全挡掉，且没有任何报错。故数组型键单独成表，并且
/// **只有一个归一化入口** [`agent_list_env_value`]：持久通道（启动 apply）与热通道
/// （`PUT /api/config`）都调它，两边不可能给出不同口径。
pub const AGENT_LIST_ENV_MAP: &[(&str, &str)] = &[
    ("skills_allow", "AGENT_SKILLS_ALLOW"),
    ("tools_allow", "AGENT_TOOLS_ALLOW"),
    ("bash_allow", "BASH_COMMAND_ALLOW"),
];

/// 数组型 agent 键归一化为 env 值。
///
/// 三态语义（与 agent-loop 的 `parse_name_list` 严格对齐）：
/// - 非数组（含 null）→ `None`：调用方不落 env，等于「未配置」= 不设限；
/// - 空数组（或全是空串）→ `Some("-")`：哨兵 = 「一个都不挂」，与「未配置」必须可区分，
///   否则「收窄到零」会静默退化成「不设限」；
/// - 有值 → `Some("a,b")`，元素 trim、丢空串、去重（`join` 后会被逗号切回来）。
pub fn agent_list_env_value(v: &Value) -> Option<String> {
    let arr = v.as_array()?;
    let mut names: Vec<&str> = Vec::new();
    for it in arr {
        let Some(s) = it.as_str() else {
            continue;
        };
        let s = s.trim();
        if !s.is_empty() && !names.contains(&s) {
            names.push(s);
        }
    }
    Some(if names.is_empty() {
        crate::agent_identity::EMPTY_SENTINEL.to_string()
    } else {
        names.join(",")
    })
}

/// 启动时把 config.json 应用为 env（spawn 下发走既有机制）。返回应用的键数。
pub fn apply_config_file_to_env() -> usize {
    // 0.2.10：存量升级用户的 config.json 可能没有 agent.tools_allow/bash_allow，
    // 而 agent-loop 的 tool_allowed 在缺键时返回 true（全工具放行）。必须在读配置
    // 之前补上出厂收窄清单，否则「只派活不干活」只对全新安装成立。
    migrate_config_file_for_allowlists(env!("CARGO_PKG_VERSION"));
    let cfg = load_config();
    if cfg.is_null() {
        return 0;
    }
    let mut n = 0;
    let mut set = |k: &str, v: String| {
        std::env::set_var(k, v);
        n += 1;
    };
    if let Some(llm) = cfg.get("llm") {
        let provider = llm.get("provider").and_then(Value::as_str);
        if let Some(v) = provider {
            set("LLM_PROVIDER", v.into());
        }
        if let Some(v) = llm.get("model").and_then(Value::as_str) {
            set("LLM_MODEL", v.into());
        }
        let anthropic = provider == Some("anthropic");
        if let Some(v) = llm.get("base_url").and_then(Value::as_str) {
            set(if anthropic { "ANTHROPIC_BASE_URL" } else { "LLM_BASE_URL" }, v.into());
        }
        if let Some(v) = llm.get("api_key").and_then(Value::as_str) {
            // 非 ASCII 令牌必是坏值（真实密钥全为 ASCII）：httpx 以 ASCII 编码请求头，写进 env 会让探活/对话抛 UnicodeEncodeError，再被静默吞掉伪装成“服务未运行”。
            // 故拒绝下发并告警，留空让插件回落到缺省令牌 "magpie"。
            if v.is_ascii() {
                set(if anthropic { "ANTHROPIC_API_KEY" } else { "OPENAI_API_KEY" }, v.into());
            } else {
                eprintln!("[config] llm.api_key 含非 ASCII 字符，已忽略（请改为纯 ASCII，如 magpie）");
            }
        }
        // A4 账户钉死（2026-12-30）：llm.pin_account → LLM_PIN_ACCOUNT；
        // 空值 = 清除（不钉）。钉了之后 accounting op 会把账上出现的别的账户报成漂移。
        if let Some(v) = llm.get("pin_account").and_then(Value::as_str) {
            let pin = v.trim();
            if pin.is_empty() {
                std::env::remove_var("LLM_PIN_ACCOUNT");
            } else {
                set("LLM_PIN_ACCOUNT", pin.into());
            }
        }
        // A1 推理强度旋钮（2026-12-30）：llm.reasoning_effort → LLM_REASONING_EFFORT；
        // llm-adapter 侧非空才往请求体写 `reasoning_effort`（空/缺省 = 请求体形状不变）。
        // 只认四个枚举值：拼错的值一律不下发（部分网关收到未知枚举会 400 整轮失败）。
        if let Some(v) = llm.get("reasoning_effort").and_then(Value::as_str) {
            let eff = v.trim().to_ascii_lowercase();
            if eff.is_empty() {
                std::env::remove_var("LLM_REASONING_EFFORT");
            } else if matches!(eff.as_str(), "minimal" | "low" | "medium" | "high" | "xhigh" | "max") {
                set("LLM_REASONING_EFFORT", eff);
            } else {
                eprintln!("[config] llm.reasoning_effort 非法值已忽略: {v:?}（可用 minimal|low|medium|high|xhigh|max）");
            }
        }
    }
    if let Some(enabled) = cfg.get("tools").and_then(|t| t.get("enabled")).and_then(Value::as_array) {
        let names: Vec<&str> = enabled.iter().filter_map(Value::as_str).collect();
        if !names.is_empty() {
            set("TOOLS_ENABLED", names.join(","));
        }
    }
    // tools.extra_dirs（受控跨目录授权）：字符串数组 → JSON 串下发给文件工具与 /files 服务。
    if let Some(dirs) = cfg.get("tools").and_then(|t| t.get("extra_dirs")).and_then(Value::as_array) {
        let items: Vec<String> = dirs
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or_else(|| s.to_string()))
            .collect();
        if let Ok(s) = serde_json::to_string(&items) {
            set("WORKSPACE_EXTRA_DIRS", s);
        }
    }
    // tools.auto_grant（默认 true）：跨目录自动放行并持久记入 extra_dirs；false 关闭恢复严格白名单。
    if let Some(ag) = cfg.get("tools").and_then(|t| t.get("auto_grant")).and_then(Value::as_bool) {
        set("WORKSPACE_AUTO_GRANT", if ag { "1".into() } else { "0".into() });
    }
    // 多专业 agent 能力收窄（P0/P1）：`agent.skills_allow` / `agent.tools_allow` 是**字符串
    // 数组**，而 agent 段的通用循环（下面 `AGENT_ENV_MAP` 那段）用 `other => other.to_string()`
    // 兜底，数组会变成字面量 `["a","b"]` 文本——消费方按逗号切，拿到的是 `["a"` 和 `"b"]`
    // 两个不存在的名字，于是白名单「生效了」却把**所有**技能/工具都挡掉。
    // 这与 `tools.enabled`（上一段）是同一个坑，故统一走 `agent_list_env_value`：
    // 数组 → 逗号串；空数组 → 哨兵 `"-"`（= 一个都不挂，与「没写这个键」= 不设限可区分）。
    //
    // 反向约束：这两个键**不得**加进 `AGENT_ENV_MAP`——那里是标量通道，数组会重新变成文本。
    if let Some(agent) = cfg.get("agent") {
        for (key, env) in AGENT_LIST_ENV_MAP {
            if let Some(v) = agent.get(*key) {
                if let Some(s) = agent_list_env_value(v) {
                    set(env, s);
                }
            }
        }
    }
    // 核心写保护逃生舱（v6 自扩展安全边界）：默认关（核心路径写拒绝），显式开才放行。
    // 持久通道 → env，guest 子进程经 passthrough_env 继承——改后需重启 host。
    // tools.allow_core_write 双形态（v7 细粒度授权）：布尔 false → "0"；字符串数组 →
    // 逗号分隔的路径前缀列表（如 ["runtime/crates/agent-loop"]）。guests 经
    // passthrough_env 继承同一 ALLOW_CORE_WRITE 键，files.py 按前缀解释（见 P5）。
    if let Some(v) = cfg.get("tools").and_then(|t| t.get("allow_core_write")) {
        if let Some(paths) = v.as_array() {
            let items: Vec<String> = paths.iter().filter_map(Value::as_str).map(str::to_string).collect();
            if !items.is_empty() {
                set("ALLOW_CORE_WRITE", items.join(","));
            }
        } else if let Some(false) = v.as_bool() {
            set("ALLOW_CORE_WRITE", "0".to_string());
        }
    }
    // MCP server 声明（tools PLAN §八）：整体 JSON 序列化为 MCP_SERVERS env。只走持久通道
    // （server 子进程生命周期归 tools 插件 init/destroy，热改无意义）——改后需重启 host。
    if let Some(mcp) = cfg.get("mcp_servers").filter(|v| v.is_object()) {
        if let Ok(s) = serde_json::to_string(mcp) {
            set("MCP_SERVERS", s);
        }
    }
    // agent 段（P5/E1）：键名即 agent-loop 参数，字符串原样、其余 JSON 标量转串。
    if let Some(agent) = cfg.get("agent").filter(|v| v.is_object()) {
        if let Some(obj) = agent.as_object() {
            for (key, env) in AGENT_ENV_MAP {
                if let Some(v) = obj.get(*key) {
                    let s = match v {
                        Value::String(s) => s.clone(),
                        Value::Null => continue,
                        other => other.to_string(),
                    };
                    set(env, s);
                }
            }
        }
    }
    // 媒体生成（tools PLAN §九）：media 段 → MEDIA_* env，技能工具子进程经
    // passthrough_env 继承。与 MCP_SERVERS 同款持久通道语义（guest spawn 时 env 固化，
    // 热改不可达已运行 guest）——改后需重启 host。
    if let Some(media) = cfg.get("media").filter(|v| v.is_object()) {
        for (section, prefix) in [("image", "MEDIA_IMAGE"), ("video", "MEDIA_VIDEO")] {
            if let Some(sec) = media.get(section).filter(|v| v.is_object()) {
                for (key, env) in [("base_url", "BASE_URL"), ("model", "MODEL"), ("key", "KEY")] {
                    if let Some(v) = sec.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        set(&format!("{prefix}_{env}"), v.into());
                    }
                }
            }
        }
        if let Some(video) = media.get("video").filter(|v| v.is_object()) {
            for (key, env) in [("submit_url", "MEDIA_VIDEO_SUBMIT_URL"), ("query_url", "MEDIA_VIDEO_QUERY_URL")] {
                if let Some(v) = video.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    set(env, v.into());
                }
            }
            // W19 站点默认参数：extra 对象整体序列化为 JSON env——submit 请求体默认值 +
            // poll 查询参数的站点个性出口（如 Agnes：{"mode":"text","size":"720P",
            // "model_name":"agnes-video-2.5-flash"}）。agent 显式参数优先覆盖；
            // 站点差异继续以配置适配，不做代码级 provider。
            if let Some(extra) = video.get("extra").filter(|v| v.is_object()) {
                if let Ok(s) = serde_json::to_string(extra) {
                    if s != "{}" {
                        set("MEDIA_VIDEO_EXTRA", s.into());
                    }
                }
            }
        }
    }
    // 语音陪练（voice 段 → VOICE_* env）：「设置 → 语音」里选本地 / 云端 ASR+TTS 引擎；
    // voice 插件每次调用现读 env（plugins/voice/asr.py::_engine），故改后重启 host 生效。
    // 语义同 media：空串 = 保持现状；cloud_api_key 明文只落本机 config.json，线上回显尾 4 位。
    if let Some(voice) = cfg.get("voice").filter(|v| v.is_object()) {
        for (key, env) in [
            ("asr_engine", "VOICE_ASR_ENGINE"),
            ("tts_engine", "VOICE_TTS_ENGINE"),
            ("cloud_base_url", "VOICE_CLOUD_BASE_URL"),
            ("cloud_api_key", "VOICE_CLOUD_API_KEY"),
            ("cloud_asr_model", "VOICE_CLOUD_ASR_MODEL"),
            ("cloud_tts_model", "VOICE_CLOUD_TTS_MODEL"),
            ("cloud_voice", "VOICE_CLOUD_VOICE"),
            ("tts_voice", "VOICE_TTS_VOICE"),
            ("asr_model", "VOICE_ASR_MODEL"),
        ] {
            if let Some(v) = voice.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                set(env, v.into());
            }
        }
    }
    // 网络（net 段）：代理 / 镜像 / 超时 → NET_* env。与 media/voice 同款持久通道
    // （改后重启 host 生效）。只下发显式写了的值——`proxy` 缺省 `auto` 表示「沿用进程
    // 已有代理」，此处不下发任何代理变量，**不改变现有行为**；真正的下发动作在
    // net.rs::proxy_env()（按 config 现读，供 spawn 联网子进程时注入）。
    if let Some(net) = cfg.get("net").filter(|v| v.is_object()) {
        for (key, env) in [
            ("proxy", "NET_PROXY"),
            ("no_proxy", "NET_NO_PROXY"),
            ("npm_registry", "NET_NPM_REGISTRY"),
            ("timeout_secs", "NET_TIMEOUT_SECS"),
        ] {
            if let Some(v) = net.get(key) {
                let s = match v {
                    Value::String(s) => s.trim().to_string(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                if !s.is_empty() {
                    set(env, s);
                }
            }
        }
    }
    // embedding（RAG 底座）：embedding 段 → EMBEDDING_* env，与 media 段同构。
    // 技能脚本（bash 调的 python）与 llm-adapter guest 都经 env 读取，故同走持久通道
    // ——改后需重启 host。空串不覆盖（沿用 media 语义：留空 = 保持现状）。
    if let Some(emb) = cfg.get("embedding").filter(|v| v.is_object()) {
        for (key, env) in [("base_url", "EMBEDDING_BASE_URL"), ("model", "EMBEDDING_MODEL"), ("key", "EMBEDDING_KEY")] {
            if let Some(v) = emb.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                set(env, v.into());
            }
        }
        // 站点个性出口：dimensions / encoding_format 等网关要求项整体 JSON 合并。
        if let Some(extra) = emb.get("extra").filter(|v| v.is_object()) {
            if let Ok(s) = serde_json::to_string(extra) {
                if s != "{}" {
                    set("EMBEDDING_EXTRA_BODY", s.into());
                }
            }
        }
    }
    // 双模式（0.3.0）：显式 `agent.mode` 以预设为准（主实例才应用；子实例 config 由
    // copy_config_without_persona 摘掉 mode，且不带 allowlist = 全工具干活）。
    // 老配置没有 mode 时不覆盖用户自定义的 prompt/tools_allow/bash_allow，只回显推断值。
    if std::env::var_os("REACT_INSTANCE_NAME").is_none() {
        if let Some(agent) = cfg.get("agent").filter(|v| v.is_object()) {
            let mode = mode_from_config(agent);
            let explicit = agent.get("mode").and_then(Value::as_str).and_then(normalize_mode).is_some();
            if explicit {
                if apply_mode_env(mode).is_ok() {
                    n += 1;
                }
            } else {
                std::env::set_var("AGENT_MODE", mode);
                n += 1;
            }
        }
    }
    n
}

/// 工具全集名（与 plugins/tools/tools_plugin.py 的 ALL_TOOLS 保持同步）。
pub const ALL_TOOL_NAMES: [&str; 10] = [
    "read_file",
    "write_file",
    "edit_file",
    "list_dir",
    "bash",
    "web_search",
    "web_read",
    "grep",
    "symbols_search",
    "todo",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bash_sandbox_default_on_requires_helper() {
        // 缺省=on：有助手 → 沙箱；无助手 → Denied（fail-closed，不静默直跑）
        assert!(matches!(
            resolve_bash_sandbox("", Some(PathBuf::from("x/sandbox-run.exe"))),
            BashSandbox::Sandboxed { .. }
        ));
        assert!(matches!(resolve_bash_sandbox("on", None), BashSandbox::Denied(_)));
        assert!(matches!(resolve_bash_sandbox("", None), BashSandbox::Denied(_)));
    }

    #[test]
    fn bash_sandbox_explicit_off_is_exemption() {
        assert_eq!(resolve_bash_sandbox("off", None), BashSandbox::ExplicitOff);
        assert_eq!(resolve_bash_sandbox(" OFF ", None), BashSandbox::ExplicitOff);
    }

    #[test]
    fn bash_sandbox_illegal_value_denied() {
        assert!(matches!(resolve_bash_sandbox("strict", None), BashSandbox::Denied(m) if m.contains("strict")));
    }

    #[test]
    fn config_agent_section_applies_to_env() {
        // P5/E1：config.json agent 段经持久通道应用为 agent-loop 运行参数 env。
        // F4：改 env 必须持进程级锁——否则与 config_media / api::config 两条同类测试并发时
        // 互相踩值（以前靠 --test-threads=1 规避，那只是把缺陷藏在跑法里）。
        let _guard = crate::config::env_lock();
        let tmp = std::env::temp_dir().join("ra-agent-config-test.json");
        std::fs::write(
            &tmp,
            r#"{"agent":{"max_rounds":12,"history_limit":7,"budget_secs":1.5,"token_budget":500,"system_prompt":"CUSTOM P5","retry_attempts":3,"llm_context_tokens":8192}}"#,
        )
        .unwrap();
        let keys = ["MAX_ROUNDS", "HISTORY_LIMIT", "CHAT_BUDGET_SECS", "CHAT_TOKEN_BUDGET", "AGENT_SYSTEM_PROMPT", "LLM_RETRY_ATTEMPTS", "LLM_CONTEXT_TOKENS", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);

        let n = apply_config_file_to_env();

        assert!(n >= 5, "agent 段 5 个键应被应用: n={n}");
        assert_eq!(std::env::var("MAX_ROUNDS").unwrap(), "12");
        assert_eq!(std::env::var("HISTORY_LIMIT").unwrap(), "7");
        assert_eq!(std::env::var("CHAT_BUDGET_SECS").unwrap(), "1.5");
        assert_eq!(std::env::var("CHAT_TOKEN_BUDGET").unwrap(), "500");
        assert_eq!(std::env::var("AGENT_SYSTEM_PROMPT").unwrap(), "CUSTOM P5");
        assert_eq!(std::env::var("LLM_RETRY_ATTEMPTS").unwrap(), "3");
        assert_eq!(std::env::var("LLM_CONTEXT_TOKENS").unwrap(), "8192");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn config_embedding_section_applies_to_env() {
        // RAG 底座：embedding 段 → EMBEDDING_* env；空串不覆盖（与 media 段同语义）。
        // extra 对象整体序列化（网关要 dimensions / encoding_format 时的个性出口）。
        // F4 约定：凡改 std::env 的用例先拿 env_lock（本文件多个用例共用 CONFIG_FILE 等键）。
        let _env = env_lock();
        let tmp = std::env::temp_dir().join("ra-embedding-config-test.json");
        std::fs::write(
            &tmp,
            r#"{"embedding":{"base_url":"https://emb.example.com/v1","model":"bge-m3","key":"ek-456","extra":{"dimensions":1024,"encoding_format":"float"}}}"#,
        )
        .unwrap();
        let keys = ["EMBEDDING_BASE_URL", "EMBEDDING_MODEL", "EMBEDDING_KEY", "EMBEDDING_EXTRA_BODY", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);

        let _ = apply_config_file_to_env();

        assert_eq!(std::env::var("EMBEDDING_BASE_URL").unwrap(), "https://emb.example.com/v1");
        assert_eq!(std::env::var("EMBEDDING_MODEL").unwrap(), "bge-m3");
        assert_eq!(std::env::var("EMBEDDING_KEY").unwrap(), "ek-456");
        let extra: Value = serde_json::from_str(&std::env::var("EMBEDDING_EXTRA_BODY").unwrap()).unwrap();
        assert_eq!(extra["dimensions"], 1024);
        assert_eq!(extra["encoding_format"], "float");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn config_embedding_empty_key_does_not_override() {
        // 空串不覆盖：留空 = 保持现状（不把既有 env 清成空串）。
        let _env = env_lock();
        let tmp = std::env::temp_dir().join("ra-embedding-empty-test.json");
        std::fs::write(&tmp, r#"{"embedding":{"base_url":"https://keep.example.com","model":"","key":""}}"#).unwrap();
        let keys = ["EMBEDDING_BASE_URL", "EMBEDDING_MODEL", "EMBEDDING_KEY", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::set_var("EMBEDDING_MODEL", "preset-model");
        std::env::set_var("EMBEDDING_KEY", "preset-key");

        let _ = apply_config_file_to_env();

        assert_eq!(std::env::var("EMBEDDING_BASE_URL").unwrap(), "https://keep.example.com");
        assert_eq!(std::env::var("EMBEDDING_MODEL").unwrap(), "preset-model", "空串不得覆盖既有值");
        assert_eq!(std::env::var("EMBEDDING_KEY").unwrap(), "preset-key", "空串不得覆盖既有值");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn config_media_section_applies_to_env() {
        // F4：与 agent 段测试共享 CONFIG_FILE 与 MEDIA_* 键，必须串行
        let _guard = crate::config::env_lock();
        // PLAN §九：media 段（image/video）→ MEDIA_* env 持久通道映射；空串不覆盖。
        let tmp = std::env::temp_dir().join("ra-media-config-test.json");
        std::fs::write(
            &tmp,
            r#"{"media":{"image":{"base_url":"https://img.example.com/v1","model":"img-1","key":"ik-123","model_override_ignored":true},"video":{"base_url":"https://vid.example.com","model":"vid-1","key":"","submit_url":"/v1/video/submit","query_url":"/v1/video/status?id={task_id}","extra":{"mode":"text","size":"720P","n":1}}}}"#,
        )
        .unwrap();
        let keys = [
            "MEDIA_IMAGE_BASE_URL", "MEDIA_IMAGE_MODEL", "MEDIA_IMAGE_KEY",
            "MEDIA_VIDEO_BASE_URL", "MEDIA_VIDEO_MODEL", "MEDIA_VIDEO_KEY",
            "MEDIA_VIDEO_SUBMIT_URL", "MEDIA_VIDEO_QUERY_URL", "MEDIA_VIDEO_EXTRA", "CONFIG_FILE",
        ];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);

        let _ = apply_config_file_to_env();

        assert_eq!(std::env::var("MEDIA_IMAGE_BASE_URL").unwrap(), "https://img.example.com/v1");
        assert_eq!(std::env::var("MEDIA_IMAGE_MODEL").unwrap(), "img-1");
        assert_eq!(std::env::var("MEDIA_IMAGE_KEY").unwrap(), "ik-123");
        assert_eq!(std::env::var("MEDIA_VIDEO_BASE_URL").unwrap(), "https://vid.example.com");
        assert_eq!(std::env::var("MEDIA_VIDEO_MODEL").unwrap(), "vid-1");
        assert_eq!(std::env::var("MEDIA_VIDEO_SUBMIT_URL").unwrap(), "/v1/video/submit");
        assert_eq!(std::env::var("MEDIA_VIDEO_QUERY_URL").unwrap(), "/v1/video/status?id={task_id}");
        // W19：extra 对象 → JSON env（键序按 config.json 原样，反序列化语义等价即可）
        let extra: Value = serde_json::from_str(&std::env::var("MEDIA_VIDEO_EXTRA").unwrap()).unwrap();
        assert_eq!(extra["mode"], "text");
        assert_eq!(extra["size"], "720P");
        assert_eq!(extra["n"], 1);
        // 空 key 不落 env（存在才传语义）；未知键忽略
        assert!(std::env::var("MEDIA_VIDEO_KEY").is_err());

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn skills_allow_joins_with_comma() {
        // P0：`agent.skills_allow`（字符串数组）必须落成逗号串，不能落成 JSON 字面量。
        // 这条断言直接盯住「数组变 `["a","b"]` 文本」那个坑：一旦有人把它塞进
        // `AGENT_ENV_MAP` 走通用循环，这里就会红，而不会等线上技能全被挡掉才发现。
        let _guard = crate::config::env_lock();
        let tmp = std::env::temp_dir().join("ra-skills-allow-test.json");
        std::fs::write(
            &tmp,
            r#"{"agent":{"skills_allow":["  deep-research ","remotion-vinyl-player","",  "  "]}}"#,
        )
        .unwrap();
        let keys = ["AGENT_SKILLS_ALLOW", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::remove_var("AGENT_SKILLS_ALLOW");

        let _ = apply_config_file_to_env();

        // 首尾空白被裁、空串被丢弃——否则 agent-loop 侧按逗号切出来的是 `"  deep-research "`，
        // 与技能名不相等，白名单会静默失效（症状：明明配了却一个技能都看不到）。
        assert_eq!(std::env::var("AGENT_SKILLS_ALLOW").unwrap(), "deep-research,remotion-vinyl-player");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn skills_allow_empty_vec_uses_sentinel() {
        // 空数组 = 「一个技能都不挂」，与「没写这个键」= 全池可见，语义必须可区分。
        // 用哨兵 `"-"`（agent-loop 的 parse_skills_allow 认它），而不是干脆不落 env
        // ——不落 env 就等于「未配置」，收窄到零会静默退化成不设限。
        let _guard = crate::config::env_lock();
        let tmp = std::env::temp_dir().join("ra-skills-allow-empty-test.json");
        std::fs::write(&tmp, r#"{"agent":{"skills_allow":[]}}"#).unwrap();
        let keys = ["AGENT_SKILLS_ALLOW", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::set_var("AGENT_SKILLS_ALLOW", "preset-skill");

        let _ = apply_config_file_to_env();

        assert_eq!(std::env::var("AGENT_SKILLS_ALLOW").unwrap(), "-");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn tools_allow_joins_with_comma_and_sentinel() {
        // P1：`tools_allow` 与 `skills_allow` 同语义（同一归一化函数）。两者分开测是因为
        // 它们各自是一条独立的 env 通道，漏一条的后果不同：漏 skills 是「技能看不见」，
        // 漏 tools 是「工具白名单根本没生效」——模型照旧能调被禁的工具。
        let _guard = crate::config::env_lock();
        let tmp = std::env::temp_dir().join("ra-tools-allow-test.json");
        std::fs::write(&tmp, r#"{"agent":{"tools_allow":[" act_exec ","read_file"]}}"#).unwrap();
        let keys = ["AGENT_TOOLS_ALLOW", "AGENT_ROLE", "AGENT_SKILLS_APPENDIX", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::remove_var("AGENT_TOOLS_ALLOW");
        std::env::remove_var("AGENT_ROLE");

        let _ = apply_config_file_to_env();
        assert_eq!(std::env::var("AGENT_TOOLS_ALLOW").unwrap(), "act_exec,read_file");

        // 标量三键（role / system_prompt_file / appendix）走 AGENT_ENV_MAP
        std::fs::write(&tmp, r#"{"agent":{"role":"数据分析","appendix":"off"}}"#).unwrap();
        let _ = apply_config_file_to_env();
        assert_eq!(std::env::var("AGENT_ROLE").unwrap(), "数据分析");
        assert_eq!(std::env::var("AGENT_SKILLS_APPENDIX").unwrap(), "off");

        // 空数组 → 哨兵
        std::fs::write(&tmp, r#"{"agent":{"tools_allow":[]}}"#).unwrap();
        let _ = apply_config_file_to_env();
        assert_eq!(std::env::var("AGENT_TOOLS_ALLOW").unwrap(), "-");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn agent_env_passthrough_registered() {
        // 登记在 passthrough_env 里的键，值要真的透传给 guest。
        // 为什么值得一条用例：漏登记的症状是「设置了没反应」且无任何报错——
        // 多专业 agent 的人格/技能收窄全靠这几个键，静默丢失等于功能是假的。
        let _guard = crate::config::env_lock();
        let keys = [
            "AGENT_SKILLS_ALLOW",
            "AGENT_SKILLS_APPENDIX",
            "AGENT_TOOLS_ALLOW",
            "BASH_COMMAND_ALLOW",
            "AGENT_ROLE",
            "AGENT_SYSTEM_PROMPT_FILE",
            // A2：成本闸三键——子进程形态（WSL / 远程 / e2e）下漏一个，
            // 症状就是「面板填了额度、子进程完全不设限」且无任何报错。
            "CHAT_BUDGET_SECS",
            "CHAT_TOKEN_BUDGET",
            "CHAT_CREDIT_BUDGET",
        ];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        for k in keys {
            std::env::set_var(k, format!("v-{k}"));
        }

        let cfg = HostConfig::from_env();
        let passed = cfg.passthrough_env();

        for k in keys {
            let got = passed.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
            assert_eq!(got, Some(format!("v-{k}").as_str()), "{k} 未在 passthrough_env 中透传");
        }

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    // ── 0.2.10 存量升级 config 迁移 ───────────────────────────────────────────
    /// 缺键 → 注入 13 项 tools_allow + 6 项 bash_allow（与 config.example.json 一致）。
    #[test]
    fn migrate_injects_defaults_when_keys_missing() {
        let cfg: Value = serde_json::from_str(r#"{"agent":{"max_rounds":8}}"#).unwrap();
        let (out, injected) = migrate_config_for_allowlists(&cfg);
        assert_eq!(injected, vec![("tools_allow", 13), ("bash_allow", 6)]);
        assert_eq!(out["agent"]["tools_allow"].as_array().unwrap().len(), 13);
        assert_eq!(out["agent"]["bash_allow"].as_array().unwrap().len(), 6);
        assert_eq!(out["agent"]["max_rounds"], 8); // 其他字段不动
        // 出厂收窄态：三个核心写工具绝不能被注回白名单
        let tools: Vec<&str> = out["agent"]["tools_allow"].as_array().unwrap()
            .iter().filter_map(Value::as_str).collect();
        for banned in ["write_file", "edit_file", "symbols_search"] {
            assert!(!tools.contains(&banned), "{banned} 不得进入默认白名单");
        }
    }

    /// 显式自定义值原样不动（哪怕只有 3 项）。
    #[test]
    fn migrate_keeps_custom_allowlists_untouched() {
        let cfg: Value = serde_json::from_str(
            r#"{"agent":{"tools_allow":["read_file","grep","todo"],"bash_allow":["python scripts/board.py"]}}"#,
        ).unwrap();
        let (out, injected) = migrate_config_for_allowlists(&cfg);
        assert!(injected.is_empty());
        assert_eq!(out, cfg);
    }

    /// 空数组是合法的显式配置（= 一个都不挂），绝不能被当成「缺键」覆盖。
    #[test]
    fn migrate_does_not_touch_empty_arrays() {
        let cfg: Value = serde_json::from_str(
            r#"{"agent":{"tools_allow":[],"bash_allow":[]}}"#,
        ).unwrap();
        let (out, injected) = migrate_config_for_allowlists(&cfg);
        assert!(injected.is_empty());
        assert_eq!(out, cfg);
        assert_eq!(out["agent"]["tools_allow"].as_array().unwrap().len(), 0);
    }

    /// 落盘路径：第二次调用不重复注入 / 不重复备份；备份文件保留第一版原文。
    #[test]
    fn migrate_file_is_idempotent_and_backs_up_once() {
        let dir = std::env::temp_dir().join(format!("rsi-migrate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let original = r#"{"agent":{"max_rounds":8}}"#;
        std::fs::write(&path, original).unwrap();

        let cfg: Value = serde_json::from_str(original).unwrap();
        let (injected1, injected2) = {
            let (did1, i1) = migrate_config_value_at(&path, "0.2.10", &cfg).unwrap();
            let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let (did2, i2) = migrate_config_value_at(&path, "0.2.10", &after).unwrap();
            assert!(did1 && !did2, "第一次注入、第二次不注入");
            assert_eq!(i1, vec![("tools_allow", 13), ("bash_allow", 6)]);
            assert!(i2.is_empty());
            (i1, i2)
        };
        assert!(!injected1.is_empty() && injected2.is_empty());

        let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".bak-")).collect();
        assert_eq!(backups.len(), 1, "只备份一次: {backups:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join(&backups[0])).unwrap(),
            original,
            "备份保留迁移前原文"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// agent.bash_allow 必须走数组型通道落成 BASH_COMMAND_ALLOW：漏这条映射的症状是
    /// 「config.json 配了却没生效」，且没有任何报错（与 tools_allow 同款静默失效）。
    #[test]
    fn bash_allow_maps_to_env_with_sentinel() {
        let _guard = crate::config::env_lock();
        let tmp = std::env::temp_dir().join("ra-bash-allow-test.json");
        let keys = ["BASH_COMMAND_ALLOW", "CONFIG_FILE"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::fs::write(&tmp, r#"{"agent":{"bash_allow":[" python scripts/board.py ","curl -s http://127.0.0.1:8710/api/instances"]}}"#).unwrap();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::remove_var("BASH_COMMAND_ALLOW");
        let _ = apply_config_file_to_env();
        assert_eq!(
            std::env::var("BASH_COMMAND_ALLOW").unwrap(),
            "python scripts/board.py,curl -s http://127.0.0.1:8710/api/instances"
        );
        std::fs::write(&tmp, r#"{"agent":{"bash_allow":[]}}"#).unwrap();
        let _ = apply_config_file_to_env();
        assert_eq!(std::env::var("BASH_COMMAND_ALLOW").unwrap(), "-");
        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// v0.2.11 回归锁：子窗（带 REACT_INSTANCE_NAME）缺 tools_allow 是 copy_config_without_persona
    /// 的刻意设计，启动时一个字节都不能改，也不能留 .bak- 备份。主窗语义由上面四条测试守住。
    #[test]
    fn migrate_skips_child_instance() {
        let _guard = env_lock();
        let dir = std::env::temp_dir().join(format!("rsi-migrate-child-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let original = r#"{"agent":{"max_rounds":8}}"#; // 无 tools_allow
        std::fs::write(&path, original).unwrap();

        let saved_cfg = std::env::var_os("CONFIG_FILE");
        let saved_inst = std::env::var_os("REACT_INSTANCE_NAME");
        std::env::set_var("CONFIG_FILE", &path);
        std::env::set_var("REACT_INSTANCE_NAME", "ws-a");

        migrate_config_file_for_allowlists("0.2.11");

        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "子窗 config 一个字节都不能变");
        let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".bak-")).collect();
        assert!(backups.is_empty(), "子窗不该产生备份: {backups:?}");

        match saved_cfg { Some(v) => std::env::set_var("CONFIG_FILE", v), None => std::env::remove_var("CONFIG_FILE") }
        match saved_inst { Some(v) => std::env::set_var("REACT_INSTANCE_NAME", v), None => std::env::remove_var("REACT_INSTANCE_NAME") }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 双模式预设形状：solo 无调度人格/无 bash 白名单/无 dispatch_agent，但带写文件工具；
    /// dispatch 保持原收窄清单。
    #[test]
    fn mode_presets_shape() {
        let solo = mode_preset("solo").unwrap();
        assert!(solo.prompt.is_none(), "solo 不挂调度台模板");
        assert!(solo.bash_allow.is_none(), "solo bash 不设前缀白名单");
        assert!(solo.tools_allow.contains(&"write_file") && solo.tools_allow.contains(&"edit_file"));
        assert!(!solo.tools_allow.contains(&"dispatch_agent"), "solo 不应有 dispatch_agent");
        let disp = mode_preset("dispatch").unwrap();
        assert_eq!(disp.prompt, Some(DISPATCH_PROMPT));
        assert!(disp.tools_allow.contains(&"dispatch_agent"));
        assert!(disp.bash_allow.is_some());
        assert!(mode_preset("nope").is_none());
        assert_eq!(normalize_mode("SOLO"), Some(MODE_SOLO));
    }

    /// 老配置推断：有调度人格或 dispatch_agent 工具 → dispatch；否则 solo（改造前单 agent 行为）。
    #[test]
    fn mode_from_config_infers_legacy() {
        let disp = json!({"prompt": DISPATCH_PROMPT, "tools_allow": ["read_file"]});
        assert_eq!(mode_from_config(&disp), MODE_DISPATCH);
        let by_tool = json!({"tools_allow": ["read_file", "dispatch_agent"]});
        assert_eq!(mode_from_config(&by_tool), MODE_DISPATCH);
        let plain = json!({"tools_allow": ["read_file", "write_file"]});
        assert_eq!(mode_from_config(&plain), MODE_SOLO);
        let explicit = json!({"mode": "solo", "prompt": DISPATCH_PROMPT});
        assert_eq!(mode_from_config(&explicit), MODE_SOLO, "显式 mode 优先");
    }

    /// solo 模式迁移：只补 solo 干活工具集，绝不补调度台 bash 白名单（否则单 agent 跑不了普通命令）。
    #[test]
    fn migrate_solo_does_not_seed_dispatch_bash_allow() {
        let cfg = json!({"agent": {"mode": "solo"}});
        let (out, injected) = migrate_config_for_allowlists(&cfg);
        assert_eq!(injected, vec![("tools_allow", SOLO_TOOLS_ALLOW.len())]);
        assert!(out["agent"].get("bash_allow").is_none(), "solo 不得注入 bash_allow");
        assert!(out["agent"]["tools_allow"].as_array().unwrap().iter().any(|v| v == "write_file"));
        // 老配置（无 mode）保持原出厂收窄行为
        let (legacy, inj2) = migrate_config_for_allowlists(&json!({"agent": {}}));
        assert_eq!(inj2, vec![("tools_allow", DEFAULT_TOOLS_ALLOW.len()), ("bash_allow", DEFAULT_BASH_ALLOW.len())]);
        assert!(legacy["agent"].get("bash_allow").is_some());
    }

    /// 模式切换热应用：solo 清掉 PROMPT / BASH_COMMAND_ALLOW；dispatch 写回预设。
    #[test]
    fn apply_mode_env_switches_and_clears() {
        let _guard = env_lock();
        let keys = ["AGENT_MODE", "PROMPT", "AGENT_TOOLS_ALLOW", "BASH_COMMAND_ALLOW"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        apply_mode_env("dispatch").unwrap();
        assert_eq!(std::env::var("PROMPT").unwrap(), DISPATCH_PROMPT);
        assert!(std::env::var("BASH_COMMAND_ALLOW").is_ok());
        assert!(std::env::var("AGENT_TOOLS_ALLOW").unwrap().contains("dispatch_agent"));
        apply_mode_env("solo").unwrap();
        assert!(std::env::var("PROMPT").is_err(), "solo 必须清掉 PROMPT");
        assert!(std::env::var("BASH_COMMAND_ALLOW").is_err(), "solo 必须清掉 bash 白名单");
        assert!(!std::env::var("AGENT_TOOLS_ALLOW").unwrap().contains("dispatch_agent"));
        assert_eq!(std::env::var("AGENT_MODE").unwrap(), "solo");
        for (k, v) in saved {
            match v { Some(val) => std::env::set_var(k, val), None => std::env::remove_var(k) }
        }
    }

    /// 启动期：config.json 显式 mode=solo 时，即使文件里还留着旧的调度人格/白名单也按 solo 生效。
    #[test]
    fn startup_applies_explicit_solo_mode() {
        let _guard = env_lock();
        let tmp = std::env::temp_dir().join(format!("ra-mode-solo-{}.json", std::process::id()));
        let keys = ["CONFIG_FILE", "AGENT_MODE", "PROMPT", "AGENT_TOOLS_ALLOW", "BASH_COMMAND_ALLOW", "REACT_INSTANCE_NAME"];
        let saved: Vec<(String, Option<String>)> = keys.iter().map(|k| (k.to_string(), std::env::var(k).ok())).collect();
        std::fs::write(&tmp, json!({"agent": {
            "mode": "solo",
            "prompt": DISPATCH_PROMPT,
            "tools_allow": DEFAULT_TOOLS_ALLOW,
            "bash_allow": DEFAULT_BASH_ALLOW,
        }}).to_string()).unwrap();
        std::env::set_var("CONFIG_FILE", &tmp);
        std::env::remove_var("REACT_INSTANCE_NAME");
        let _ = apply_config_file_to_env();
        assert_eq!(std::env::var("AGENT_MODE").unwrap(), "solo");
        assert!(std::env::var("PROMPT").is_err(), "solo 启动后不应有调度台 PROMPT");
        assert!(std::env::var("BASH_COMMAND_ALLOW").is_err(), "solo 启动后不应有 bash 白名单");
        assert!(!std::env::var("AGENT_TOOLS_ALLOW").unwrap().contains("dispatch_agent"));
        for (k, v) in saved {
            match v { Some(val) => std::env::set_var(k, val), None => std::env::remove_var(k) }
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
