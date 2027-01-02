//! 多专业 agent 身份（P1）：`instance.json` 的 `agent` 段 ↔ `AGENT_*` env 的**单一事实来源**。
//!
//! 为什么要有这个模块，而不是在 `instances.rs` 里就地拼 env：
//!
//! 同一个「这个 agent 是谁」的配置，在本仓库要穿过三个地方——`instance.json`（落盘，人可读）、
//! `AGENT_*` env（子进程启动时读，agent-loop 是 InProcess 插件、直接读宿主 env）、以及设置面板
//! 的 `PUT /api/config`（热通道）。三处各自拼一遍字符串的后果不是「重复」，而是**三套口径**：
//! 数组怎么变逗号串、空集怎么表达、没配和配成空怎么区分，每处都可能给出不同答案。这类不一致
//! 在面板里看不出来（两个键长得一模一样），只在运行时表现为「明明配了却不生效」或更糟的
//! 「收窄到零静默退化成不设限」。故此处集中定义，其余两处只调用。
//!
//! 边界：本模块**只做数据搬运与校验**，不 spawn、不写盘、不读 env。副作用留在调用方
//! （`instances.rs` 负责落盘与 spawn，`web/api/config.rs` 负责热应用）。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 名字列表在 env 里的空集哨兵（与 `agent-loop/src/config.rs::parse_name_list` 约定一致）。
///
/// 空数组 ≠ 未配置：前者是「一个都不挂」（收窄到零），后者是「不设限」（全池可见）。而
/// `env_trim` 会把空串滤成「未配置」，于是二者会撞成同一个值——后果完全相反。故空集必须
/// 有显式的、不可能是合法名字的哨兵。
pub const EMPTY_SENTINEL: &str = "-";

/// 一个专业 agent 的人格与能力收窄视图（`instance.json` 的 `agent` 段）。
///
/// 七个字段全部 `Option`：`None` = 「没配这个键」= 行为与没有 `agent` 段时**逐项相同**。
/// 这是 P1 的兼容底线——存量实例的 `instance.json` 里没有 `agent` 段，读出来必须得到
/// 全 `None`，spawn 出来的子进程 env 与改造前完全一致。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentProfile {
    /// 一行人格描述（`AGENT_ROLE`）。人格文件读不到时的回落项。
    pub role: Option<String>,
    /// 模型名（写入子实例 `config.json` 的 `llm.model`，**不走 env**，理由见 [`Self::to_env`]）。
    pub model: Option<String>,
    /// 人格文件绝对路径（`AGENT_SYSTEM_PROMPT_FILE`）。
    pub system_prompt_file: Option<PathBuf>,
    /// 技能附录开关（`AGENT_SKILLS_APPENDIX`）：`"off"` 关，其余按开。
    pub appendix: Option<String>,
    /// 技能白名单（`AGENT_SKILLS_ALLOW`）：`Some(vec![])` = 一个都不挂。
    pub skills_allow: Option<Vec<String>>,
    /// 工具白名单（`AGENT_TOOLS_ALLOW`）：同上语义。
    pub tools_allow: Option<Vec<String>>,
    /// bash 命令级白名单（`BASH_COMMAND_ALLOW`）：`Some(vec![])` = 禁止一切 bash；
    /// `None` = 不限制（向后兼容，存量实例行为不变）。语义与 `tools_allow` 完全一致。
    pub bash_allow: Option<Vec<String>>,
    /// 运行模式（`solo` / `dispatch`，对应子实例 `config.json` 的 `agent.mode`）。
    /// Worker 必须显式 `solo`，否则复制主配置后删掉人格白名单会被老配置迁移器塞回
    /// 「只读工具白名单 + 仅看板脚本 bash」，导致 Worker 写不了代码、跑不了测试。
    pub mode: Option<String>,
    /// 外部执行体种类（`ext:` 派活目标）：`"claude"` 是 P0 唯一支持值。
    /// `None` = 本机实例（逐项与改造前相同）。
    pub kind: Option<String>,
    /// 外部执行体的提供方/预设 id。`None` = 用全局默认（走 3425 网关，保留 `llm_source` 逃生阀）。
    pub provider: Option<String>,
    /// 可写根目录白名单（绝对路径）。`None` / 空 = **默认只读**（仅 `WORKSPACE_ROOT` 内允许写）。
    pub writable_roots: Option<Vec<String>>,
}

