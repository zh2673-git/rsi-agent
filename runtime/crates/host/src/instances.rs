//! W17 多窗口多实例：host spawn 自身起新实例（VSCode 式多窗口）。
//!
//! 每个「窗口」= 一个独立 host 进程 = 独立端口 + 独立会话数据 + 绑定一个工作区。
//! 代码定位（plugins/agent-kernel/web-dist/skills 缺省）锚定编译期 workspace_dir()，
//! 多实例共享且共享正确；需要隔离的只有三个数据路径（memory/stream/config）+ 端口。
//!
//! 实例目录：`<代码根>/.instances/<名>/`——memory/、stream/、config.json、instance.json。
//! 用户项目目录零污染（数据统一挂代码根，.gitignore 排除）。
//!
//! 实例平等：每个实例都带同一套 /api/instances API，任意窗口都能再开新窗口。
//! 实例名自动取工作区文件夹名（前端免填）；同一工作区重复创建 → 在线即复用（返回
//! 原 url），离线即复活（换新端口，会话/config 保留）；主实例启动恢复上次工作区
//! （.last-workspace，随每次启动记忆）。
//!
//! 复活语义（迭代十，按需复活）：主实例启动**不再**批量自动拉起注册实例——「打开哪个
//! 恢复哪个」。恢复入口 = 「新窗口」modal 实例列表（list_instances 标注 online/offline，
//! 在线直接打开；离线经 create_instance 同工作区路径复活：换新端口，memory/config/会话
//! 延续，meta 重写自然清除 stopped 标记）。DELETE 手工停止打 stopped 标记（数据目录
//! 保留，列表可据此标注「已手动停止」）。探活必须验身份：仅 TCP 连通会「探到别人家」
//! （重启后端口被其他实例/进程复用），以 `/api/config` 回显的 instance_name 比对为准。
//! start-window.cmd 直启的实例不注册 instance.json（手工生命周期），不出现在列表。

use serde_json::{json, Value};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 实例注册表与数据根：`<代码根>/.instances`。
pub fn instances_root() -> PathBuf {
    crate::config::workspace_dir().join(".instances")
}

fn instance_dir(name: &str) -> PathBuf {
    instances_root().join(name)
}

/// 上次工作区记忆文件（`.instances/.last-workspace`，内容=路径一行）。
/// 主实例启动：env 未设 WORKSPACE_ROOT 时恢复它；任何实例启动后都回写（下次启动即上次工作区）。
fn last_workspace_file() -> PathBuf {
    instances_root().join(".last-workspace")
}

/// 记忆当前工作区（启动时调用；失败仅告警不阻断——记忆是增强不是依赖）。
/// canonicalize 产生的 `\\?\` 扩展长度前缀在此剥离（回显友好，is_dir/新建实例均可用）。
pub fn remember_workspace(ws: &str) {
    let ws = ws.strip_prefix(r"\\?\").unwrap_or(ws);
    let f = last_workspace_file();
    if let Some(p) = f.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    match std::fs::write(&f, ws) {
        Ok(_) => tracing::info!("已记忆工作区: {ws}"),
        Err(e) => tracing::warn!("记忆工作区失败（忽略）: {e}"),
    }
}

/// 恢复上次工作区（主实例启动、env 未显式指定时调用）；无记忆或目录已消失 → None。
pub fn recall_workspace() -> Option<String> {
    let ws = std::fs::read_to_string(last_workspace_file()).ok()?;
    let ws = ws.trim().to_string();
    if !ws.is_empty() && Path::new(&ws).is_dir() {
        Some(ws)
    } else {
        None
    }
}

/// 实例名规则：1-32 字符，不含路径/Windows 非法字符与控制字符，不为 `.`/`..`，首尾无空格/点
/// （= Windows 目录名安全子集；允许中文等 Unicode——实例名自动取工作区文件夹名）。
///
/// 额外拒绝 `T-` / `I-` 前缀（大小写不敏感）：这两个前缀是**看板引用的命名空间**
/// （`@T-20261215-06` / `@I-...`）。群聊里的 `@名字` 要按「先认看板引用、再认 agent 名」
/// 消歧，若允许 agent 叫 `T-xxx`，同一个 `@T-xxx` 就同时是两种东西，消歧规则立刻退化成
/// 玄学——而这类歧义只会在用户真打出 `@` 之后才暴露。故在入口就把该命名空间留给看板。
///
/// 大小写不敏感是刻意的：用户不会关心 `@t-1` 与 `@T-1` 的区别，消歧侧也必须同样宽松，
/// 否则「大写拒绝、小写放过、消歧又不认小写」= 造出一个能建出来但永远 @ 不到的 agent。
pub fn validate_name(name: &str) -> Result<(), String> {
    if name_is_valid(name) {
        return Ok(());
    }
    let head = name.chars().take(2).collect::<String>().to_ascii_uppercase();
    if head == "T-" || head == "I-" {
        Err("实例名不得以 T- 或 I- 开头（该前缀是看板任务/灵感引用，@ 消歧会歧义）".into())
    } else {
        Err("实例名需 1-32 字符，不含 / \\ : * ? \" < > | 与控制字符，首尾无空格/点".into())
    }
}

/// 名字合法性判定（纯函数，无副作用）：`validate_name` 的判据本体，测试与消歧侧共用。
fn name_is_valid(name: &str) -> bool {
    let invalid = |c: char| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control();
    // 看板引用前缀（`T-` / `I-`）保留给看板，agent 名不得占用。
    let reserved_prefix = {
        let head = name.chars().take(2).collect::<String>().to_ascii_uppercase();
        head == "T-" || head == "I-"
    };
    !name.is_empty()
        && name.chars().count() <= 32
        && name != "." && name != ".."
        && !name.starts_with([' ', '.'])
        && !name.ends_with([' ', '.'])
        && !name.chars().any(invalid)
        && !reserved_prefix
}

/// 实例名自动派生：取工作区文件夹名（路径末段），替换非法字符，空则回退 `ws`（超长截 32）。
pub fn derive_name(workspace: &str) -> String {
    let last = workspace
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    // 驱动器根（"C:"）派生无意义 → 回退
    if last.len() == 2 && last.as_bytes()[1] == b':' && last.as_bytes()[0].is_ascii_alphabetic() {
        return "ws".to_string();
    }
    let name: String = last
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let name = name.trim_matches([' ', '.']);
    let mut name = if name.is_empty() { "ws".to_string() } else { name.to_string() };
    if name.chars().count() > 32 {
        name = name.chars().take(32).collect();
    }
    name
}

/// 端口探测：从 start 起递增，找到第一个能 bind 的端口（防与主实例/其他实例冲突）。
pub fn find_free_port(start: u16) -> Option<u16> {
    (start..start + 200).find(|&p| TcpListener::bind(("127.0.0.1", p)).is_ok())
}

/// 主 config.json（编译期代码根下）：建实例时复制一份，key 免重配。
fn main_config_file() -> PathBuf {
    crate::config::config_file()
}

/// 主窗身份键（`config.json` 的 `agent` 段）：复制主 config 给新实例时必须摘掉。
///
/// 为什么必须摘——人格是 **per-window** 的，不是 per-install 的：
/// 新实例首次建窗整份复制主 config.json，而子进程启动时 `apply_config_file_to_env`
/// 用自己的 config **无条件覆盖** env（见 `create_instance_with_agent` 文档里 model 的
/// 同一条理由）。主窗一旦钉了调度人格（「你不是干活的人」），不摘的话每个新窗口开出来
/// 都是调度台——派出去的活没人干，而且没有任何报错。`system_prompt` 同理（整段覆盖，
/// 优先级最高）。
///
/// `prompt`（PROMPT 具名模板）是最容易被漏掉的一个：它**不在** `persona_pinned()` 里
/// （这正是选它的理由——看板/画像/记忆注入不会被清空），所以谁也不会因为它「钉了人格」
/// 而想起来摘。漏了以后子窗自己的 config 明明没写 prompt，却从父进程 env 继承到
/// 新增 `AgentProfile` 字段时必须同时改三处——本表、`AGENT_IDENTITY_ENV`、`config.rs` 的
/// `AGENT_LIST_ENV_MAP`；漏任一处的症状都是「子窗静默继承父窗收窄」，没有任何报错。
const AGENT_IDENTITY_KEYS: &[&str] = &[
    "mode",
    "role",
    "system_prompt",
    "system_prompt_file",
    "prompt",
    "appendix",
    "skills_allow",
    "tools_allow",
    // 外部执行体三键（P0-1）：to_meta 会发出它们，漏登会让子窗静默继承父窗的外部身份。
    "kind",
    "provider",
    "writable_roots",
    "bash_allow",
];

/// 同一组键的 env 名（无身份时显式 `env_remove`，见 [`self_command`]）。
const AGENT_IDENTITY_ENV: &[&str] = &[
    "AGENT_MODE",
    "AGENT_ROLE",
    "AGENT_SYSTEM_PROMPT",
    "AGENT_SYSTEM_PROMPT_FILE",
    "PROMPT",
    "AGENT_SKILLS_APPENDIX",
    "AGENT_SKILLS_ALLOW",
    "AGENT_TOOLS_ALLOW",
    "BASH_COMMAND_ALLOW",
];

/// 复制主 config.json → 新实例，摘掉主窗身份键（其余键原样：key 免重配的意义不变）。
///
/// 主 config 读不到/非法 JSON 时**回落成逐字节复制**（保持改造前行为）：一份坏主配置
/// 不该让建窗直接失败——子实例那边 `load_config` 本来就当空配置处理。
fn copy_config_without_persona(src: &Path, dst: &Path) -> Result<(), String> {
    let parsed = std::fs::read_to_string(src)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object);
    let Some(mut v) = parsed else {
        tracing::warn!("主 config.json 不可解析，按原样复制（子实例可能继承主窗人格）");
        return std::fs::copy(src, dst)
            .map(|_| ())
            .map_err(|e| format!("复制主 config 失败: {e}"));
    };
    if let Some(agent) = v.get_mut("agent").and_then(Value::as_object_mut) {
        for k in AGENT_IDENTITY_KEYS {
            agent.remove(*k);
        }
    }
    std::fs::write(dst, serde_json::to_string_pretty(&v).unwrap())
        .map_err(|e| format!("写实例 config.json 失败: {e}"))
}

