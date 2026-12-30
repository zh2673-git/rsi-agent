//! AgentLoopConfig（E3，第三轮审计）：运行参数单点收编。
//!
//! 目标（对应审计 E3/D4）：
//! 1. **单一解析点**——原先散落 6 个文件、15 处 `std::env::var` 直读，全部收拢到
//!    `from_env()`（每次 chat 开始解析一份快照，Web 配置中心热通道语义不变：改 env
//!    下轮对话即生效）；
//! 2. **warn-on-invalid**——原先 `unwrap_or(default)` 静默回退（拼错键名 = 无声用缺省），
//!    现在解析失败显式 warn 并回退，消除静默偏差；
//! 3. **typed 快照**——调用方拿 `&AgentLoopConfig`，不再各自摸 env。
//!
//! 不收编（保持直读，均有明确理由）：`WORKSPACE_ROOT`（系统边界，非 agent 可调项）、
//! `LLM_PROVIDER`（由 from_env 消费用于窗口判定，但 provider 本身属 llm-adapter 配置）、
//! `CONFIG_FILE` + 密钥 env（secrets.rs 安全域，独立 mtime 刷新机制，见该文件）。

use std::time::Duration;

/// 工具能力锚点（**代码根**）：看板 / 画像 CLI 住在代码根的 `scripts/` 下，
/// 不在用户项目目录里。`WORKSPACE_ROOT` 是用户项目——「新窗口」的全部意义就是
/// 把它换成别的目录，因此**不能**拿它定位工具。
///
/// 这是一处「能力挂错宿主」的缺陷，不是「项目里正好没这个脚本」：
/// 主窗口里 WORKSPACE_ROOT 恰好等于代码根，三处门控（board_ctx / profile_ctx /
/// skills）探测成功；用户一开「新窗口」绑到自己的项目，WORKSPACE_ROOT 变成项目目录，
/// 探测全部失败 → 提示词里看板段整段消失、CLI 也调不到 →
/// **子窗口的看板永远收不到任务**（用户实测现象）。
///
/// 与 `host::config::rsi_home` 同源（agent-loop 不依赖 host crate），改一侧必须改另一侧。
///
/// 判定顺序：
///   1. `RSI_HOME`（子实例由 instances.rs 显式传入；测试靠它隔离）
///   2. `WORKSPACE_ROOT` 及其祖先——仅当其中真有 `scripts/` 下的 CLI
///      （兼容「把检出当工作区直接跑」的既有形态）
///   3. 从 exe 与 cwd 向上找含 CLI 的祖先目录
///
/// 不写死编译期路径：编进宿主二进制后 `CARGO_MANIFEST_DIR` 指向构建机源码目录，
/// 发布形态下并不存在；运行时 exe / cwd 附近才是可靠锚点。
pub(crate) fn rsi_home() -> Option<std::path::PathBuf> {
    fn has_cli(p: &std::path::Path) -> bool {
        p.join("scripts").join("board.py").is_file()
            || p.join("scripts").join("profile.py").is_file()
    }
    if let Some(v) = std::env::var_os("RSI_HOME") {
        let p = std::path::PathBuf::from(v);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    if let Some(ws) = std::env::var_os("WORKSPACE_ROOT") {
        let ws = std::path::PathBuf::from(ws);
        for anc in ws.ancestors() {
            if has_cli(anc) {
                return Some(anc.to_path_buf());
            }
        }
    }
    let mut seeds: Vec<std::path::PathBuf> = Vec::new();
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
}

/// 当前工作区根（`WORKSPACE_ROOT` env，缺省 cwd）。
///
/// 与 `rsi_home()` 严格区分：后者是**代码根**（`scripts/board.py` 所在，能力锚点），
/// 本函数是**用户项目目录**（工具读写、offload 落盘、请求快照所在）。
pub(crate) fn workspace_root() -> std::path::PathBuf {
    std::env::var_os("WORKSPACE_ROOT")
        .map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 会消费 `num_ctx` 的本地窗口型 provider（显存受限，常需调小窗口换速度）。
const LOCAL_WINDOW_PROVIDERS: [&str; 1] = ["ollama"];

/// agent-loop 运行参数快照（每次 chat 开始时从 env 解析一份）。
#[derive(Debug, Clone)]
pub(crate) struct AgentLoopConfig {
    /// 生效轮次上限（MAX_ROUNDS 缺省 = 构造参数）。
    pub max_rounds: usize,
    /// 单次发送工作集条数上限（HISTORY_LIMIT，0=无限制）。
    pub history_limit: usize,
    /// 压缩触发条数闸（COMPACT_TRIGGER，0=禁用）。
    pub compact_trigger: usize,
    /// 压缩保留最近条数目标（COMPACT_KEEP，缺省 10）。
    /// 实际保留窗口由 compaction.rs::choose_keep 决定：至少覆盖最近一个完整工具组，
    /// 且按尾部 token 估算不超过工作集预算的 15%（budget=0 时只按条数）。
    pub compact_keep: usize,
    /// 压缩摘要硬上限 token（COMPACT_SUMMARY_TOKENS，缺省 1500，0=不截断）。
    /// 实测 P0 版 prompt 的「1500-2500 tokens」约束不住模型（均值 6,966 / 最长 10,550），
    /// 必须由代码截断（compaction.rs::cap_summary 按小节权重保留 PENDING 优先）。
    pub compact_summary_tokens: usize,
    /// A5：压缩触发轮次闸（COMPACT_TRIGGER_ROUNDS，0=禁用）——同回合内已经跑了多少轮，
    /// 超过阈值就允许压缩一次旧史（旧行为只在回合开头压一次，长回合内工作集只增不减）。
    pub compact_trigger_rounds: usize,
    /// A5：压缩触发时间闸（COMPACT_TRIGGER_SECS，0=禁用）——距上次压缩超过此秒数则再压一次。
    pub compact_trigger_secs: u64,
    /// 连续只读工具调用达到此次数 → 注入一次「停止勘察、立即写入」提醒（READ_ONLY_NUDGE_AFTER，
    /// 缺省 30，0=禁用）。实测 b8：664 次 read_file / 72 分钟 0 写入，每 ~25 次调用被压缩重置；
    /// 软提醒不中止回合，之后按 2 倍退避再提醒（30/90/210/...）。
    pub read_only_nudge_after: usize,
    /// 连续无产出工具调用硬上限（READ_ONLY_STOP_AFTER，缺省 120，0=禁用）。
    ///
    /// 与 `read_only_nudge_after` 的区别：提醒只是软提示，模型可以无视（实测一条 501 轮的
    /// 只读扫描回合里出现了 1,543 次提醒请求、仍持续 501 轮）。达到本阈值后转入**强制收敛轮**：
    /// 剥掉工具、只允许交最终结论/进度报告，成果保留、不丢工作。应大于提醒阈值（如 4×）。
    pub read_only_stop_after: usize,
    /// 单回合工具轮次软上限（TURN_ROUND_LIMIT，缺省 150，0=禁用）。
    ///
    /// 与 `max_rounds`（硬错误）不同：达到本阈值后转入强制收敛轮，保留成果、要求交最终报告。
    /// 为什么需要独立于只读熔断：实测一条 501 轮的单回合并非全程只读（间隙有少量写入重置了
    /// 只读计数），只读熔断无法截住它；按「回合轮次」兜底才能覆盖这类写入+扫描混合长回合。
    /// 150 轮配合并发 batching 可覆盖约 600 次工具调用，足够绝大多数单回合任务。
    pub turn_round_limit: usize,
    /// 工具结果回喂上限字符（TOOL_RESULT_LIMIT，0=禁用）。
    pub tool_result_limit: usize,
    /// 工具结果 offload 阈值字符（TOOL_OFFLOAD_CHARS，缺省 8000，0=关闭）。
    ///
    /// 超过阈值的工具结果完整落盘到 `.rsi/offload/<session>/<call_id>.txt`，回喂文本
    /// 只留节选并在开头标注存盘路径——模型需要原文时用 `read_file` 按路径读回。
    /// 与 `tool_result_limit` 的区别：后者是「截断丢弃」，这里是「截断但可寻址」。
    pub tool_offload_chars: usize,
    /// 文本附件内嵌上限字符（TEXT_ATTACH_LIMIT，0=禁用）。
    pub text_attach_limit: usize,
    /// 单次 chat 墙钟预算（CHAT_BUDGET_SECS，None=禁用）。
    pub budget: Option<Duration>,
    /// 单次 chat token 预算（CHAT_TOKEN_BUDGET，None=禁用）。
    pub token_budget: Option<u64>,
    /// 单次 chat 的 credits 上限（CHAT_CREDIT_BUDGET，None=禁用，A2）。
    ///
    /// 与 `token_budget` 同一条成本闸，但单位是 provider 的 **credits**：
    /// `credits ≈ 1.020e-05×in + 3.260e-06×cache_read + 1.223e-04×out`（见 budget.rs 注释），
    /// token 口径把三者同权，和真实账单对不上。语义 = **当日** credits 上限：
    /// 可读本地用量账本时先用「上限 − 今日已花」得到本 chat 可用额度；读不到 fail-open。
    pub credit_budget: Option<f64>,
    /// LLM 瞬态重试次数（LLM_RETRY_ATTEMPTS）。
    pub retry_attempts: u32,
    /// 重试退避基数毫秒（LLM_RETRY_BASE_MS）。
    pub retry_base_ms: u64,
    /// 模型上下文窗口 token（LLM_CONTEXT_TOKENS，仅本地窗口型 provider 生效，0=禁用）。
    pub context_window: usize,
    /// 云端 provider 的**工作集 token 闸**（CTX_BUDGET_TOKENS，0=禁用）。
    ///
    /// 为什么需要它（与 LLM_CONTEXT_TOKENS 是两件事）：后者是「模型真实窗口」，
    /// 只对本地窗口型 provider（ollama）有意义——云端 API 的窗口由服务端管，
    /// 本地填一个数反而会误压历史。但**工作集上限**是我们自己的策略，与 provider 无关：
    /// 长会话里历史每轮全量重发，成本按 O(N²) 涨（实测单会话 371 轮累计
    /// cache_read 47.3M）。没有这个闸，压缩只能靠 COMPACT_TRIGGER 的**条数**
    /// （且只在 chat 开头判一次），条数与 token 量不同步——一条 8K 字符的工具结果
    /// 顶得上一百条短消息。
    ///
    /// 缺省 64K（0.3.4 统一收紧）：① 估算改为 3 字符/token 后，64K 估算 ≈ 真实 ~60K，
    /// 避开实测的「~50-58K 后缓存命中归零」断崖（12-23 实测 13-14 点 20.4M 输入全价）；
    /// ② 旧工具结果折叠改为「总量受控」后压缩输入显著变小，不再出现 b8 那种
    /// 「64K 下每 ~25 次调用压缩一次 / 37 次压缩占 31% 墙钟」；③ 保留窗口按预算 15% 封顶
    /// （compaction.rs::KEEP_BUDGET_PCT）保证不会因尾巴过大反复触发。
    pub ctx_budget_tokens: usize,
    /// 流式旁路目录（AGENT_STREAM_DIR；None=无流式）。
    pub stream_dir: Option<std::path::PathBuf>,
    /// 产物输出目录（AGENT_OUTPUT_DIR，工作区内相对路径）。
    pub output_dir: String,
    /// 系统提示词整体覆盖（AGENT_SYSTEM_PROMPT）。
    pub system_prompt_override: Option<String>,
    /// 技能白名单（AGENT_SKILLS_ALLOW，逗号分隔）。
    ///
    /// 语义是「共享池 + 收窄视图」：技能目录只有一份（`SKILLS_DIR` 全进程共享，
    /// host 侧 `spawn_self` 刻意不传该变量），本字段只决定这个 agent **看得见 /
    /// 装得进**池里的哪几个。`None` = 不限制；`Some(vec![])` = 一个都不许
    /// （空集与「未配置」语义相反，故空集用哨兵 `-` 表达，见 `parse_name_list`）。
    pub skills_allow: Option<Vec<String>>,
    /// 工具白名单（AGENT_TOOLS_ALLOW，逗号分隔）——三态语义与 `skills_allow` 完全一致
    /// （共用 `parse_name_list`）。
    ///
    /// 为什么单有技能白名单还不够：技能白名单只决定「装哪个技能」，而 tools 插件本身就有
    /// 十件内置工具（bash / write_file / publish …），且一个技能装进来常带 1-3 件工具。
    /// 「这个 agent 只读不写」这类角色约束只能落在工具这一层。`None` = 不限制。
    pub tools_allow: Option<Vec<String>>,
    /// 跨 agent 派活的最大深度（AGENT_MAX_CALL_DEPTH，缺省 2）。
    ///
    /// `call_agent` 让一个 agent 把活交给**另一个 agent 实例**（不同端口、不同人格、
    /// 可能不同模型），对方跑完一整轮再把 `answer` 回传。这条链必须设上限：
    /// A→B→C→A 就是活锁，而每次跳转都带着一份完整的工作集与预算。
    /// 深度 0 = 顶层用户回合，每次派活 +1，超过本值即 K400（不重试——重试只会更深）。
    ///
    /// 为什么缺省是 2 而不是 1：1 会让「主 agent → 专业 agent」就已经到顶，
    /// 专业 agent 连「问一下另一个专业的同事」都做不到；2 允许一跳再一跳，
    /// 而 3 层以上的委派在实测里几乎总是「没想清楚该谁做」。
    pub max_call_depth: usize,
    /// 角色（AGENT_ROLE）：一行人格描述，作为系统提示词的最低优先来源。
    ///
    /// 与 `system_prompt_override` 的分工：override 是「整段提示词原文」，适合运维钉死；
    /// role 是「这个 agent 是谁」的一句话，适合群聊里区分「前端 agent / 后端 agent」。
    /// 两者都算「人格已钉死」（见 `chat.rs` 的 `persona_pinned`）：钉了人格就不该再被
    /// 追加本机状态（看板/画像/记忆），否则同一句 role 在不同机器上表现不同。
    pub role: Option<String>,
    /// 人格提示词文件（AGENT_SYSTEM_PROMPT_FILE）：从文件读整段提示词。
    ///
    /// 优先级在 `system_prompt_override` 之下、`role` 之上。存在理由：多 agent 的人格
    /// 是**要进 git 的资产**，而 env 里塞整段提示词既不能 diff 也不能 review。
    /// 文件读不到时**不静默**——warn 并回落到 `role`，让「配了但没生效」至少留痕。
    pub system_prompt_file: Option<std::path::PathBuf>,
    /// 关闭技能附录（AGENT_SKILLS_APPENDIX=off）。
    ///
    /// 为什么需要独立开关：附录长度取决于本机状态（技能池里有几个技能、看板上有几件
    /// 在办任务），而按预算精确断言的用例（token 闸那一组，预算 301）必须可预期。
    /// 旧做法是「设了 `AGENT_SYSTEM_PROMPT` 就顺带不注入附录」，那让「钉死人格」与
    /// 「关掉附录」成了同一件事——多专业 agent 的常态恰恰是「人格由 role 定、技能由
    /// 白名单收窄」，两者必须能并存。故附录改由本开关独立控制。
    pub skills_appendix_off: bool,
    /// 具名提示词模板（PROMPT，经 assets 解析）。
    pub prompt_template: Option<String>,
    /// 无进展熔断：同一工具**同参数连续重复**达到此次数即熔断（NO_PROGRESS_REPEAT_LIMIT，
    /// 缺省 4，0=禁用）。只统计连续重复（工具或参数一变即清零），不惩罚「换参重试」。
    /// P2 提速：默认启用 4——同一调用连发 4 次说明模型卡在空转，继续跑只烧钱；
    /// 阈值 <=3 会误伤合法短脚本（如每轮同参 calculator），故取 4。
    pub no_progress_repeat_limit: usize,
    /// 上下文自动交接（handoff）次数上限（CTX_HANDOFF_LIMIT，缺省 3，0=禁用）。
    ///
    /// 触发条件：① 工作集估算超出工作集预算；② 输出预算被推理 token 吃光、
    /// 且已经续写过一次仍为空。命中即把「还在干什么」压成确定性摘要、清空工作集、
    /// **继续跑**——而不是像旧实现那样 return K502 让整轮工作作废。
    /// 有上限是刻意的：交接是救命手段，不是常态；连续交接说明任务本身已不适合
    /// 单个上下文，此时停下来把原因告诉用户才是对的。
    pub ctx_handoff_limit: usize,
}

fn env_trim(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// 解析数值 env：非法值 **warn 后回退缺省**（消灭 unwrap_or 静默偏差）。
fn env_num<T: std::str::FromStr + std::fmt::Debug>(key: &str, default: T, what: &str) -> T {
    let Some(raw) = env_trim(key) else {
        return default;
    };
    match raw.parse::<T>() {
        Ok(n) => n,
        Err(_) => {
            tracing::warn!(target: crate::ID, "配置 {key}={raw:?} 非法（{what}），回退缺省 {default:?}——请检查 config.json agent 段");
            default
        }
    }
}

/// 解析逗号分隔的名字白名单（`AGENT_SKILLS_ALLOW` / `AGENT_TOOLS_ALLOW` 共用）。
///
/// 三态语义，**空串不能表示空集**：
/// - 未设 → `None`（不限制）；
/// - `"-"` → `Some(vec![])`（一个都不许，收窄到空）；
/// - `"a,b"` → `Some(vec!["a","b"])`。
///
/// 之所以要哨兵：`env_trim` 会把空串滤成 `None`，于是「配置成空列表」与「根本没配」
/// 会撞成同一个值——而这两者的后果完全相反（前者让 agent 变成哑巴，后者放开全池）。
/// 静默二选一是配置项最不该有的行为。
///
/// 技能白名单与工具白名单共用同一个解析器是刻意的：两者的边界语义**必须完全一致**
/// （空集是危险默认值，只由显式哨兵触发）。各写一份的后果是「技能收窄生效、工具收窄
/// 放开」这类不对称失效，而它在设置面板里看不出来——两个键长得一模一样。
pub(crate) fn parse_name_list(key: &str) -> Option<Vec<String>> {
    let raw = std::env::var(key).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "-" {
        return Some(Vec::new());
    }
    let list: Vec<String> = trimmed
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // `" , ,"` 这类只含分隔符的值按「未配置」处理，而不是「空集」——
    // 空集是个危险默认值，只应由显式哨兵触发。
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

fn secs_opt(v: f64) -> Option<Duration> {
    if v <= 0.0 {
        None
    } else {
        Duration::try_from_secs_f64(v).ok()
    }
}

fn num_opt(v: u64) -> Option<u64> {
    (v > 0).then_some(v)
}

impl AgentLoopConfig {
    /// 每次 chat 开始解析一份快照（`base_max_rounds` = 构造参数，作为 MAX_ROUNDS 缺省）。
    pub fn from_env(base_max_rounds: usize) -> Self {
        let provider = std::env::var("LLM_PROVIDER").unwrap_or_default();
        let local_window = LOCAL_WINDOW_PROVIDERS.contains(&provider.as_str());
        let context_window = if local_window {
            env_num("LLM_CONTEXT_TOKENS", 0usize, "上下文窗口 token")
        } else {
            0 // 云端 API 窗口由服务端管理：禁用 token 闸、不下发 num_ctx（L7）
        };
        Self {
            max_rounds: env_num("MAX_ROUNDS", base_max_rounds.max(1), "最大轮数"),
            history_limit: env_num("HISTORY_LIMIT", 0usize, "单次发送条数上限"),
            // P0 prompt caching（0.3.6）：条数闸缺省禁用（0）——只按 token 预算触发压缩，
            // 避免长会话在远低于预算时因条数重写历史前缀、打断前缀缓存。
            compact_trigger: env_num("COMPACT_TRIGGER", 0usize, "压缩触发条数"),
            compact_keep: env_num("COMPACT_KEEP", 10usize, "压缩保留条数"),
            compact_summary_tokens: env_num("COMPACT_SUMMARY_TOKENS", 1500usize, "压缩摘要硬上限 token"),
            // A5：轮次/时间闸（0=禁用）。默认关闭：只按 token 预算触发，行为与旧版一致。
            compact_trigger_rounds: env_num("COMPACT_TRIGGER_ROUNDS", 0usize, "压缩触发轮次闸"),
            compact_trigger_secs: env_num("COMPACT_TRIGGER_SECS", 0u64, "压缩触发时间闸秒"),
            read_only_nudge_after: env_num("READ_ONLY_NUDGE_AFTER", 30usize, "连续只读工具调用提醒阈值"),
            read_only_stop_after: env_num("READ_ONLY_STOP_AFTER", 120usize, "连续只读工具调用强制收敛阈值"),
            turn_round_limit: env_num("TURN_ROUND_LIMIT", 150usize, "单回合工具轮次软上限"),
            tool_result_limit: env_num("TOOL_RESULT_LIMIT", crate::DEFAULT_TOOL_RESULT_CHARS, "工具结果回喂上限"),
            tool_offload_chars: env_num("TOOL_OFFLOAD_CHARS", crate::DEFAULT_TOOL_OFFLOAD_CHARS, "工具结果 offload 阈值"),
            text_attach_limit: env_num("TEXT_ATTACH_LIMIT", crate::DEFAULT_TEXT_ATTACH_CHARS, "文本附件内嵌上限"),
            // 缺省 0 = 不设墙钟上限：agent 该不该停由「任务是否做完」决定，不由秒表决定。
            // 需要硬上限的用户在 config.json / 设置面板显式填秒数（>0 才生效）。
            budget: secs_opt(env_num("CHAT_BUDGET_SECS", 0.0f64, "chat 墙钟预算秒")),
            token_budget: num_opt(env_num("CHAT_TOKEN_BUDGET", 0u64, "chat token 预算")),
        // A2：credits 上限（0 = 禁用）。解析走 f64（credits 是小数账）。
        credit_budget: {
            let v = env_num("CHAT_CREDIT_BUDGET", 0.0f64, "chat credits 预算");
            if v > 0.0 { Some(v) } else { None }
        },
// provider(openai_compat) 已有网关换号重试层；agent-loop 整轮重试默认降到 1，
            // 避免 3x5=15 次上游重试叠加把 CPU/风扇打满。LLM_RETRY_ATTEMPTS 可覆盖。
            retry_attempts: env_num("LLM_RETRY_ATTEMPTS", 1u32, "瞬态重试次数").min(6),
            retry_base_ms: env_num("LLM_RETRY_BASE_MS", 500u64, "重试退避基数毫秒"),
            context_window,
            // 0.3.9：默认 96K。实测 64K 在 66K/76K 就触发压缩，而缓存命中的 cache_read
            // 单价极低（约为非缓存 input 的 2%），提前压缩反而付出摘要调用 + 前缀重建冷启动；
            // 96K 下普通任务可全程不压缩，真正超长会话才压一次。
            ctx_budget_tokens: env_num("CTX_BUDGET_TOKENS", 98304usize, "工作集 token 闸"),
            stream_dir: std::env::var_os("AGENT_STREAM_DIR")
                .map(std::path::PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty()),
            output_dir: env_trim("AGENT_OUTPUT_DIR").unwrap_or_else(|| "outputs".into()),
            system_prompt_override: env_trim("AGENT_SYSTEM_PROMPT"),
            skills_allow: parse_name_list("AGENT_SKILLS_ALLOW"),
            tools_allow: parse_name_list("AGENT_TOOLS_ALLOW"),
            max_call_depth: env_num("AGENT_MAX_CALL_DEPTH", 2usize, "跨 agent 派活深度上限"),
            // 角色：一行人格描述。空白串按「未配置」处理（`env_trim` 已滤空）。
            role: env_trim("AGENT_ROLE"),
            // 人格文件：空串过滤掉，否则 `PathBuf::from("")` 会变成「读当前目录」并报一个
            // 让人摸不着头脑的 IsADirectory 错。
            system_prompt_file: env_trim("AGENT_SYSTEM_PROMPT_FILE")
                .map(std::path::PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty()),
            // 关闭附录：任何非 "off"/"0"/"false" 以外的值都按「开」处理（附录是缺省行为）。
            skills_appendix_off: env_trim("AGENT_SKILLS_APPENDIX")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
                .unwrap_or(false),
            prompt_template: env_trim("PROMPT"),
            no_progress_repeat_limit: env_num("NO_PROGRESS_REPEAT_LIMIT", 4usize, "无进展同参重复阈值"),
            ctx_handoff_limit: env_num("CTX_HANDOFF_LIMIT", 3usize, "上下文自动交接次数上限"),
        }
    }

    /// 人格是否已钉死：override / 人格文件 / role 任一存在即为真。
    ///
    /// 为什么把这三者归为一类：它们都在回答「这个 agent 是谁」，且都由运维显式配置。
    /// 钉了人格之后，`chat.rs` 就不再往提示词里追加看板引用、习惯画像、记忆时间轴——
    /// 这三段的内容取决于**本机状态**（画像里有多少条观察、手上几个在办任务），
    /// 会让同一份 role 在不同机器上表现不同，也会让按预算精确断言的用例不可预期。
    ///
    /// 注意 `system_prompt_file` 也算「钉死」，即使文件暂时读不到：用户的意图已经表达，
    /// 静默当没配过会让「配了不生效」变成「配了当没配」。文件读失败由
    /// `resolve_system_prompt` warn 出来。
    pub fn persona_pinned(&self) -> bool {
        self.system_prompt_override.is_some() || self.system_prompt_file.is_some() || self.role.is_some()
    }

    /// 发送预算：窗口 × 0.7（预留输出与工具 schema）；窗口 0 → 预算 0（闸禁用）。
    pub fn ctx_budget(&self) -> usize {
        if self.context_window == 0 {
            0
        } else {
            (self.context_window as f64 * 0.7) as usize
        }
    }

    /// **工作集 token 闸**（压缩用）：本地窗口型 provider 用「窗口 × 0.7」；
    /// 云端 provider 用 `CTX_BUDGET_TOKENS`（缺省 64K，0=禁用）。
    ///
    /// 与 `ctx_budget()` 分开是刻意的：后者驱动 `tighten_for_context`——超了就
    /// **减半窗口并可能直接报错中止**（发送前的硬收紧），对云端放开风险太大。
    /// 本函数只驱动 `maybe_compact` 的 token 闸（超了就摘要旧史，不中止）。
    ///
    /// 为什么云端也需要闸（实测依据）：长会话里历史每轮全量重发，成本 O(N²) 涨——
    /// 实测单会话 371 轮累计 cache_read 47.3M，而当日 **77.1%** 的 credits 来自
    /// cache_read。没有这个闸，压缩只能靠 COMPACT_TRIGGER 的条数（40）且只在 chat
    /// 开头判一次；条数与 token 量不同步（一条 8K 字符工具结果 ≈ 一百条短消息）。
    pub fn workset_budget(&self) -> usize {
        if self.context_window > 0 {
            return (self.context_window as f64 * 0.7) as usize;
        }
        self.ctx_budget_tokens
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }

    /// L7 回归（自 context.rs 迁入）：窗口值仅本地窗口型 provider 生效；
    /// 非法值 warn 后回退缺省（E3：消灭静默回退）。
    #[test]
    fn window_only_applies_to_local_window_providers() {
        let _g = env_lock().lock().unwrap();
        let (prov, tok) = (std::env::var("LLM_PROVIDER").ok(), std::env::var("LLM_CONTEXT_TOKENS").ok());

        std::env::set_var("LLM_PROVIDER", "openai");
        std::env::set_var("LLM_CONTEXT_TOKENS", "8192");
        let cfg = AgentLoopConfig::from_env(8);
        assert_eq!(cfg.context_window, 0, "云端 provider 不消费窗口：token 闸禁用");
        assert_eq!(cfg.ctx_budget(), 0);

        std::env::set_var("LLM_PROVIDER", "ollama");
        let cfg = AgentLoopConfig::from_env(8);
        assert_eq!(cfg.context_window, 8192, "ollama 读窗口值");
        assert_eq!(cfg.ctx_budget(), 5734); // 8192 × 0.7

        std::env::set_var("LLM_CONTEXT_TOKENS", "0");
        assert_eq!(AgentLoopConfig::from_env(8).context_window, 0, "0=禁用（向后兼容）");

        // E3：非法值不再静默——解析失败回退缺省（0=禁用），由 warn 记录
        std::env::set_var("LLM_CONTEXT_TOKENS", "not-a-number");
        assert_eq!(AgentLoopConfig::from_env(8).context_window, 0, "非法值回退缺省");

        std::env::remove_var("LLM_CONTEXT_TOKENS");
        assert_eq!(AgentLoopConfig::from_env(8).context_window, 0, "缺省=禁用");

        match prov {
            Some(v) => std::env::set_var("LLM_PROVIDER", v),
            None => std::env::remove_var("LLM_PROVIDER"),
        }
        match tok {
            Some(v) => std::env::set_var("LLM_CONTEXT_TOKENS", v),
            None => std::env::remove_var("LLM_CONTEXT_TOKENS"),
        }
    }

    /// 墙钟缺省必须是「不限」：agent 停不停由任务是否做完决定，不由秒表决定。
    /// 曾经缺省 900s，长任务（压 64MB 安装包）必然被腰斩，用户看到的就是「一会儿就停」。
    #[test]
    fn budget_defaults_to_unlimited() {
        let _g = env_lock().lock().unwrap();
        let saved = std::env::var("CHAT_BUDGET_SECS").ok();

        std::env::remove_var("CHAT_BUDGET_SECS");
        assert!(AgentLoopConfig::from_env(8).budget.is_none(), "缺省=不限");

        std::env::set_var("CHAT_BUDGET_SECS", "0");
        assert!(AgentLoopConfig::from_env(8).budget.is_none(), "显式 0 也是不限");

        std::env::set_var("CHAT_BUDGET_SECS", "3600");
        assert_eq!(AgentLoopConfig::from_env(8).budget.map(|d| d.as_secs()), Some(3600), "正数生效");

        match saved {
            Some(v) => std::env::set_var("CHAT_BUDGET_SECS", v),
            None => std::env::remove_var("CHAT_BUDGET_SECS"),
        }
    }

    /// P4c 回归：无进展同参重复阈值 env 解析——缺省 0（禁用），正整数生效，非法值 warn 回退。
    #[test]
    fn no_progress_repeat_limit_env_parsing() {
        let _g = env_lock().lock().unwrap();
        let saved = std::env::var("NO_PROGRESS_REPEAT_LIMIT").ok();

        std::env::remove_var("NO_PROGRESS_REPEAT_LIMIT");
        assert_eq!(AgentLoopConfig::from_env(8).no_progress_repeat_limit, 4, "缺省 4（P2 启用）");

        std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", "5");
        assert_eq!(AgentLoopConfig::from_env(8).no_progress_repeat_limit, 5, "正整数生效");

        std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", "not-a-number");
        assert_eq!(AgentLoopConfig::from_env(8).no_progress_repeat_limit, 4, "非法值回退缺省");

        match saved {
            Some(v) => std::env::set_var("NO_PROGRESS_REPEAT_LIMIT", v),
            None => std::env::remove_var("NO_PROGRESS_REPEAT_LIMIT"),
        }
    }

    /// `agent.prompt`（PROMPT 具名模板）**不是**人格钉死项——这是选它做「随包调度人格」
    /// 的唯一理由，也是最容易被后人「顺手补全」改坏的一条：
    ///
    /// `persona_pinned()` 为真时 `chat.rs` 会清空看板引用 / 习惯画像 / 记忆时间轴
    /// （那三段是本机状态，钉了人格就不该追加）。如果把 `prompt_template` 也归进
    /// 「这个 agent 是谁」，随包发的调度人格会让**每个**装机的窗口都丢掉看板注入——
    /// 而调度台恰恰是最需要看板的那一个（它靠看板回答「我的活办到哪了」）。
    #[test]
    fn prompt模板不算人格钉死() {
        let _g = env_lock().lock().unwrap();
        let keys = ["PROMPT", "AGENT_ROLE", "AGENT_SYSTEM_PROMPT", "AGENT_SYSTEM_PROMPT_FILE"];
        let saved: Vec<(&str, Option<String>)> =
            keys.iter().map(|k| (*k, std::env::var(k).ok())).collect();
        for k in keys {
            std::env::remove_var(k);
        }

        // 只有具名模板：读到了模板名，但人格未钉死 → 看板/画像/记忆注入照常
        std::env::set_var("PROMPT", "调度台（Dispatch Chief）");
        let cfg = AgentLoopConfig::from_env(8);
        assert_eq!(cfg.prompt_template.as_deref(), Some("调度台（Dispatch Chief）"), "全角括号与空格必须原样保留");
        assert!(!cfg.persona_pinned(), "prompt 模板不得算钉死人格");

        // 三档钉死项逐个确认仍然生效（防止有人为了让上面那条过而把整个判定删掉）
        for k in ["AGENT_ROLE", "AGENT_SYSTEM_PROMPT", "AGENT_SYSTEM_PROMPT_FILE"] {
            std::env::set_var(k, "x");
            assert!(AgentLoopConfig::from_env(8).persona_pinned(), "{k} 必须钉死人格");
            std::env::remove_var(k);
        }

        // 空串按「未配置」：面板清空后不得残留上一份模板名
        std::env::set_var("PROMPT", "  ");
        assert!(AgentLoopConfig::from_env(8).prompt_template.is_none(), "空白串=未配置");

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}