impl AgentProfile {
    /// 全空 = 没有配置任何身份信息（存量实例的常态）。
    pub fn is_empty(&self) -> bool {
        self == &AgentProfile::default()
    }

    /// 从 `instance.json` 的 `agent` 段解析。`None`/`null` → 全空 profile。
    ///
    /// 解析**不**静默丢坏值：字段类型不对（比如 `skills_allow` 写成字符串而不是数组）返回
    /// Err 并点名是哪个键。理由与别处一致——静默忽略一个写错的键，症状是「配了没反应」，
    /// 而唯一证据是一份没人看的 instance.json。
    pub fn from_meta(agent: Option<&Value>) -> Result<Self, String> {
        let Some(v) = agent.filter(|v| !v.is_null()) else {
            return Ok(Self::default());
        };
        let Some(obj) = v.as_object() else {
            return Err("agent 段需为对象".into());
        };
        let str_field = |k: &str| -> Result<Option<String>, String> {
            match obj.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => {
                    let t = s.trim();
                    Ok((!t.is_empty()).then(|| t.to_string()))
                }
                Some(_) => Err(format!("agent.{k} 需为字符串")),
            }
        };
        let list_field = |k: &str| -> Result<Option<Vec<String>>, String> {
            match obj.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Array(items)) => {
                    let mut out: Vec<String> = Vec::new();
                    for it in items {
                        let Some(s) = it.as_str() else {
                            return Err(format!("agent.{k} 的元素需为字符串"));
                        };
                        let t = s.trim();
                        // 空串元素在落盘前就该被清掉（面板偶尔提交 [""]），此处顺手忽略；
                        // 但逗号必须报错：名字里有逗号 join 之后再 split 就变成两个名字，
                        // 白名单会「生效了」却挡掉/放进错误的技能，且无从察觉。
                        if t.is_empty() {
                            continue;
                        }
                        if t.contains(',') {
                            return Err(format!("agent.{k} 的名字不得含逗号: {t}"));
                        }
                        if !out.iter().any(|x| x == t) {
                            out.push(t.to_string());
                        }
                    }
                    Ok(Some(out))
                }
                Some(_) => Err(format!("agent.{k} 需为字符串数组")),
            }
        };
        let profile = Self {
            role: str_field("role")?,
            model: str_field("model")?,
            system_prompt_file: str_field("system_prompt_file")?.map(PathBuf::from),
            appendix: str_field("appendix")?,
            skills_allow: list_field("skills_allow")?,
            tools_allow: list_field("tools_allow")?,
            bash_allow: list_field("bash_allow")?,
            mode: str_field("mode")?,
            kind: str_field("kind")?,
            provider: str_field("provider")?,
            writable_roots: list_field("writable_roots")?,
        };
        profile.validate()?;
        Ok(profile)
    }

    /// 写回 `instance.json` 的形态（`null` 键不写：读的人一眼能看出「哪些没配」）。
    pub fn to_meta(&self) -> Value {
        let mut obj = serde_json::Map::new();
        let mut put_str = |k: &str, v: &Option<String>| {
            if let Some(s) = v {
                obj.insert(k.to_string(), json!(s));
            }
        };
        put_str("role", &self.role);
        put_str("model", &self.model);
        put_str("appendix", &self.appendix);
        put_str("mode", &self.mode);
        put_str("kind", &self.kind);
        put_str("provider", &self.provider);
        if let Some(p) = &self.system_prompt_file {
            obj.insert("system_prompt_file".into(), json!(p.to_string_lossy()));
        }
        for (k, v) in [("skills_allow", &self.skills_allow), ("tools_allow", &self.tools_allow), ("bash_allow", &self.bash_allow), ("writable_roots", &self.writable_roots)] {
            if let Some(list) = v {
                obj.insert(k.to_string(), json!(list));
            }
        }
        Value::Object(obj)
    }

    /// 该 profile 要注入子进程的 env 对（**不含** `SKILLS_DIR`）。
    ///
    /// 两处刻意的缺席：
    ///
    /// ① `model` 不在这里。子实例启动时会 `apply_config_file_to_env` 把 `config.json` 的
    ///    `llm.model` 写进 `LLM_MODEL`，**无条件覆盖**继承来的 env——想靠 env 定模型，
    ///    子进程一启动就被自己的 config 顶掉，而且没有任何报错。故模型走落盘：
    ///    `create_instance` 把 `llm.model` 写进子实例的 `config.json`（见那里的注释）。
    ///
    /// ② `SKILLS_DIR` 绝不在这里。技能池是**全局共享一份**，多专业 agent 的差异是「挂其中
    ///    哪几个」（`AGENT_SKILLS_ALLOW` 收窄视图），不是「各带一套技能目录」。一旦按 agent
    ///    分发 SKILLS_DIR，池就分叉了：同一个技能在每个实例里各有一份，更新一个漏一个，
    ///    而用户以为自己在管理一个池。故 env 列表里不出现这个键（用例
    ///    `agent_profile_env_never_carries_skills_dir` 钉死）。
    pub fn to_env(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        if let Some(v) = &self.role {
            out.push(("AGENT_ROLE".into(), v.clone()));
        }
        if let Some(p) = &self.system_prompt_file {
            out.push(("AGENT_SYSTEM_PROMPT_FILE".into(), p.to_string_lossy().into_owned()));
        }
        if let Some(v) = &self.appendix {
            out.push(("AGENT_SKILLS_APPENDIX".into(), v.clone()));
        }
        if let Some(m) = &self.mode {
            out.push(("AGENT_MODE".into(), m.clone()));
        }
        for (env, list) in [("AGENT_SKILLS_ALLOW", &self.skills_allow), ("AGENT_TOOLS_ALLOW", &self.tools_allow), ("BASH_COMMAND_ALLOW", &self.bash_allow)] {
            if let Some(names) = list {
                let v = if names.is_empty() {
                    EMPTY_SENTINEL.to_string()
                } else {
                    names.join(",")
                };
                out.push((env.into(), v));
            }
        }
        out
    }

    /// 落盘前校验。只拦「写下去就一定出错」的形态，不替用户猜意图。
    pub fn validate(&self) -> Result<(), String> {
        if let Some(role) = &self.role {
            if role.chars().count() > 2000 {
                return Err("agent.role 过长（>2000 字符），人格描述请写一行，长文用 system_prompt_file".into());
            }
            if role.contains('\n') && role.lines().count() > 20 {
                return Err("agent.role 行数过多（>20 行），长文请用 system_prompt_file".into());
            }
        }
        if let Some(model) = &self.model {
            if model.contains(['\n', '\r']) {
                return Err("agent.model 不得含换行".into());
            }
        }
        // 人格文件：必须是**存在的文件**。允许「先配路径、以后再建文件」听起来宽容，实际是
        // 把错误推迟到子进程启动时才以一句 warn 出现（agent-loop 会回落到 role/缺省人格），
        // 用户看到的是「我配的人格没生效」。建实例时立刻报错，才能把问题留在能看见的地方。
        if let Some(p) = &self.system_prompt_file {
            if !p.is_absolute() {
                return Err(format!("agent.system_prompt_file 需为绝对路径: {}", p.display()));
            }
            if !p.is_file() {
                return Err(format!("agent.system_prompt_file 指向的文件不存在: {}", p.display()));
            }
        }
        if let Some(a) = &self.appendix {
            // 只接受已知取值，其余报错而不是「按开处理」：拼错成 "of" 会被当成开，用户以为关了。
            let low = a.to_ascii_lowercase();
            if !matches!(low.as_str(), "off" | "on" | "0" | "1" | "false" | "true" | "no" | "yes") {
                return Err(format!("agent.appendix 只接受 off/on（收到 {a}）"));
            }
        }
        for (k, list) in [("skills_allow", &self.skills_allow), ("tools_allow", &self.tools_allow), ("bash_allow", &self.bash_allow)] {
            if let Some(names) = list {
                for n in names {
                    if n.trim().is_empty() {
                        return Err(format!("agent.{k} 含空名字"));
                    }
                    if n.contains(',') {
                        return Err(format!("agent.{k} 的名字不得含逗号: {n}"));
                    }
                }
            }
        }
        if let Some(m) = &self.mode {
            if !matches!(m.as_str(), "solo" | "dispatch") {
                return Err(format!("agent.mode 只接受 solo/dispatch（收到 {m}）"));
            }
        }
        // 外部执行体：P0 只接 `claude` 一个 kind，其余拼错即报错（静默当成「无外部执行体」
        // 的症状是「配了却没派到外部」，而唯一证据是一份没人看的 instance.json）。
        if let Some(k) = &self.kind {
            if !matches!(k.as_str(), "claude") {
                return Err(format!("agent.kind 只接受 claude（收到 {k}）"));
            }
        }
        if let Some(p) = &self.provider {
            if p.contains(['\n', '\r']) {
                return Err("agent.provider 不得含换行".into());
            }
        }
        // 可写白名单：只接受绝对路径（相对路径在不同 cwd 下指向不同目录，权限口径无从保证）。
        if let Some(roots) = &self.writable_roots {
            for r in roots {
                if r.trim().is_empty() {
                    return Err("agent.writable_roots 含空路径".into());
                }
                if !Path::new(r).is_absolute() {
                    return Err(format!("agent.writable_roots 需为绝对路径: {r}"));
                }
            }
        }
        Ok(())
    }

    /// 人格文件是否存在且可读（spawn 前最后一道确认；文件可能在建实例后被删）。
    pub fn persona_file_ready(&self) -> bool {
        match &self.system_prompt_file {
            None => true,
            Some(p) => p.is_file(),
        }
    }

    /// 调试/日志用的一行摘要（不含文件正文）。
    pub fn summary(&self) -> String {
        let names = |l: &Option<Vec<String>>| match l {
            None => "未设限".to_string(),
            Some(v) if v.is_empty() => "空集".to_string(),
            Some(v) => format!("{} 个", v.len()),
        };
        format!(
            "role={} model={} persona={} skills={} tools={} bash={}",
            self.role.as_deref().unwrap_or("-"),
            self.model.as_deref().unwrap_or("-"),
            self.system_prompt_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".into()),
            names(&self.skills_allow),
            names(&self.tools_allow),
            names(&self.bash_allow),
        )
    }
}