/// 把「模型 / 运行模式」写进实例自己的 config.json（`create_instance_with_agent` 在
/// spawn 之前调用，见调用处注释）。
///
/// 抽成纯函数的理由：这段改写是「复活旧调度台窗」的**唯一**去人格点（`copy_config_without_persona`
/// 只在首次建窗时跑，复活分支根本不走它）。只按 mode 改名不改 `prompt` 的症状是：
/// 窗的 mode 已是显式 solo、工具面也换成 `SOLO_TOOLS_ALLOW`，但 `AGENT_ENV_MAP` 的
/// `("prompt","PROMPT")` 仍把旧调度台模板下发成 `PROMPT`，模型照样按调度台口吻说话。
/// 只摘「值等于 `DISPATCH_PROMPT`」的那一个 `prompt`：用户自写的 prompt 不动。
///
/// `mode == "solo"` 时同时把 `tools_allow` 写成 `SOLO_TOOLS_ALLOW` 并删掉 `bash_allow`：
/// 否则 `migrate_config_for_allowlists` 会按「非 solo」补 `DEFAULT_TOOLS_ALLOW`（含
/// `dispatch_agent`）与调度台 bash 白名单，solo 的窗又被塞回调度台工具面。
fn apply_agent_to_instance_config(cfgv: &mut Value, model: Option<&str>, mode: Option<&str>) {
    if !cfgv.is_object() {
        *cfgv = json!({});
    }
    if let Some(model) = model {
        let llm = cfgv.as_object_mut().unwrap().entry("llm").or_insert_with(|| json!({}));
        if !llm.is_object() {
            *llm = json!({});
        }
        llm.as_object_mut().unwrap().insert("model".into(), json!(model));
    }
    if let Some(mode) = mode {
        let ag = cfgv.as_object_mut().unwrap().entry("agent").or_insert_with(|| json!({}));
        if !ag.is_object() {
            *ag = json!({});
        }
        ag.as_object_mut().unwrap().insert("mode".into(), json!(mode));
        if mode == crate::config::MODE_SOLO {
            ag.as_object_mut().unwrap().insert("tools_allow".into(), json!(crate::config::SOLO_TOOLS_ALLOW));
            ag.as_object_mut().unwrap().remove("bash_allow");
            let is_dispatch_prompt = ag
                .as_object()
                .and_then(|o| o.get("prompt"))
                .and_then(Value::as_str)
                .map(|p| p.trim() == crate::config::DISPATCH_PROMPT)
                .unwrap_or(false);
            if is_dispatch_prompt {
                ag.as_object_mut().unwrap().remove("prompt");
            }
        }
    }
}

/// 这个实例能接「按工作区派来的活」吗？——按实例**自己**的 `config.json` 里 `agent` 段判，
/// 口径与 [`crate::config::mode_from_config`] 逐项相同（显式 `mode` 优先；老配置看 `prompt`
/// 是否调度台模板、`tools_allow` 是否含 `dispatch_agent`）。推断为 `dispatch` 的实例**不作为
/// 按 workspace 派活的目标**（调用方显式 `name=` 点名的除外——明示指向由用户负责）。
///
/// 为什么非有这一道：同一工作区下常同时挂着调度台窗与干活窗（`workspace` 相同、都过身份探活），
/// 选窗不看人格就会把单派给调度台——它手上只有「继续派」这条路，于是层层转派、没人干活，
/// 而且没有任何报错。判据读实例自己的 config 而不是主 config：子实例启动时
/// `apply_config_file_to_env` 用的是自己那份，主 config 的身份只是推断值。
///
/// 读不到 / 坏 JSON / 没有 `agent` 段 → 放行（存量普通窗口没有 `agent` 段，行为与改造前一致）。
fn accepts_dispatch(dir: &Path) -> bool {
    let Ok(s) = std::fs::read_to_string(dir.join("config.json")) else {
        return true;
    };
    let Ok(v) = serde_json::from_str::<Value>(&s) else {
        return true;
    };
    match v.get("agent").filter(|a| a.is_object()) {
        Some(agent) => crate::config::mode_from_config(agent) != crate::config::MODE_DISPATCH,
        None => true,
    }
}

/// 读实例注册信息（instance.json）。
fn read_instance_meta(dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("instance.json")).ok()?).ok()
}