/// 严格版：`instance.json` **不存在** → 全空（这个实例本来就没有身份）；文件在但 JSON 坏、
/// `agent` 段非法（类型错 / 名字含逗号 / 人格文件不存在）→ `Err`。
///
/// 与 [`read_agent_from_instance`] 的分工就是「坏数据怎么办」：
/// - 列表回显（`GET /api/instances`）宁可显示「无身份」，也不能让整个列表 500 → 宽松；
/// - 复活实例时沿用旧身份，读坏了必须报出来——静默返回全空，症状正是本模块要根治的
///   「窗口开出来了，却没有半点人格，而且没人知道为什么」。
pub fn read_agent_strict(dir: &Path) -> Result<AgentProfile, String> {
    let p = dir.join("instance.json");
    let s = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(AgentProfile::default()),
        Err(e) => return Err(format!("读 {} 失败: {e}", p.display())),
    };
    let v: Value = serde_json::from_str(&s).map_err(|e| format!("{} 非法: {e}", p.display()))?;
    AgentProfile::from_meta(v.get("agent"))
        .map_err(|e| format!("{} 的 agent 段非法: {e}", p.display()))
}

/// 便捷：从实例目录的 `instance.json` 读 `agent` 段（读不到/坏 JSON → 全空，不报错）。
///
/// 为什么坏 JSON 静默：这条路径用于**列表回显**（`GET /api/instances`），一个实例的 meta
/// 坏掉不该让整个列表 500。真正要拦的是「建实例时写坏」——那条路径走
/// [`AgentProfile::from_meta`] 的 Err。
pub fn read_agent_from_instance(dir: &Path) -> AgentProfile {
    read_agent_strict(dir).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(json_str: &str) -> Result<AgentProfile, String> {
        let v: Value = serde_json::from_str(json_str).unwrap();
        AgentProfile::from_meta(Some(&v))
    }

    #[test]
    fn 缺省段得到全空profile() {
        assert!(AgentProfile::from_meta(None).unwrap().is_empty());
        assert!(AgentProfile::from_meta(Some(&Value::Null)).unwrap().is_empty());
        assert!(profile("{}").unwrap().is_empty());
    }

    #[test]
    fn 名字列表的空集与未配置严格区分() {
        // 未配置 → 不落 env
        let p = profile(r#"{"role":"数据分析"}"#).unwrap();
        assert!(p.to_env().iter().all(|(k, _)| k != "AGENT_SKILLS_ALLOW"));
        // 空数组 → 哨兵
        let p = profile(r#"{"skills_allow":[]}"#).unwrap();
        assert_eq!(p.skills_allow, Some(vec![]));
        let env = p.to_env();
        assert!(
            env.contains(&("AGENT_SKILLS_ALLOW".to_string(), "-".to_string())),
            "空集必须落哨兵，不能落空串（空串=未配置）: {env:?}"
        );
        // 有值 → 逗号串，且 trim
        let p = profile(r#"{"skills_allow":["  deep-research ","x","","x"]}"#).unwrap();
        assert_eq!(p.skills_allow, Some(vec!["deep-research".into(), "x".into()]));
        assert!(p.to_env().contains(&("AGENT_SKILLS_ALLOW".into(), "deep-research,x".into())));
    }

    #[test]
    fn 名字含逗号必须报错而不是静默拆成两个() {
        // 名字里有逗号，join 之后再 split 就是两个不存在的名字 → 白名单「生效了」却挡错东西。
        assert!(profile(r#"{"tools_allow":["a,b"]}"#).is_err());
        let p = AgentProfile { tools_allow: Some(vec!["a,b".into()]), ..Default::default() };
        assert!(p.validate().is_err());
    }

    /// bash 命令白名单与 tools_allow 共用三态：未配置=不落 env，空集=哨兵 `-`，含逗号报错。
    /// 范式照 `名字列表的空集与未配置严格区分`——空集是危险默认值，只能显式触发。
    #[test]
    fn bash_allow的空集与未配置严格区分且名字不得含逗号() {
        // 未配置 → 不落 env（向后兼容，存量行为不变）
        let p = profile(r#"{"role":"调度"}"#).unwrap();
        assert!(p.to_env().iter().all(|(k, _)| k != "BASH_COMMAND_ALLOW"));
        // 空数组 → 哨兵 `-`（禁止一切 bash）
        let p = profile(r#"{"bash_allow":[]}"#).unwrap();
        assert_eq!(p.bash_allow, Some(vec![]));
        let env = p.to_env();
        assert!(
            env.contains(&("BASH_COMMAND_ALLOW".to_string(), "-".to_string())),
            "空集必须落哨兵，不能落空串（空串=未配置）: {env:?}"
        );
        // 有值 → 逗号串，且 trim
        let p = profile(r#"{"bash_allow":[" python scripts/board.py ","curl -s http://x"]}"#).unwrap();
        assert_eq!(p.bash_allow, Some(vec!["python scripts/board.py".into(), "curl -s http://x".into()]));
        assert!(p.to_env().contains(&("BASH_COMMAND_ALLOW".into(), "python scripts/board.py,curl -s http://x".into())));
        // 含逗号的名字必须报错（join 后再 split 会拆成两条错误前缀，白名单静默失效）
        assert!(profile(r#"{"bash_allow":["python x.py,y"]}"#).is_err());
        let p = AgentProfile { bash_allow: Some(vec!["python x.py,y".into()]), ..Default::default() };
        assert!(p.validate().is_err());
        // 类型写错要点名报错
        assert!(profile(r#"{"bash_allow":"python x.py"}"#).unwrap_err().contains("bash_allow"));
    }

    #[test]
    fn 类型写错要点名报错() {
        assert!(profile(r#"{"skills_allow":"a,b"}"#).unwrap_err().contains("skills_allow"));
        assert!(profile(r#"{"role":123}"#).unwrap_err().contains("role"));
        assert!(profile(r#"{"skills_allow":[1]}"#).is_err());
        assert!(profile(r#"[1,2]"#).is_err());
    }

    #[test]
    fn 人格文件必须是存在的绝对路径() {
        assert!(profile(r#"{"system_prompt_file":"rel/x.md"}"#).unwrap_err().contains("绝对路径"));
        let missing = std::env::temp_dir().join("ra-agent-identity-missing.md");
        let _ = std::fs::remove_file(&missing);
        let js = json!({"system_prompt_file": missing.to_string_lossy()});
        assert!(AgentProfile::from_meta(Some(&js)).unwrap_err().contains("不存在"));
        // 存在则通过
        let ok = std::env::temp_dir().join("ra-agent-identity-ok.md");
        std::fs::write(&ok, "YOU ARE X").unwrap();
        let js = json!({"system_prompt_file": ok.to_string_lossy()});
        let p = AgentProfile::from_meta(Some(&js)).unwrap();
        assert!(p.persona_file_ready());
        assert!(p.to_env().iter().any(|(k, v)| k == "AGENT_SYSTEM_PROMPT_FILE" && !v.is_empty()));
        let _ = std::fs::remove_file(&ok);
    }

    #[test]
    fn 附录只接受已知取值() {
        assert!(profile(r#"{"appendix":"off"}"#).is_ok());
        assert!(profile(r#"{"appendix":"of"}"#).unwrap_err().contains("appendix"));
    }

    #[test]
    fn 元信息往返不丢字段() {
        let src = r#"{"role":"数据分析","model":"deepseek-v4.1-flash","appendix":"off",
                      "skills_allow":["a","b"],"tools_allow":[]}"#;
        let p = profile(src).unwrap();
        let back = AgentProfile::from_meta(Some(&p.to_meta())).unwrap();
        assert_eq!(p, back, "to_meta → from_meta 必须逐字段还原");
        // 没配的键不写进 meta（读的人能看出哪些空着）
        let bare = AgentProfile::default().to_meta();
        assert_eq!(bare, json!({}));
    }

    /// 技能池共享是 P1 的硬约束：env 列表里**不得**出现 `SKILLS_DIR`。
    ///
    /// 反证：若有人为了「让每个 agent 有自己的技能」加上这一项，本用例立刻红。池一分叉，
    /// 同一个技能在每个实例里各存一份，更新一个漏一个，而用户以为自己在管理一个池。
    #[test]
    fn agent_profile_env_never_carries_skills_dir() {
        let p = AgentProfile {
            role: Some("r".into()),
            model: Some("m".into()),
            system_prompt_file: None,
            appendix: Some("off".into()),
            skills_allow: Some(vec!["a".into()]),
            tools_allow: Some(vec!["b".into()]),
            bash_allow: Some(vec!["python scripts/board.py".into()]),
            mode: None,
            kind: None,
            provider: None,
            writable_roots: None,
        };
        let env = p.to_env();
        assert!(
            !env.iter().any(|(k, _)| k == "SKILLS_DIR"),
            "技能池必须全局共享一份，agent 只挂其中几个: {env:?}"
        );
        // model 也不进 env（子实例启动时会被自己的 config.json 覆盖）
        assert!(!env.iter().any(|(k, _)| k == "LLM_MODEL"), "{env:?}");
        // 该有的都在
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        for k in ["AGENT_ROLE", "AGENT_SKILLS_APPENDIX", "AGENT_SKILLS_ALLOW", "AGENT_TOOLS_ALLOW", "BASH_COMMAND_ALLOW"] {
            assert!(keys.contains(&k), "缺 {k}: {env:?}");
        }
    }

    #[test]
    fn 摘要区分未设限与空集() {
        let p = AgentProfile { skills_allow: Some(vec![]), ..Default::default() };
        assert!(p.summary().contains("skills=空集"));
        let p = AgentProfile::default();
        assert!(p.summary().contains("skills=未设限"));
    }

    /// 严格读 vs 宽松读：坏数据在列表回显里静默成「无身份」，在复活路径上报错。
    ///
    /// 两种口径必须同时存在且分工固定——把严格版塞进列表接口会让一个坏 meta 弄挂整页；
    /// 把宽松版塞进复活路径，就是本模块要根治的「窗口没人格且无人知晓」。
    #[test]
    fn 严格读区分缺文件与坏身份() {
        let dir = std::env::temp_dir().join("ra-agent-strict");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 缺文件 = 没有身份，不是错误
        assert!(read_agent_strict(&dir).unwrap().is_empty());
        assert!(read_agent_from_instance(&dir).is_empty());
        // 坏 JSON：严格报错，宽松全空
        std::fs::write(dir.join("instance.json"), "{ not json").unwrap();
        assert!(read_agent_strict(&dir).is_err());
        assert!(read_agent_from_instance(&dir).is_empty());
        // agent 段类型错：严格报错并点名坏键，宽松全空
        std::fs::write(dir.join("instance.json"), r#"{"agent":{"role":123}}"#).unwrap();
        let e = read_agent_strict(&dir).unwrap_err();
        assert!(e.contains("role"), "报错要点名坏键: {e}");
        assert!(read_agent_from_instance(&dir).is_empty());
        // 正常身份：两条路一致
        std::fs::write(dir.join("instance.json"), r#"{"agent":{"role":"调度"}}"#).unwrap();
        assert_eq!(read_agent_strict(&dir).unwrap().role.as_deref(), Some("调度"));
        assert_eq!(read_agent_from_instance(&dir).role.as_deref(), Some("调度"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