/// 身份探活：端口连通 **且** 该端口服务的 `/api/config` 回显的 instance_name 与期望一致。
/// 仅 TCP 探活会「探到别人家」（重启后端口被其他实例/进程复用 → 假在线、复用分派
/// 指错窗口），必须验身份——子实例启动带 REACT_INSTANCE_NAME，网关 /api/config 回显。
/// 同步实现（读超时 1.5s 兜底；connection: close 对端写完即关）。
fn identity_alive(port: u16, expect_name: &str) -> bool {
    use std::io::{Read, Write};
    if port == 0 || expect_name.is_empty() {
        return false;
    }
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let req = format!("GET /api/config HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf); // 超时按已收字节判定（响应小，通常已完整）
    String::from_utf8_lossy(&buf).contains(&format!("\"instance_name\":\"{expect_name}\""))
}

/// 解析一个 agent 实例的网络目标（端口）——`@名字` 派活与 `agents.call` 的唯一入口。
///
/// 为什么暴露这个窄口而不是让调用方自己读 `instance.json` + 探活：`identity_alive` 是
/// 「这个端口背后是不是那个 agent」的唯一判据（仅测端口连通会探到别人家，见其文档）。
/// 抄第二份 = 第二个 bug 源，故这里只暴露「名字 → 已验证的端口」。
///
/// fail-closed：名字非法 / 无注册目录 / meta 坏 / 自述名不符 / 端口为 0 / 身份探活不过，
/// 全部 Err（调用方据此回 K404，不猜端口、不退化成「随便连一个」）。
pub fn agent_target(name: &str) -> Result<u16, String> {
    validate_name(name)?;
    let dir = instance_dir(name);
    let meta = read_instance_meta(&dir)
        .ok_or_else(|| format!("未找到实例 {name}（.instances/{name}/instance.json 不存在或非法）"))?;
    // 自述名必须与请求名一致：目录名与 meta.name 不符说明注册表被手工改过，
    // 此时按目录名派活会打到「另一个 agent」上——比报错更难查。
    let meta_name = meta.get("name").and_then(Value::as_str).unwrap_or("");
    if meta_name != name {
        return Err(format!("实例注册信息自述名 {meta_name:?} 与请求名 {name:?} 不一致"));
    }
    let raw = meta.get("port").and_then(Value::as_u64).unwrap_or(0);
    if raw == 0 || raw > u16::MAX as u64 {
        return Err(format!("实例 {name} 的端口无效（{raw}）"));
    }
    let port = raw as u16;
    if !identity_alive(port, name) {
        return Err(format!("实例 {name} 未在线（端口 {port} 身份探活失败）"));
    }
    Ok(port)
}

/// 按**工作区**找已在线实例（S 轮 `dispatch` 的唯一入口）：`workspace → (name, port)`。
///
/// 与 `agent_target`（名字 → 端口）互补：调度 agent 只知道「活要派到哪个目录」，
/// 不知道那个目录的实例叫什么（名字由 `derive_name` 从文件夹名派生，用户可能手改过）。
///
/// 判据与 `list_instances` 逐项相同——**只认身份探活**（端口连通且 `/api/config` 回显的
/// 实例名一致），否则重启后端口被复用时会把活派到别人家。故这里复用同一对私有函数
/// （`read_instance_meta` / `identity_alive` / `same_workspace`），不另写一份比较逻辑。
///
/// 同名多实例（`foo` / `foo-2` 同工作区）时取**名字排序最前**的一个：`foo` < `foo-2`，
/// 即基名优先。返回 `None` = 该工作区当前没有在线实例，调用方据此回 K404 + hint
/// 指向 `ensure_instance`（**不猜端口、不回落本机**）。
pub fn find_online_by_workspace(workspace: &str) -> Option<(String, u16)> {
    if workspace.trim().is_empty() {
        return None;
    }
    let Ok(rd) = std::fs::read_dir(instances_root()) else {
        return None;
    };
    let mut hits: Vec<(String, u16)> = Vec::new();
    for entry in rd.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(meta) = read_instance_meta(&entry.path()) else {
            continue;
        };
        let name = meta.get("name").and_then(Value::as_str).unwrap_or("");
        if !name_is_valid(name) {
            continue;
        }
        // 目录名与自述名必须一致（与 agent_target 同一 fail-closed 判据）：
        // 注册表被手工改过时，按目录名派活会打到「另一个 agent」上。
        if entry.file_name().to_str() != Some(name) {
            continue;
        }
        let ws = meta.get("workspace").and_then(Value::as_str).unwrap_or("");
        if !same_workspace(ws, workspace) {
            continue;
        }
        // 调度台窗不收派单（见 accepts_dispatch）：跳过，继续找同工作区里真正干活的窗。
        // 全部被排除 → 本函数返回 None → 调用方走 auto_ensure 新建 solo 干活窗。
        if !accepts_dispatch(&entry.path()) {
            continue;
        }
        let raw = meta.get("port").and_then(Value::as_u64).unwrap_or(0);
        if raw == 0 || raw > u16::MAX as u64 {
            continue;
        }
        hits.push((name.to_string(), raw as u16));
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0));
    // v0.2.24：探活并行（与 list_instances 同一手法）。此前逐个串行探测，每个失联/占坑
    // 实例最多等 1.5s 读超时——同工作区历史实例一多，一次 dispatch 白等 16–43s。
    let probed: Vec<bool> = std::thread::scope(|s| {
        let handles: Vec<_> = hits
            .iter()
            .map(|(name, port)| {
                let name = name.clone();
                let port = *port;
                s.spawn(move || identity_alive(port, &name))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
    });
    let idx = probed.iter().position(|ok| *ok)?;
    hits.into_iter().nth(idx)
}

/// v0.2.24：在 `.instances/` 里找同工作区的已有实例，按 `created_at` 新→旧并行探活。
/// 返回 `(name, meta, online)`：有在线则返回最新的在线实例（复用）；全离线则返回最新的离线实例
/// （复活它，保留 memory 与历史会话，而不是无限新建 `-2/-3…` 后缀把旧记忆丢成孤儿）。
fn find_same_workspace_instance(workspace: &str) -> Option<(String, Value, bool)> {
    let rd = std::fs::read_dir(instances_root()).ok()?;
    let mut cands: Vec<(u64, String, Value)> = Vec::new();
    for entry in rd.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(meta) = read_instance_meta(&entry.path()) else {
            continue;
        };
        let name = meta.get("name").and_then(Value::as_str).unwrap_or("");
        if !name_is_valid(name) || entry.file_name().to_str() != Some(name) {
            continue;
        }
        let ws = meta.get("workspace").and_then(Value::as_str).unwrap_or("");
        if !same_workspace(ws, workspace) {
            continue;
        }
        // 调度台窗不作为「复用 / 复活」的候选（见 accepts_dispatch）：复用它是派单派到调度台，
        // 复活它则会把旧调度人格原样带回来。跳过之后调用方按同名冲突加后缀新建一个 solo 干活窗。
        if !accepts_dispatch(&entry.path()) {
            continue;
        }
        let created = meta.get("created_at").and_then(Value::as_u64).unwrap_or(0);
        cands.push((created, name.to_string(), meta.clone()));
    }
    cands.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let probed: Vec<bool> = std::thread::scope(|s| {
        let handles: Vec<_> = cands
            .iter()
            .map(|(_, name, meta)| {
                let name = name.clone();
                let port = meta.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                s.spawn(move || identity_alive(port, &name))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
    });
    let mut offline: Option<(String, Value, bool)> = None;
    for ((_, name, meta), online) in cands.into_iter().zip(probed) {
        if online {
            return Some((name, meta, true));
        }
        if offline.is_none() {
            offline = Some((name, meta, false));
        }
    }
    offline
}

/// 工作区路径规范化比较（casefold + 尾部斜杠归一；仅用于同名冲突判定，不做文件操作）。
fn same_workspace(a: &str, b: &str) -> bool {
    // v0.2.24：分隔符方向也归一（`D:/x` 与 `D:\\x` 是同一个工作区）。此前只做小写 + 去尾斜杠，
    // 同一工作区两种写法被判成两个 → 每次派活都新建实例后缀、旧实例 memory 成孤儿。
    let norm = |s: &str| {
        s.trim()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// spawn 自身 exe 为子实例（env 继承后覆盖 7 项 + agent 身份若干，见 create_instance 文档）。
/// 返回 pid。
/// 首建与复活（create_instance 的同工作区离线路径）共用：实例目录/config 由调用方准备
/// （复活保留旧 config/会话），meta 落盘亦归调用方（两者 meta 字段口径不同）。
///
/// `agent` 由调用方传入而非在此读 instance.json：首次建窗时 `instance.json` 还没写
/// （meta 要等 pid 才能落盘），此处若回头读文件只会读到上一轮的旧身份——新建的 agent 会
/// 悄悄继承前一个实例的人格。故身份从参数进，落盘顺序与 spawn 顺序解耦。
fn spawn_self(
    dir: &Path,
    name: &str,
    workspace: &str,
    port: u16,
    agent: Option<&crate::agent_identity::AgentProfile>,
) -> Result<u64, String> {
    let mut cmd = self_command(dir, name, workspace, port, agent)?;
    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn 实例进程失败: {e}"))?;
    Ok(u64::from(child.id()))
}

/// 构造「spawn 自身」的 Command（不 spawn）：env 覆盖全在这里，便于用例直接检视
/// `get_envs()`——断言「注入了什么、**没有**注入什么」才可能被验证。只探 `to_env()` 的返回
/// 值是不够的：漏传 SKILLS_DIR 这类约束一旦被写进 spawn 现场，就再也测不到了。
fn self_command(
    dir: &Path,
    name: &str,
    workspace: &str,
    port: u16,
    agent: Option<&crate::agent_identity::AgentProfile>,
) -> Result<std::process::Command, String> {
    let ws = PathBuf::from(workspace);
    let exe = std::env::current_exe().map_err(|e| format!("定位自身 exe 失败: {e}"))?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.env("REACT_FRONTEND", "web")
        .env("WORKSPACE_ROOT", ws.canonicalize().unwrap_or(ws))
        .env("WEB_ADDR", format!("127.0.0.1:{port}"))
        .env("MEMORY_DATA_DIR", dir.join("memory"))
        .env("AGENT_STREAM_DIR", dir.join("stream"))
        .env("CONFIG_FILE", dir.join("config.json"))
        .env("REACT_INSTANCE_NAME", name)
        // v10：工具能力锚点。子实例把 WORKSPACE_ROOT 换成**用户项目目录**（这正是
        // 「新窗口」的全部意义），而看板/画像 CLI 住在代码根——不显式传，三处门控
        // 会在项目目录里找不到 scripts/board.py，于是提示词里看板段整段消失、
        // CLI 也调不到：子窗口的看板永远收不到任务。显式给代码根，与主窗口同源。
        .env("RSI_HOME", crate::config::rsi_home());
    // P1 多专业 agent：身份三件套（role / 人格文件 / 附录开关）+ 能力收窄两件套
    // （skills_allow / tools_allow）由 AgentProfile 统一给，此处不拼字符串。
    //
    // 注意这里**不传** `SKILLS_DIR`：技能池全局共享一份，agent 之间的差异是「挂其中哪几个」
    // （白名单收窄视图），不是各带一套目录。按 agent 分发 SKILLS_DIR 会让池分叉——同一个
    // 技能在每个实例各存一份，更新一个漏一个，而用户以为自己在管理一个池。父进程的
    // SKILLS_DIR 靠**继承**落到子进程，这正是「共享一份」的实现方式，故不得覆盖。
    //
    // 也**不传** `LLM_MODEL`：子实例启动时 `apply_config_file_to_env` 会用自己的
    // config.json 覆盖它，靠 env 定模型会被静默顶掉。模型走落盘（见 create_instance）。
    // 身份 env 一律**先全摘、再按参数设**。`Command` 默认继承父进程 env，而调度台自己
    // 身上就带着 `AGENT_ROLE` / `AGENT_SYSTEM_PROMPT_FILE` / `AGENT_SYSTEM_PROMPT`：
    //
    // - 无身份的子窗若只「不设置」，就会继承调度人格——它开出来也以为自己不干活，
    //   派出去的活原地打转，而且没有任何报错；
    // - 有身份的也要摘：显式 profile 只能表达 role / 人格文件 / 白名单，表达不了
    //   `AGENT_SYSTEM_PROMPT`（整段覆盖，优先级**最高**）。父进程配了 system_prompt
    //   时，子窗的 role 会被它静默顶掉——「我给了人格，跑的还是上一份」。
    //
    // 一句话：身份只能从参数进，不能从继承来。与「新建分支不读 instance.json」是同一个
    // 坑的两面。
    for k in AGENT_IDENTITY_ENV {
        cmd.env_remove(k);
    }
    if let Some(p) = agent.filter(|p| !p.is_empty()) {
        for (k, v) in p.to_env() {
            cmd.env(k, v);
        }
        tracing::info!("实例 {name} 携带 agent 身份: {}", p.summary());
    }
    // 0.3.2：桌面壳是 GUI 子系统，spawn 控制台宿主 exe 不隐藏会弹黑框（auto_ensured 拉起
    // 任务实例时用户看到的「任务窗口」）。任务 agent 改为后台无窗运行：进度/回执都在主窗
    // 折叠执行过程里看，点任务卡再看详情；看板保留总览。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(cmd)
}

/// 决定本次 spawn 用哪个 agent 身份：**显式给的优先**，没给时只有「复用 / 复活」才沿用
/// 旧 `instance.json` 的 `agent` 段（`inherit`）。
///
/// `inherit` 由调用方按「目录已存在 **且** meta 里的工作区与本次相同」判定，不在这里读
/// meta：新建分支若回头读文件，读到的是上一轮的旧身份（见 [`spawn_self`] 文档），新建的
/// agent 会悄悄继承前一个实例的人格。
///
/// 旧身份读坏了返回 `Err` 而不是静默 None：复活一个实例却把人格丢了，正是本次要根治的
/// 静默失效——窗口开出来是「普通窗口」，没人知道为什么。
fn resolve_agent(
    dir: &Path,
    agent: Option<&crate::agent_identity::AgentProfile>,
    inherit: bool,
) -> Result<Option<crate::agent_identity::AgentProfile>, String> {
    if let Some(p) = agent.filter(|p| !p.is_empty()) {
        p.validate()?;
        return Ok(Some(p.clone()));
    }
    if !inherit {
        return Ok(None);
    }
    match crate::agent_identity::read_agent_strict(dir) {
        Ok(p) if !p.is_empty() => Ok(Some(p)),
        Ok(_) => Ok(None),
        Err(e) => Err(format!("沿用旧身份失败: {e}")),
    }
}

/// 建实例并 spawn 自身（`name` 传 None → 自动取工作区文件夹名）。同步实现（含就绪等待，
/// 最多 ~15s），调用方需放 spawn_blocking。
///
/// 同名目录已存在时（目录即注册表）：
/// - meta.workspace 与本次相同且在线（身份探活）→ 直接复用（返回原 url，不重复 spawn）
/// - meta.workspace 与本次相同但离线 → 复活（换新端口，memory/config 保留，会话延续；
///   stopped 标记随 meta 重写自然清除）
/// - meta.workspace 与本次不同 → 名字尾部加 `-2`/`-3`… 找空位
/// - 目录存在但无 instance.json（脏目录/start-window.cmd 手工实例）→ 视为被占加后缀
///   （不收编：无 meta 即无法身份探活，避免与手工实例双进程同目录互踩）
///
/// spawn 自身 env 继承父进程后覆盖 7 项：WORKSPACE_ROOT / WEB_ADDR / MEMORY_DATA_DIR /
/// AGENT_STREAM_DIR / CONFIG_FILE / REACT_INSTANCE_NAME / REACT_FRONTEND。
/// 其余（LLM_*、SEARCH_* 等）照常继承——子实例默认同模型配置（config.json 亦复制）。
pub fn create_instance(name: Option<&str>, workspace: &str) -> Result<Value, String> {
    create_instance_with_agent(name, workspace, None)
}

/// 建实例并带上专业 agent 身份（P1）。`agent` 为 None/全空时与 [`create_instance`] 逐项相同。
///
/// 身份的两条投递通道是分开的，别混：
/// - **env**（`AGENT_ROLE` / `AGENT_SYSTEM_PROMPT_FILE` / `AGENT_SKILLS_APPENDIX` /
///   `AGENT_SKILLS_ALLOW` / `AGENT_TOOLS_ALLOW`）由 `spawn_self` 注入，agent-loop 作为
///   InProcess 插件直接读宿主 env；
/// - **落盘**（`model`）写进子实例的 `config.json`，**不能**走 env：子进程启动时
///   `apply_config_file_to_env` 无条件用自己的 config 覆盖 `LLM_MODEL`，靠 env 定模型会被
///   静默顶掉，症状是「我指定了模型，跑的还是父进程那个」。
///
/// `SKILLS_DIR` 一律不传：技能池全局共享一份，agent 只挂其中几个。
pub fn create_instance_with_agent(
    name: Option<&str>,
    workspace: &str,
    agent: Option<&crate::agent_identity::AgentProfile>,
) -> Result<Value, String> {
    // 注意 `agent = None` 的语义：本函数**不**替你写 `agent.mode`，新窗的 config 里
    // 就只剩「复制主 config 再摘掉全部身份键」的结果（`agent` 段可能整个是空对象）。
    // 空 `agent` 段在 `config::mode_from_config` 里会被推断成 **dispatch**（老配置迁移器
    // 随后补 `DEFAULT_TOOLS_ALLOW`，含 `dispatch_agent`），于是这个窗拿到派来的活会继续
    // 往别处派。要「干活的窗」的调用方（`ensure_workspace_instance` / `ensure_instance`）
    // 必须显式传 `AgentProfile { mode: Some("solo"), .. }`。
    // 显式身份先校验（fail fast：参数写错不该等到 spawn 前才报）。None / 全空 = 「没说」，
    // 是否沿用旧身份由下面的「复用 / 复活」判定决定，故此处不提前归一成 None。
    if let Some(p) = agent.filter(|p| !p.is_empty()) {
        p.validate()?;
    }
    let ws = PathBuf::from(workspace);
    if !ws.is_dir() {
        return Err(format!("工作区路径不存在或不是目录: {workspace}"));
    }
    // ── 定名：显式指定 → 校验；否则自动派生 + 同名冲突分派（复用/复活/加后缀）──
    let name = match name {
        Some(n) => {
            validate_name(n)?;
            n.to_string()
        }
        None => {
            // v0.2.24：先找同工作区的已有实例——在线复用、离线复活（保留 memory 与历史会话），
            // 而不是因为基础名被别的工作区占了就一路新建 `-N` 后缀（旧实例会话记忆变孤儿，
            // 注册表越堆越大，后续按工作区探活越来越慢）。
            if let Some((name, meta, online)) = find_same_workspace_instance(workspace) {
                if online {
                    let port = meta.get("port").and_then(Value::as_u64).unwrap_or(0);
                    return Ok(json!({
                        "ok": true, "reused": true, "name": name, "port": port,
                        "url": format!("http://127.0.0.1:{port}"),
                        "pid": meta.get("pid").and_then(Value::as_u64).unwrap_or(0),
                    }));
                }
                name
            } else {
                let base = derive_name(workspace);
                let dir = instance_dir(&base);
                if !dir.exists() {
                    base
                } else {
                    // 同名不同工作区 / 脏目录：加后缀找空位
                    (2..100)
                        .find(|i| !instance_dir(&format!("{base}-{i}")).exists())
                        .map(|i| format!("{base}-{i}"))
                        .ok_or("实例目录命名冲突（2-99 后缀均被占用）")?
                }
            }
        }
    };
    let dir = instance_dir(&name);
    // 身份解析：显式给的优先；没给时**只在复用 / 复活分支**沿用旧 instance.json 的 agent
    // 段（目录已存在且 meta 里的工作区与本次相同）。新建目录、异工作区（含脏目录加后缀）
    // 一律按「无身份」——理由见 spawn_self 文档。
    let inherit = read_instance_meta(&dir)
        .map(|m| {
            let prev = m.get("workspace").and_then(Value::as_str).unwrap_or("");
            same_workspace(prev, workspace)
        })
        .unwrap_or(false);
    let agent = resolve_agent(&dir, agent, inherit)?;
    let port = find_free_port(8711).ok_or("8711-8910 无空闲端口")?;
    std::fs::create_dir_all(dir.join("memory")).map_err(|e| format!("建实例目录失败: {e}"))?;
    std::fs::create_dir_all(dir.join("stream")).map_err(|e| format!("建实例目录失败: {e}"))?;
    // 首次建窗：复制主 config.json（独立热写域，key 免重配）；复活保留旧 config
    let cfg = dir.join("config.json");
    if !cfg.exists() {
        let main_cfg = main_config_file();
        if main_cfg.exists() {
            copy_config_without_persona(&main_cfg, &cfg)?;
        }
    }
    // 模型与运行模式必须在 spawn_self 之前落盘到子实例 config.json：子进程启动时
    // `apply_config_file_to_env` 读 config.json 覆盖 env，晚于 spawn 写盘会让首轮直接
    // 用错模型/权限（尤其 Worker 的 solo 模式会被父实例 dispatch 工具白名单卡死）。
    let model = agent.as_ref().and_then(|p| p.model.clone());
    let mode = agent.as_ref().and_then(|p| p.mode.clone());
    if model.is_some() || mode.is_some() {
        let mut cfgv: Value = match std::fs::read_to_string(&cfg) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("实例 config.json 非法: {e}"))?,
            Err(_) => json!({}),
        };
        if !cfgv.is_object() {
            cfgv = json!({});
        }
        apply_agent_to_instance_config(&mut cfgv, model.as_deref(), mode.as_deref());
        std::fs::write(&cfg, serde_json::to_string_pretty(&cfgv).unwrap())
            .map_err(|e| format!("写实例 config.json 失败: {e}"))?;
    }
    let pid = spawn_self(&dir, &name, workspace, port, agent.as_ref())?;
    let mut meta = json!({
        "name": name,
        "pid": pid,
        "port": port,
        "workspace": workspace,
        "created_at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    });
    // agent 段只在真有身份时写：存量实例无此键 = 全 None = 行为与改造前逐项相同。
    if let Some(p) = &agent {
        meta.as_object_mut()
            .unwrap()
            .insert("agent".into(), p.to_meta());
    }
    std::fs::write(dir.join("instance.json"), serde_json::to_string_pretty(&meta).unwrap())
        .map_err(|e| format!("写 instance.json 失败: {e}"))?;
    remember_workspace(workspace); // 下次主实例启动默认恢复该工作区
    // 等待子实例 HTTP 就绪（最多 ~15s），避免前端打开过早拿连接拒绝。
    // 用 identity_alive 而非纯 port_alive：TCP 连通不代表装配完成，也不代表这个端口
    // 就是刚 spawn 的实例（端口复用会探到别人家）。/api/config 能回显 instance_name
    // 才说明子实例已装配并监听，POST 立刻返回；每 100ms 探一次，就绪即退出。
    for _ in 0..150 {
        if identity_alive(port, &name) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(json!({"ok": true, "name": name, "port": port, "url": format!("http://127.0.0.1:{port}"), "pid": pid}))
}

/// 弹原生文件夹选择对话框（host 所在机器；PowerShell STA FolderBrowserDialog）。
/// 用户取消/无选择 → Err。同步阻塞直至用户操作完毕，调用方需放 spawn_blocking。
///
/// 结果走临时文件而非 stdout：外层受限环境会向子进程 stdout 追加自身错误文本
/// 且无分隔符直拼（曾把沙箱的 "can't open file for write !" 直接拼进路径尾部），
/// stdout 解析不可靠——只认结果文件，stdout/stderr 全部忽略。
pub fn pick_folder() -> Result<String, String> {
    let out_file = std::env::temp_dir().join(format!(
        "react-agent-pick-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_file(&out_file); // 清理同参残留（幂等）
    let out_ps = out_file.to_string_lossy().replace('\'', "''");
    // 置顶两代方案（用户实测第一代「时好时坏」）：
    // 一代：owner 窗体 Show()+Focus() 抢前台 → 依赖 Windows 前台锁放行。后台进程（host spawn
    //      的 powershell）申请激活**可能被防抢焦点机制拒绝**（取决于点击后 1-2s 内用户是否
    //      有其他焦点操作）→ 激活被拒时弹窗落在非置顶层被浏览器压住——竞态，随机复现。
    // 二代（当前）：**不再依赖前台激活**。SetWindowPos(HWND_TOPMOST) 无需前台权限，后台进程
    //      可钉自己的窗口 → ShowDialog 期间用 Timer 每 150ms 经 EnumWindows 找出 $top 的
    //      owned 可见窗（即对话框本体，GetWindow(GW_OWNER)==$top 精确圈定，绝不误伤浏览器）
    //      钉到 HWND_TOPMOST。$top.Show()+Focus() 保留（激活放行时顺带拿到焦点）。
    // 脚本用 raw string + __OUT__ 占位替换（内含 C# 块大量花括号，format! 转义不可读）。
    let script = r#"
Add-Type -AssemblyName System.Windows.Forms | Out-Null
Add-Type -AssemblyName System.Drawing | Out-Null
$top = New-Object System.Windows.Forms.Form
$top.TopMost = $true; $top.ShowInTaskbar = $false; $top.FormBorderStyle = 'None'
$top.Size = New-Object System.Drawing.Size(1, 1)
$top.StartPosition = 'Manual'; $top.Location = New-Object System.Drawing.Point(-32000, -32000)
$top.Show(); $top.Focus() | Out-Null
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class WinPin {
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lp);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hWnd, uint uCmd);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hWnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
}
'@
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 150
$timer.Add_Tick({
  $cb = [WinPin+EnumWindowsProc]{ param($h, $lp)
    if (([WinPin]::GetWindow($h, 4) -eq $top.Handle) -and [WinPin]::IsWindowVisible($h)) {
      [WinPin]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 19) | Out-Null
    }
    $true }
  [WinPin]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
})
$timer.Start()
$d = New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description = '选择工作区文件夹'; $d.ShowNewFolderButton = $true
$r = $d.ShowDialog($top)
$timer.Stop(); $top.Hide()
if ($r -eq [System.Windows.Forms.DialogResult]::OK) {
[System.IO.File]::WriteAllText('__OUT__', $d.SelectedPath) }
"#
    .replace("__OUT__", &out_ps);
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-STA", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW：GUI 进程 spawn 控制台程序不闪黑框
        .output()
        .map_err(|e| format!("启动文件夹选择器失败: {e}"))?;
    let path = std::fs::read_to_string(&out_file)
        .unwrap_or_default()
        .trim_start_matches('\u{feff}') // 防编码器写 BOM
        .trim()
        .to_string();
    let _ = std::fs::remove_file(&out_file);
    if path.is_empty() {
        if out.status.success() {
            return Err("未选择文件夹".into());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("文件夹选择器异常: {}", err.trim()));
    }
    Ok(path)
}

/// 实例清单：扫 .instances/ 读 instance.json + 探活标注 online/offline。
/// 探活并行（thread::scope）：离线实例的 connect 失败退避 ~1-2s/个，串行会线性放大
/// （3 个离线实例 6s+，前端列表干等）；并行后整体 ≈ 最慢一个。
pub fn list_instances() -> Vec<Value> {
    let mut metas: Vec<Value> = Vec::new();
    let Ok(rd) = std::fs::read_dir(instances_root()) else {
        return metas;
    };
    for entry in rd.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(meta) = read_instance_meta(&entry.path()) else {
            continue;
        };
        let name = meta.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let port = meta.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        metas.push(json!({
            "name": name, "port": port,
            "workspace": meta.get("workspace").cloned().unwrap_or(Value::Null),
            "stopped": meta.get("stopped").cloned().unwrap_or(json!(false)),
            "pid": meta.get("pid").cloned().unwrap_or(json!(0)),
            "created_at": meta.get("created_at").cloned().unwrap_or(json!(0)),
            // 身份回显（P1）：列表要能显示「这个窗口是谁」。无 agent 段 = null（存量实例）。
            "agent": meta.get("agent").cloned().unwrap_or(Value::Null),
        }));
    }
    // online = 身份探活（端口连通且 /api/config 回显的实例名一致）——仅测端口会
    // 「探到别人家」：重启后端口被其他实例/进程复用时假报在线（迭代五遗留观察）
    let probes: Vec<bool> = std::thread::scope(|s| {
        let handles: Vec<_> = metas
            .iter()
            .map(|m| {
                let name = m["name"].as_str().unwrap_or("").to_string();
                let port = m["port"].as_u64().unwrap_or(0) as u16;
                s.spawn(move || identity_alive(port, &name))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
    });
    let mut out: Vec<Value> = metas
        .into_iter()
        .zip(probes)
        .map(|(mut meta, online)| {
            let port = meta["port"].as_u64().unwrap_or(0);
            meta["online"] = json!(online);
            meta["url"] = json!(format!("http://127.0.0.1:{port}"));
            meta
        })
        .collect();
    out.sort_by(|a, b| {
        a.get("name").and_then(Value::as_str).unwrap_or("").cmp(b.get("name").and_then(Value::as_str).unwrap_or(""))
    });
    out
}

/// 停止实例：杀 instance.json 记录的 pid，并打 `stopped:true` 标记（数据目录保留，
/// 同工作区 POST 复活路径重写 meta 清除标记；实例列表据此标注「已手动停止」）。
pub fn stop_instance(name: &str) -> Result<Value, String> {
    validate_name(name)?;
    let dir = instance_dir(name);
    let mut meta = read_instance_meta(&dir).ok_or_else(|| format!("实例 {name} 不存在"))?;
    let pid = meta.get("pid").and_then(Value::as_u64).ok_or("instance.json 缺 pid")?;
    // N2：/T 杀整棵进程树——host 直接子进程只有 guest 插件壳，python/node 的
    // worker 都挂在下面；不带 /T 会孤儿化它们（端口/内存泄漏，下次 spawn 撞占）。
    let out = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output()
        .map_err(|e| format!("taskkill 失败: {e}"))?;
    if !out.status.success() {
        // 进程可能已退出（探活误报/用户手工关）——清 pid 视为已停
        tracing::warn!("taskkill pid {pid} 非零退出（可能已退出）: {}", String::from_utf8_lossy(&out.stderr));
    }
    meta["stopped"] = json!(true); // 手工停止语义：按需复活列表标注（写失败仅影响该语义）
    let _ = std::fs::write(dir.join("instance.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
    Ok(json!({"ok": true, "name": name, "stopped": pid}))
}

#[cfg(test)]
mod tests {
    use super::*;

    // env 是进程全局资源：Rust 测试默认并行，两个用例同时改 BASH_COMMAND_ALLOW 会互相
    // 污染。所有改 env 的用例必须持这把锁；只读取的用例不受影响。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 全覆盖守卫（env 侧）：to_env 发出的每个 env 名都必须在摘除表里。
    /// 用子集方向——`model` 刻意不进 env（走落盘），`SKILLS_DIR` 刻意不进（全局共享），
    /// 不能拿「表 ⊆ 发出」或相等去卡。漏登 `BASH_COMMAND_ALLOW` 会让无身份子窗继承父窗
    /// 收窄的命令白名单，且没有任何报错。
    #[test]
    fn 身份env表覆盖to_env全字段() {
        use crate::agent_identity::AgentProfile;
        let p = AgentProfile {
            role: Some("数据分析".into()),
            model: Some("m1".into()),
            system_prompt_file: Some("D:\\p.md".into()),
            appendix: Some("off".into()),
            skills_allow: Some(vec!["a".into()]),
            tools_allow: Some(vec!["b".into()]),
            bash_allow: Some(vec!["python scripts/board.py".into()]),
            mode: None,
            kind: None,
            provider: None,
            writable_roots: None,
        };
        let emitted: Vec<(String, String)> = p.to_env();
        assert!(emitted.iter().any(|(k, _)| k == "BASH_COMMAND_ALLOW"), "全 Some 必须发出 bash 白名单");
        for (k, _) in &emitted {
            assert!(
                AGENT_IDENTITY_ENV.contains(&k.as_str()),
                "to_env 发出 {k} 但摘除表没有它——无身份子窗会静默继承: {emitted:?}"
            );
        }
    }

    /// 全覆盖守卫（落盘侧）：to_meta 发出的身份键必须在摘除表里。
    /// `model` 是唯一例外——它走 `llm.model` 落盘，不是人格键；`system_prompt` / `prompt`
    /// 由 config 直接持有，不经 to_meta。子集方向同样适用：漏登 `bash_allow` 会让子窗
    /// config 带回父窗的命令白名单。
    #[test]
    fn 身份键表覆盖to_meta全字段() {
        use crate::agent_identity::AgentProfile;
        let p = AgentProfile {
            role: Some("数据分析".into()),
            model: Some("m1".into()),
            system_prompt_file: Some("D:\\p.md".into()),
            appendix: Some("off".into()),
            skills_allow: Some(vec!["a".into()]),
            tools_allow: Some(vec!["b".into()]),
            bash_allow: Some(vec!["python scripts/board.py".into()]),
            mode: None,
            kind: None,
            provider: None,
            writable_roots: None,
        };
        let meta = p.to_meta();
        let obj = meta.as_object().unwrap();
        assert!(obj.contains_key("bash_allow"), "全 Some 必须发出 bash_allow");
        for k in obj.keys() {
            if k == "model" {
                continue; // 落盘模型键，不是身份键
            }
            assert!(
                AGENT_IDENTITY_KEYS.contains(&k.as_str()),
                "to_meta 发出 {k} 但摘除表没有它——子窗 config 会静默继承: {meta:?}"
            );
        }
        for k in ["role", "system_prompt_file", "appendix", "skills_allow", "tools_allow", "bash_allow"] {
            assert!(obj.contains_key(k), "to_meta 漏发身份键 {k}: {meta:?}");
        }
    }

    /// 无身份 spawn 的 env 盲区：父进程带 BASH_COMMAND_ALLOW 时，`self_command(None)`
    /// 必须先摘后建，不能让父窗收窄静默继承到子窗。这是 01079 之后仍未覆盖的真实缺口。
    #[test]
    fn 无身份spawn不继承父进程bash白名单() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join("ra-instance-spawn-no-bash-allow");
        let _ = std::fs::create_dir_all(&dir);
        let ws = dir.to_string_lossy().to_string();
        const KEY: &str = "BASH_COMMAND_ALLOW";
        const SENTINEL: &str = "python scripts/board.py";
        let old = std::env::var_os(KEY);
        std::env::set_var(KEY, SENTINEL);
        let cmd = self_command(&dir, "ws-a", &ws, 8799, None).unwrap();
        let leaked: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .filter(|k| k == KEY)
            .collect();
        match old {
            Some(v) => std::env::set_var(KEY, v),
            None => std::env::remove_var(KEY),
        }
        assert!(leaked.is_empty(), "无身份子窗继承了父进程 {KEY}: {leaked:?}");
    }

    #[test]
    fn 实例名校验_含中文() {
        assert!(validate_name("b").is_ok());
        assert!(validate_name("ws-2_3").is_ok());
        assert!(validate_name("AI错误收集").is_ok()); // 自动派生自中文文件夹名
        assert!(validate_name("my-app").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("a/b").is_err()); // 路径分隔符拒绝（目录名安全底线）
        assert!(validate_name("a\\b").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a b c").is_ok()); // 中间空格允许（合法目录名）
        assert!(validate_name(" a").is_err()); // 首空格拒绝
        assert!(validate_name(&"好".repeat(33)).is_err()); // 超长（chars 计数）
    }

    #[test]
    fn 实例名派生_取文件夹名() {
        assert_eq!(derive_name("D:\\projects\\my-app"), "my-app");
        assert_eq!(derive_name("/home/u/AI错误收集/"), "AI错误收集");
        assert_eq!(derive_name("C:\\"), "ws"); // 空末段回退
        assert_eq!(derive_name("D:/a/b/trailing..."), "trailing"); // 尾点裁剪（Windows 目录名限制）
        assert_eq!(derive_name("D:\\x\\a*b?c"), "a-b-c"); // 非法字符替换
        assert_eq!(derive_name(&format!("D:\\{}", "长".repeat(40))), "长".repeat(32)); // 截 32
    }

    #[test]
    fn 工作区相同判定_大小写与尾斜杠() {
        assert!(same_workspace("C:\\A\\b", "c:\\a\\b\\"));
        assert!(same_workspace("D:/software/rsi-agent", "D:\\software\\rsi-agent\\"));
        assert!(!same_workspace("C:\\A\\b", "C:\\A\\b2"));
    }

    #[test]
    fn 端口探测返回可绑定端口() {
        let p = find_free_port(8711).expect("应找到空闲端口");
        assert!(TcpListener::bind(("127.0.0.1", p)).is_ok());
    }

    /// 身份探活：起一个只会回固定 /api/config 响应的假服务（两次 accept 供两次探活）。
    #[test]
    fn 身份探活_名字匹配才在线() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let body = r#"{"ok":true,"config":{"instance_name":"ws-a","model":"m"}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let h = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = l.accept() {
                    use std::io::{Read, Write};
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf);
                    let _ = s.write_all(resp.as_bytes());
                } // s 在此 drop → connection close → 客户端 read_to_end 收尾
            }
        });
        assert!(identity_alive(port, "ws-a"), "名字一致 → 在线");
        assert!(!identity_alive(port, "ws-b"), "名字不符 = 别人家，必须离线");
        h.join().unwrap();
    }

    #[test]
    fn 身份探活_端口未监听即离线() {
        // bind 后立刻 drop：拿到一个当前必然无人监听的端口
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert!(!identity_alive(port, "ws-a"));
        assert!(!identity_alive(0, "ws-a")); // port=0 卫语句
        assert!(!identity_alive(port, "")); // 空名卫语句
    }

    /// 看板命名空间（`T-` / `I-`）必须留给看板：群聊 `@名字` 要先认看板引用再认 agent 名，
    /// 若 agent 能叫 `T-20261215-06`，同一个 `@T-...` 就是两种东西，消歧规则退化成玄学。
    #[test]
    fn agent名拒绝看板前缀() {
        for bad in ["T-1", "t-1", "I-9", "i-abc", "T-", "I-"] {
            assert!(validate_name(bad).is_err(), "{bad} 应被拒绝");
        }
        // 报错要说明原因（不是笼统的字符集错误），否则用户只会看到一句莫名的话
        assert!(validate_name("T-1").unwrap_err().contains("T- 或 I-"));
        // 只是「以 T-/I- 开头」被拒，其它位置不受影响
        for ok in ["T1", "IT-x", "my-T-1", "数据分析"] {
            assert!(validate_name(ok).is_ok(), "{ok} 应通过");
        }
    }

    /// 实例列表回显 agent 段（P1）：无 agent 段 = null，不能是 `{}`——前端据此区分
    /// 「普通窗口」与「有身份的 agent」，写 `{}` 会让两者长得一样。
    #[test]
    fn agent段往返与列表回显() {
        use crate::agent_identity::AgentProfile;
        let p = AgentProfile {
            role: Some("数据分析".into()),
            model: Some("deepseek-v4.1-flash".into()),
            system_prompt_file: None,
            appendix: Some("off".into()),
            skills_allow: Some(vec!["deep-research".into()]),
            tools_allow: Some(vec![]),
            bash_allow: Some(vec!["python scripts/board.py".into()]),
            mode: None,
            kind: None,
            provider: None,
            writable_roots: None,
        };
        let back = AgentProfile::from_meta(Some(&p.to_meta())).unwrap();
        assert_eq!(p, back);
        // 空 profile 的 to_meta 是 {}，但落盘路径根本不会写这一键（is_empty 过滤），
        // 所以「存量实例 → agent:null」这条路径成立。
        assert!(AgentProfile::default().to_meta().as_object().unwrap().is_empty());
        assert_eq!(AgentProfile::default(), AgentProfile::from_meta(None).unwrap());
    }

    /// spawn 现场断言：agent 身份进 env，但 `SKILLS_DIR` / `LLM_MODEL` 绝不进。
    ///
    /// 这是 P1 唯一的「实现级」守卫——技能池共享不是靠文档约定的，是靠这条 env 列表没有
    /// 那一行。改 `self_command` 时若顺手加了 `SKILLS_DIR`（为了「让每个 agent 有自己的
    /// 技能」），本用例立刻红。
    #[test]
    fn spawn_self_passes_agent_env_not_skills_dir() {
        use crate::agent_identity::AgentProfile;
        let dir = std::env::temp_dir().join("ra-instance-spawn-env");
        let _ = std::fs::create_dir_all(&dir);
        let ws = dir.to_string_lossy().to_string();
        let p = AgentProfile {
            role: Some("数据分析".into()),
            model: Some("m1".into()),
            system_prompt_file: None,
            appendix: Some("off".into()),
            skills_allow: Some(vec!["a".into(), "b".into()]),
            tools_allow: Some(vec![]),
            bash_allow: Some(vec![]),
            mode: None,
            kind: None,
            provider: None,
            writable_roots: None,
        };
        let cmd = self_command(&dir, "ws-a", &ws, 8799, Some(&p)).unwrap();
        let env: Vec<(String, String)> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
            })
            .collect();
        let get = |k: &str| env.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
        assert_eq!(get("AGENT_ROLE").as_deref(), Some("数据分析"));
        assert_eq!(get("AGENT_SKILLS_APPENDIX").as_deref(), Some("off"));
        assert_eq!(get("AGENT_SKILLS_ALLOW").as_deref(), Some("a,b"));
        assert_eq!(get("AGENT_TOOLS_ALLOW").as_deref(), Some("-"), "空集必须落哨兵");
        assert_eq!(get("BASH_COMMAND_ALLOW").as_deref(), Some("-"), "bash 空集同样落哨兵");
        assert_eq!(get("REACT_INSTANCE_NAME").as_deref(), Some("ws-a"));
        // 硬约束：这两项不出现
        assert!(get("SKILLS_DIR").is_none(), "技能池必须共享一份: {env:?}");
        // 身份 env 一律先摘后设：profile 表达不了 AGENT_SYSTEM_PROMPT（整段覆盖、优先级
        // 最高），留着继承值会把 role 静默顶掉。
        assert!(get("AGENT_SYSTEM_PROMPT").is_none(), "整段覆盖必须摘掉: {env:?}");
        assert!(get("LLM_MODEL").is_none(), "模型走落盘，走 env 会被子实例 config 顶掉: {env:?}");
        // 无身份时不得注入身份五项（注意 `AGENT_STREAM_DIR` 是基础 env，不在此列）
        let cmd = self_command(&dir, "ws-a", &ws, 8799, None).unwrap();
        // 直接复用实现里的常量：手抄一份名单，加键时必然漏（`prompt` 就是这么漏掉的）。
        let identity_keys: &[&str] = AGENT_IDENTITY_ENV;
        // `env_remove` 会在 get_envs() 里留下 (k, None)——只把**真有值**的算泄漏，
        // 摘除条目本身就是我们想要的（父进程带身份时子窗不得继承）。
        let leaked: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .filter(|k| identity_keys.contains(&k.as_str()))
            .collect();
        assert!(leaked.is_empty(), "无 agent 身份时不得注入身份 env: {leaked:?}");
    }

    /// 身份解析：显式给的覆盖一切；没给时只有「复用 / 复活」沿用旧身份，新建不继承。
    ///
    /// 钉的是缺陷本身：`ensure_instance` / 「新窗口」建子窗时一律传 `None`，spawn 现场没有
    /// 任何 `AGENT_*`，窗口开出来是「普通窗口」——人格与白名单全丢，且没有报错。
    #[test]
    fn agent身份_复活沿用旧身份而新建不继承() {
        use crate::agent_identity::AgentProfile;
        let dir = std::env::temp_dir().join("ra-instance-resolve-agent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 目录里还没有 instance.json：新建 → 无身份（不是 Err）
        assert_eq!(resolve_agent(&dir, None, false).unwrap(), None);
        // 即使允许继承，没有旧文件也只是「没身份」
        assert_eq!(resolve_agent(&dir, None, true).unwrap(), None);

        let old = AgentProfile { role: Some("调度".into()), ..Default::default() };
        std::fs::write(
            dir.join("instance.json"),
            json!({ "name": "ws-a", "workspace": "D:\\ws-a", "agent": old.to_meta() }).to_string(),
        )
        .unwrap();
        // 复活（inherit=true）→ 沿用旧身份
        assert_eq!(resolve_agent(&dir, None, true).unwrap(), Some(old.clone()));
        // 新建 / 异工作区（inherit=false）→ 不读文件，按无身份
        assert_eq!(resolve_agent(&dir, None, false).unwrap(), None);
        // 显式身份优先，哪怕在复活分支
        let new = AgentProfile { role: Some("数据分析".into()), ..Default::default() };
        assert_eq!(resolve_agent(&dir, Some(&new), true).unwrap(), Some(new));
        // 显式传「全空 profile」= 没说，与 None 同义 → 仍可继承
        assert_eq!(
            resolve_agent(&dir, Some(&AgentProfile::default()), true).unwrap(),
            Some(old)
        );

        // 旧 instance.json 的 agent 段坏掉：必须报错，不能静默退化成「无身份」
        std::fs::write(
            dir.join("instance.json"),
            json!({ "workspace": "D:\\ws-a", "agent": { "skills_allow": "x" } }).to_string(),
        )
        .unwrap();
        let e = resolve_agent(&dir, None, true).unwrap_err();
        assert!(e.contains("skills_allow"), "报错要点名坏键: {e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 复制主 config 给新实例时摘掉人格，其余键逐项保留。
    ///
    /// 钉的是「主窗钉了调度人格 → 每个新窗口都变成调度台」这条静默失效：子进程启动时
    /// `apply_config_file_to_env` 用自己的 config 覆盖 env，config 里带人格就谁也拦不住。
    #[test]
    fn 复制主config不带走人格() {
        let base = std::env::temp_dir().join("ra-instance-copy-cfg");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let src = base.join("main.json");
        let dst = base.join("inst.json");
        std::fs::write(
            &src,
            serde_json::to_string_pretty(&json!({
                "llm": { "model": "m-1", "api_key": "k" },
                "agent": {
                    "role": "调度台",
                    "system_prompt": "整段覆盖",
                    "system_prompt_file": "D:\\p\\dispatch-chief.md",
                    "prompt": "调度台（Dispatch Chief）",
                    "appendix": "off",
                    "skills_allow": ["a"],
                    "tools_allow": [],
                    "bash_allow": ["python x.py"],
                    "max_rounds": 7,
                },
            }))
            .unwrap(),
        )
        .unwrap();
        copy_config_without_persona(&src, &dst).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&dst).unwrap()).unwrap();
        let agent = v.get("agent").and_then(Value::as_object).unwrap();
        for k in AGENT_IDENTITY_KEYS {
            assert!(agent.get(*k).is_none(), "身份键 {k} 不该被复制进实例: {agent:?}");
        }
        // 非身份键逐项保留：数值旋钮与 key 免重配的意义不变
        assert_eq!(agent.get("max_rounds").and_then(Value::as_u64), Some(7));
        assert_eq!(v.pointer("/llm/model").and_then(Value::as_str), Some("m-1"));
        assert_eq!(v.pointer("/llm/api_key").and_then(Value::as_str), Some("k"));
        // 坏主配置：不失败，按原样复制（不让一份坏配置挡住建窗）
        std::fs::write(&src, "{ oops").unwrap();
        copy_config_without_persona(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "{ oops");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 按工作区派活（`find_online_by_workspace`）与复用/复活（`find_same_workspace_instance`）
    /// 共用的判据：实例自己 config 的 `agent` 段推断成 dispatch 就不收派单。
    /// 没 config / 坏 JSON / 没 agent 段 → 放行（存量普通窗口行为不变）。
    #[test]
    fn 调度台实例不收派单() {
        let base = std::env::temp_dir().join("ra-instance-accepts-dispatch");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mk = |name: &str, body: Option<&str>| {
            let d = base.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if let Some(b) = body {
                std::fs::write(d.join("config.json"), b).unwrap();
            }
            d
        };
        // 显式 dispatch → 排除
        assert!(!accepts_dispatch(&mk("explicit-dispatch", Some(r#"{"agent":{"mode":"dispatch"}}"#))));
        // 老配置（无 mode，看 prompt 模板）推断 dispatch → 排除
        assert!(!accepts_dispatch(&mk(
            "legacy-dispatch",
            Some(&serde_json::to_string(&json!({"agent":{"prompt": crate::config::DISPATCH_PROMPT}})).unwrap())
        )));
        // tools_allow 含 dispatch_agent → 排除
        assert!(!accepts_dispatch(&mk(
            "legacy-tool",
            Some(r#"{"agent":{"tools_allow":["read_file","dispatch_agent"]}}"#)
        )));
        // 显式 solo → 放行（即便留着调度台 prompt：显式优先）
        assert!(accepts_dispatch(&mk(
            "solo",
            Some(&serde_json::to_string(&json!({"agent":{"mode":"solo","prompt": crate::config::DISPATCH_PROMPT}})).unwrap())
        )));
        // 无 config / 坏 JSON / 无 agent 段 → 放行
        assert!(accepts_dispatch(&mk("no-config", None)));
        assert!(accepts_dispatch(&mk("broken", Some("{ oops"))));
        assert!(accepts_dispatch(&mk("no-agent", Some(r#"{"llm":{"model":"m"}}"#))));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 复活旧调度台窗（`ensure_workspace_instance` 传 `mode: solo`）：只写 `agent.mode`
    /// 不够——旧 config 里还留着调度台的 `prompt` / `tools_allow` / `bash_allow`，
    /// `apply_config_file_to_env` 照样把调度台模板下发成 PROMPT，模型仍只派不干。
    /// `apply_agent_to_instance_config` 必须一次把它们换干净，且**不动**用户自写 prompt。
    #[test]
    fn 复活旧调度台窗写solo要去干净人格() {
        let mut legacy = json!({
            "llm": { "model": "old", "api_key": "k" },
            "agent": {
                "prompt": crate::config::DISPATCH_PROMPT,
                "tools_allow": ["read_file", "dispatch_agent"],
                "bash_allow": ["python scripts/board.py"],
                "max_rounds": 7,
            }
        });
        apply_agent_to_instance_config(&mut legacy, Some("new-model"), Some("solo"));
        // 模型写进 llm.model，同段其余键不丢
        assert_eq!(legacy.pointer("/llm/model").and_then(Value::as_str), Some("new-model"));
        assert_eq!(legacy.pointer("/llm/api_key").and_then(Value::as_str), Some("k"));
        let ag = legacy.get("agent").and_then(Value::as_object).unwrap();
        assert_eq!(ag.get("mode").and_then(Value::as_str), Some("solo"));
        assert!(ag.get("prompt").is_none(), "调度台 prompt 模板必须摘掉：{ag:?}");
        assert!(ag.get("bash_allow").is_none(), "调度台 bash 白名单必须摘掉：{ag:?}");
        let tools: Vec<&str> = ag["tools_allow"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(tools, crate::config::SOLO_TOOLS_ALLOW.to_vec());
        assert!(!tools.contains(&"dispatch_agent"));
        assert_eq!(ag.get("max_rounds").and_then(Value::as_u64), Some(7), "无关旋钮不动");
        // 改写后的 agent 段经同一口径推断必须是 solo（这也是 accepts_dispatch 的判据）
        assert_eq!(crate::config::mode_from_config(&legacy["agent"]), crate::config::MODE_SOLO);

        // 用户自写的 prompt 不是调度台模板 → 保留
        let mut custom = json!({ "agent": { "prompt": "我自己的人格" } });
        apply_agent_to_instance_config(&mut custom, None, Some("solo"));
        assert_eq!(custom.pointer("/agent/prompt").and_then(Value::as_str), Some("我自己的人格"));
        assert_eq!(custom.pointer("/agent/mode").and_then(Value::as_str), Some("solo"));

        // mode=dispatch 不碰工具面（调度台窗的收窄清单是它自己的事）
        let mut disp = json!({ "agent": { "tools_allow": ["read_file"] } });
        apply_agent_to_instance_config(&mut disp, None, Some("dispatch"));
        assert_eq!(disp.pointer("/agent/tools_allow/0").and_then(Value::as_str), Some("read_file"));

        // 坏形状（agent 不是对象 / 顶层不是对象）不 panic，仍写出可解析的 config
        let mut bad = json!({ "agent": "oops" });
        apply_agent_to_instance_config(&mut bad, Some("m"), Some("solo"));
        assert_eq!(crate::config::mode_from_config(&bad["agent"]), crate::config::MODE_SOLO);
        let mut arr = json!([]);
        apply_agent_to_instance_config(&mut arr, None, Some("solo"));
        assert!(arr.is_object());
    }
}
