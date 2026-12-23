//! 杂项端点：会话归属校验 / presets·models 转发 / 源文件定位 / W17 多实例管理。
//! （W17 迭代七自 api.rs 按域拆出，纯搬家零逻辑改动。）
use super::super::files::tools_dir;
use super::super::{bad_request, dispatch_or_err, json_resp, parse_query};
use super::skills::valid_skill_name;
use crate::config;
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::net::TcpStream;

/// GET /api/session-exists?session=：会话归属校验（W17 迭代六，前端存量列表迁移用）。
/// 会话列表存浏览器 localStorage（按端口=源隔离），而多实例端口动态分配可被不同工作区
/// 的实例复用——列表会跨工作区串显（用户实测）。前端换工作区命名空间后，一次性把旧列表
/// 逐个经此端点校验：仅收编**当前实例 traces 里真实存在**的会话，其余属于别的工作区实例。
/// traces 文件名 safe 规则与 memory 插件同口径（`[^A-Za-z0-9._-]` → `_`）。
pub(crate) async fn session_exists(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let sid = parse_query(query).get("session").cloned().unwrap_or_default();
    if sid.is_empty() || sid.len() > 128 {
        return json_resp(stream, 400, bad_request("session 参数非法", Some("session"))).await;
    }
    let safe: String = sid
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let exists = super::super::files::undo_dir()
        .parent()
        .map(|p| p.join("traces").join(format!("{safe}.jsonl")))
        .map(|p| p.is_file())
        .unwrap_or(false);
    json_resp(stream, 200, json!({ "ok": true, "exists": exists })).await
}

/// GET /api/im/sessions：只读 IM 会话元数据（网关写在 <repo>/im-gateway/data/im-sessions.json）。
/// 电脑端据此把 QQ/钉钉会话合并进左侧车道；不写任何状态，文件缺失/损坏一律空列表。
pub(crate) async fn im_sessions(stream: &mut TcpStream) -> anyhow::Result<()> {
    let path = config::config_file()
        .parent()
        .map(|p| p.join("im-gateway").join("data").join("im-sessions.json"));
    let sessions = path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    json_resp(stream, 200, json!({ "ok": true, "sessions": sessions })).await
}

/// GET /api/presets：转发 llm-adapter `presets.list`（OpenAI 兼容站点预设清单，
/// 数据源 plugins/llm_adapter/presets.py——切换站点 = configure 热应用，零重启）。
pub(crate) async fn get_presets(stream: &mut TcpStream, kernel: &Kernel) -> anyhow::Result<()> {
    match dispatch_or_err(kernel, "llm-adapter", json!({"op": "presets.list"})).await {
        Ok(v) => {
            let presets = v.get("presets").cloned().unwrap_or_else(|| json!([]));
            json_resp(stream, 200, json!({ "ok": true, "presets": presets })).await
        }
        Err(e) => json_resp(stream, 502, e).await,
    }
}

/// GET /api/models：转发 llm-adapter `models.list`，返回该 provider 当前可用模型 id 列表
/// （openai/deepseek 走 `/v1/models`；ollama 走 `/api/tags` + 逐模型 `/api/show` 探测原生窗口；
/// anthropic/mock 走静态清单）。models_meta 为可选扩展（原生窗口 ctx_limit），存在才透传。
pub(crate) async fn get_models(stream: &mut TcpStream, kernel: &Kernel, query: &str) -> anyhow::Result<()> {
    // 前端可经 ?provider= 覆盖（未保存设置时也能拉对应 provider 的模型清单）
    let provider = parse_query(query).get("provider").cloned().unwrap_or_default();
    let mut op = json!({"op": "models.list"});
    if !provider.is_empty() {
        op["provider"] = json!(provider);
    }
    respond_models(stream, kernel, op).await
}

/// POST /api/models：请求体 {"provider"?, "base_url"?, "api_key"?}，用于「未保存表单预览模型列表」。
/// 覆盖只进本次 models.list 请求（llm-adapter 只在 payload 内消费，不改 os.environ/config.json），
/// 所以正在运行的对话仍用已保存配置，预览不会把当前生效模型悄悄换掉。
pub(crate) async fn post_models(stream: &mut TcpStream, kernel: &Kernel, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_resp(stream, 400, bad_request(format!("body 非法 JSON: {e}"), None)).await,
    };
    let mut op = json!({"op": "models.list"});
    for key in ["provider", "base_url", "api_key"] {
        if let Some(v) = req
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            op[key] = json!(v);
        }
    }
    respond_models(stream, kernel, op).await
}

async fn respond_models(stream: &mut TcpStream, kernel: &Kernel, op: Value) -> anyhow::Result<()> {
    match dispatch_or_err(kernel, "llm-adapter", op).await {
        Ok(v) => {
            let models = v.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut out = json!({ "ok": true, "models": models });
            if let Some(meta) = v.get("models_meta") {
                out["models_meta"] = meta.clone();
            }
            json_resp(stream, 200, out).await
        }
        Err(e) => json_resp(stream, 502, e).await,
    }
}

/// POST /api/reveal?target=config|tools|skills|skill&name=<name>：在系统文件管理器中
/// 打开配置源文件所在位置（浏览器 http 页面无法跳 file:// 链接，由 host 代为打开）。
/// 只允许白名单目标——config.json / plugins/tools / skills 根 / 具名技能目录
/// （名字约束杜绝路径注入）。explorer 退出码无意义，spawn 后不等待。
pub(crate) async fn reveal_target(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let q = parse_query(query);
    let target = q.get("target").map(String::as_str).unwrap_or("");
    let name = q.get("name").map(String::as_str).unwrap_or("");
    let (path, select) = match target {
        "config" => (config::config_file(), true),
        "tools" => (tools_dir(), false),
        "skills" => (config::skills_dir(), false),
        "skill" => {
            if !valid_skill_name(name) {
                return json_resp(
                    stream,
                    400,
                    bad_request("非法技能名（仅字母数字/_/-，≤64 字符）", Some("name")),
                )
                .await;
            }
            let dir = config::skills_dir().join(name);
            if !dir.is_dir() {
                return json_resp(
                    stream,
                    404,
                    json!({"ok": false, "error": {"code": "K404", "message": format!("技能不存在: {name}")}}),
                )
                .await;
            }
            (dir.join("SKILL.md"), true)
        }
        _ => {
            return json_resp(
                stream,
                400,
                bad_request("target 须为 config | tools | skills | skill（后者附 name）", Some("target")),
            )
            .await
        }
    };
    if !path.exists() {
        return json_resp(
            stream,
            404,
            json!({"ok": false, "error": {"code": "K404", "message": format!("路径不存在: {}", path.display())}}),
        )
        .await;
    }
    let spawned: std::io::Result<()> = if cfg!(target_os = "windows") {
        #[cfg(target_os = "windows")]
        {
            // /select,"<file>" = 打开所在文件夹并选中文件（raw_arg 保引号原样传递，
            // 规避含空格路径被二次引号包裹的 explorer 解析怪癖）；目录直接打开
            use std::os::windows::process::CommandExt;
            let arg = if select {
                format!("/select,\"{}\"", path.display())
            } else {
                format!("\"{}\"", path.display())
            };
            std::process::Command::new("explorer").raw_arg(arg).spawn().map(|_| ())
        }
        #[cfg(not(target_os = "windows"))]
        {
            unreachable!()
        }
    } else {
        let _ = select;
        let prog = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(prog).arg(&path).spawn().map(|_| ())
    };
    match spawned {
        Ok(()) => json_resp(stream, 200, json!({"ok": true, "path": path.display().to_string()})).await,
        Err(e) => json_resp(
            stream,
            500,
            json!({"ok": false, "error": {"code": "K500", "message": format!("打开失败: {e}")}}),
        )
        .await,
    }
}

// ───────────────────────── W17 多窗口多实例 ─────────────────────────

/// POST /api/instances：{"name","workspace","agent"} → 建实例目录 + spawn 自身 → 等就绪 → {port,url}。
/// `agent` 可选（P1）：`{role, model, system_prompt_file, appendix, skills_allow, tools_allow}`，
/// 缺省/空对象 = 普通实例（行为与改造前逐项相同）。字段类型错误按 K400 点名报错，不静默忽略。
/// 同步实现含就绪等待（最多 ~15s），放 spawn_blocking 避免阻塞 tokio worker。
pub(crate) async fn create_instance(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await;
    };
    // name 可选：缺省自动取工作区文件夹名（同名目录已存在 → 同工作区复用/复活，异工作区加后缀）
    let name = req.get("name").and_then(Value::as_str).map(str::to_string);
    let Some(workspace) = req.get("workspace").and_then(Value::as_str) else {
        return json_resp(stream, 400, bad_request("缺 workspace（需存在的目录绝对路径）", Some("workspace"))).await;
    };
    let workspace = workspace.to_string();
    // 身份在此解析（而非在 spawn_blocking 里）：类型/取值错误要回到请求方，且校验包含
    // 人格文件是否存在的磁盘检查——放进闭包里就只能变成一句 anyhow 字符串，丢掉字段名。
    let agent = match crate::agent_identity::AgentProfile::from_meta(req.get("agent")) {
        Ok(p) => p,
        Err(e) => {
            return json_resp(
                stream,
                400,
                json!({"ok": false, "error": {"code": "K400", "message": e, "field": "agent"}}),
            )
            .await
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        crate::instances::create_instance_with_agent(name.as_deref(), &workspace, Some(&agent))
    })
    .await
    .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match result {
        Ok(v) => json_resp(stream, 200, v).await,
        Err(e) => json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "message": e}}),
        )
        .await,
    }
}

/// POST /api/pick-folder：弹原生文件夹选择对话框（host 所在机器），返回所选绝对路径。
/// 取消/无选择 → K400「未选择文件夹」。
pub(crate) async fn pick_folder(stream: &mut TcpStream) -> anyhow::Result<()> {
    let result = tokio::task::spawn_blocking(crate::instances::pick_folder)
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match result {
        Ok(path) => json_resp(stream, 200, json!({"ok": true, "path": path})).await,
        Err(e) => json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "message": e}}),
        )
        .await,
    }
}

/// GET /api/instances：实例清单（扫 .instances/ + TCP 探活标注 online/offline）。
pub(crate) async fn list_instances(stream: &mut TcpStream) -> anyhow::Result<()> {
    let list = tokio::task::spawn_blocking(crate::instances::list_instances)
        .await
        .unwrap_or_default();
    json_resp(stream, 200, json!({"ok": true, "instances": list})).await
}

/// 会话 id 的文件名口径（与 memory 插件 `[^A-Za-z0-9._-]` → `_` 同源；`main#sub-1`
/// 落盘成 `main_sub-1.jsonl`）。traces 合并靠它判断「这条 trace 是否已有索引条目」。
fn session_safe(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect()
}

/// 会话目录 → 会话清单（只读）：`session.index.json` 的 `sessions` 为主，
/// `traces/*.jsonl` 里索引没收的条目补在后面（索引只留最近 200 条，旧 trace 仍在盘上）。
/// 缺文件 / 坏 JSON / 条目缺 id 一律当作「没有」，不报错——实例从未跑过对话时本就没有。
fn sessions_in_dir(dir: &std::path::Path) -> Vec<Value> {
    let mut rows: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(text) = std::fs::read_to_string(dir.join("session.index.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(arr) = v.get("sessions").and_then(Value::as_array) {
                for s in arr {
                    let Some(id) = s.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    if !seen.insert(session_safe(id)) {
                        continue;
                    }
                    rows.push(json!({
                        "id": id,
                        "title": s.get("title").cloned().unwrap_or(json!("")),
                        "updated_at": s.get("updated_at").cloned().unwrap_or(json!(0)),
                        "event_count": s.get("event_count").cloned().unwrap_or(json!(0)),
                    }));
                }
            }
        }
    }
    // traces 补充：索引里没提到但 trace 文件还在（索引截断 / 手工清理过的盘）
    if let Ok(rd) = std::fs::read_dir(dir.join("traces")) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.is_empty() || !seen.insert(stem.to_string()) {
                continue;
            }
            let updated_at = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let event_count = {
                use std::io::BufRead;
                std::fs::File::open(&path)
                    .map(|f| {
                        std::io::BufReader::new(f)
                            .lines()
                            .filter(|l| l.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false))
                            .count()
                    })
                    .unwrap_or(0)
            };
            rows.push(json!({
                "id": stem,
                "title": "",
                "updated_at": updated_at,
                "event_count": event_count,
                "trace_only": true,
            }));
        }
    }
    // 最近更新的排前面（同一时间戳按 id 稳定排序，免得两次请求顺序飘）
    rows.sort_by(|a, b| {
        let ka = (a.get("updated_at").and_then(Value::as_u64).unwrap_or(0), a.get("id").and_then(Value::as_str).unwrap_or("").to_string());
        let kb = (b.get("updated_at").and_then(Value::as_u64).unwrap_or(0), b.get("id").and_then(Value::as_str).unwrap_or("").to_string());
        kb.cmp(&ka)
    });
    rows
}

/// 本机会话目录：`MEMORY_DATA_DIR`，缺省 `<workspace>/plugins/memory/data`——与
/// `files.rs::undo_dir` 同一判定口径（改一处要同改）。本机 = 自己进程，不探活。
fn local_memory_dir() -> PathBuf {
    match std::env::var("MEMORY_DATA_DIR") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => config::workspace_dir().join("plugins").join("memory").join("data"),
    }
}

/// 会话树里的一条实例记录（纯组装：读盘与探活都在外面做，才好测）。
fn sessions_entry(name: &str, workspace: Value, online: bool, local: bool, sessions: Vec<Value>) -> Value {
    json!({
        "name": name,
        "workspace": workspace,
        "online": online,
        "local": local,
        "sessions": sessions,
    })
}

/// 会话聚合本体（纯函数）：本机一条 + 每个注册实例一条，各带 workspace / online。
/// 离线实例**仍出现在树里**（前端整组置灰，用户看得见「那台机器上还有会话」），
/// 但 sessions 给空数组：不去读未被本进程管辖、随时在变的磁盘目录，也不替它猜。
/// 在线实例目录缺失/坏 JSON → 也是空数组，不报错。
fn sessions_overview_in(
    root: &std::path::Path,
    local_dir: &std::path::Path,
    local_ws: &str,
    instances: &[Value],
) -> Vec<Value> {
    let mut out = vec![sessions_entry(
        "",
        json!(local_ws),
        true,
        true,
        sessions_in_dir(local_dir),
    )];
    for m in instances {
        let name = m.get("name").and_then(Value::as_str).unwrap_or("");
        // 名字要进路径：必须过同一套校验（instance.json 可被手工改过，含 `/`、`..` 一律跳过）
        if name.is_empty() || crate::instances::validate_name(name).is_err() {
            continue;
        }
        let ws = m.get("workspace").cloned().unwrap_or(Value::Null);
        let online = m.get("online").and_then(Value::as_bool).unwrap_or(false);
        let dir = root.join(name).join("memory");
        let sessions = if online { sessions_in_dir(&dir) } else { Vec::new() };
        out.push(sessions_entry(name, ws, online, false, sessions));
    }
    out
}

/// GET /api/sessions：跨实例会话树数据（只读）：本机 + 全部注册实例，各带
/// workspace / online / sessions。工作区分组与离线置灰交前端。
pub(crate) async fn sessions_overview(stream: &mut TcpStream) -> anyhow::Result<()> {
    let list = tokio::task::spawn_blocking(|| {
        let metas = crate::instances::list_instances();
        sessions_overview_in(
            &crate::instances::instances_root(),
            &local_memory_dir(),
            &config::workspace_root(),
            &metas,
        )
    })
    .await
    .unwrap_or_default();
    json_resp(stream, 200, json!({"ok": true, "instances": list})).await
}

/// GET /api/instances/<name>/sessions：单个实例的会话清单（只读）。名字非法 → 400；
/// 身份探活失败（离线 / 未注册 / meta 坏）→ 200 + online:false + sessions:[]，
/// 与 `GET /api/sessions` 对离线实例的口径一致（探活失败即空，不当成错误）。
pub(crate) async fn instance_sessions(stream: &mut TcpStream, name: &str) -> anyhow::Result<()> {
    if let Err(e) = crate::instances::validate_name(name) {
        return json_resp(stream, 400, bad_request(e, Some("name"))).await;
    }
    let owned = name.to_string();
    let probe = owned.clone();
    let (sessions, online) = tokio::task::spawn_blocking(move || {
        // agent_target 是「名字 → 已验证端口」的唯一入口（fail-closed，见 instances.rs）
        let online = crate::instances::agent_target(&probe).is_ok();
        let dir = crate::instances::instances_root().join(&probe).join("memory");
        let rows = if online { sessions_in_dir(&dir) } else { Vec::new() };
        (rows, online)
    })
    .await
    .unwrap_or_default();
    json_resp(
        stream,
        200,
        json!({"ok": true, "name": owned, "online": online, "sessions": sessions}),
    )
    .await
}

/// DELETE /api/instances/{name}：杀实例进程（数据目录保留，同名 POST 可复活）。
pub(crate) async fn delete_instance(stream: &mut TcpStream, name: &str) -> anyhow::Result<()> {
    let name = name.to_string();
    let result = tokio::task::spawn_blocking(move || crate::instances::stop_instance(&name))
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match result {
        Ok(v) => json_resp(stream, 200, v).await,
        Err(e) => json_resp(
            stream,
            404,
            json!({"ok": false, "error": {"code": "K404", "message": e}}),
        )
        .await,
    }
}

// ───────────────────────── 上游本地网关（magpie serve 一键启动） ─────────────────────────

/// 从 config.json `llm.base_url` 解析上游 (host, port)。仅放行回环地址——
/// 「一键启动」只对本地网关有意义，防止把外部站点当本地进程误操作。
fn upstream_hostport() -> Option<(String, u16)> {
    let base = crate::config::load_config().get("llm")?.get("base_url")?.as_str()?.to_string();
    let rest = base.strip_prefix("http://").or_else(|| base.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (authority.to_string(), if base.starts_with("https") { 443 } else { 80 }),
    };
    let loopback = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]");
    loopback.then_some((host, port))
}

/// GET /api/upstream/status：转发 llm-adapter `upstream.status`
/// （探活 {base_url}/models + magpie 扩展 /magpie/quotas、/magpie/usage）。
pub(crate) async fn upstream_status(stream: &mut TcpStream, kernel: &Kernel) -> anyhow::Result<()> {
    match dispatch_or_err(kernel, "llm-adapter", json!({"op": "upstream.status"})).await {
        Ok(v) => json_resp(stream, 200, v).await,
        Err(e) => json_resp(stream, 502, e).await,
    }
}

/// 探测 127.0.0.1:port 是否有服务监听（500ms 超时）。
async fn port_up(port: u16) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

/// 定位 magpie CLI：MAGPIE_EXE env → %USERPROFILE%\.local\bin\magpie.exe → PATH（where/which）。
fn find_magpie_exe() -> Option<PathBuf> {
    // 包内副本优先：沿本 exe 的祖先目录找 bin\magpie.exe（host 在 <INSTDIR>\runtime\target\release\ 下）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.ancestors().skip(1).find_map(|d| {
            let p = d.join("bin").join("magpie.exe");
            p.is_file().then_some(p)
        }) {
            return Some(p);
        }
    }
    if let Ok(p) = std::env::var("MAGPIE_EXE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(&profile).join(".local").join("bin").join("magpie.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    let (prog, arg) = if cfg!(target_os = "windows") { ("where.exe", "magpie") } else { ("which", "magpie") };
    std::process::Command::new(prog)
        .arg(arg)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(|l| PathBuf::from(l.trim())))
        .filter(|p| p.is_file())
}

/// POST /api/upstream/start：一键启动本地网关（magpie serve，幂等）。
/// 已监听 → 直接返回；未监听 → 定位 magpie.exe → spawn（stdout/stderr 追加到
/// config 同目录 .magpie-serve.log）→ 轮询 10s 探活。
pub(crate) async fn upstream_start(stream: &mut TcpStream) -> anyhow::Result<()> {
    let Some((_host, port)) = upstream_hostport() else {
        return json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "message": "当前【已保存】的 llm.base_url 不是本机回环地址，无法一键启动本地网关。若面板上已经选好 magpie 预设，请先点一次【保存】再试（面板里未保存的修改不会生效）。"}}),
        )
        .await;
    };
    if port_up(port).await {
        return json_resp(stream, 200, json!({"ok": true, "started": false, "up": true, "port": port})).await;
    }
    let Some(exe) = tokio::task::spawn_blocking(find_magpie_exe).await.unwrap_or(None) else {
        return json_resp(
            stream,
            404,
            json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie CLI（可设 MAGPIE_EXE env，或装到 %USERPROFILE%\\.local\\bin\\magpie.exe）"}}),
        )
        .await;
    };
    let log_path = crate::config::config_file()
        .parent()
        .map(|p| p.join(".magpie-serve.log"));
    let open_log = || {
        log_path
            .as_ref()
            .and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["serve"]).stdin(std::process::Stdio::null());
    match (open_log(), open_log()) {
        (Some(o), Some(e)) => {
            cmd.stdout(std::process::Stdio::from(o));
            cmd.stderr(std::process::Stdio::from(e));
        }
        _ => {
            cmd.stdout(std::process::Stdio::null());
            cmd.stderr(std::process::Stdio::null());
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if let Err(e) = cmd.spawn() {
        return json_resp(
            stream,
            500,
            json!({"ok": false, "error": {"code": "K500", "message": format!("magpie serve 启动失败: {e}")}}),
        )
        .await;
    }
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if port_up(port).await {
            return json_resp(stream, 200, json!({"ok": true, "started": true, "up": true, "port": port})).await;
        }
    }
    json_resp(stream, 200, json!({"ok": true, "started": true, "up": false, "port": port})).await
}


// ───────────────────── 账号签到（magpie accounts login/checkin/list） ─────────────────────

/// 解析查询串里 url 编码的 provider 参数：**只做形状校验**（非空、仅 `[a-z0-9-]{1,64}`）。
/// provider 是否存在、能不能登录，一律由 `magpie plugin list --json` 动态判定（P3 动态化）。
/// 为什么不保留固定白名单：渠道是插件能力，装了什么就有什么；写死在 Host 里必然与用户
/// 机器上的实际插件漂移（曾出现 minimax 登录入口在插件里根本不存在）。
fn checkin_provider(query: &str) -> Option<String> {
    let v = parse_query(query).get("provider").cloned().unwrap_or_default();
    if v.is_empty() || v.len() > 64 {
        return None;
    }
    if !v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return None;
    }
    Some(v)
}

/// Windows 下隐藏 CLI 子进程窗口（与 upstream_start 同款）。
fn checkin_spawn(command: &mut std::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}

/// 读 `magpie plugin list --json` 的 `providers` 数组——登录渠道与可用 method 的**唯一事实源**。
/// 为什么不写死白名单：渠道是插件能力，用户装了什么就有什么；写死在 Host 里必然与机器实际
/// 插件漂移（曾出现「MiniMax 登录入口」在插件里根本不存在）。解析走 serde_json，不用
/// PowerShell ConvertFrom-Json（中文 labels 会触发 `Invalid object passed in`）。
fn plugin_providers(exe: &std::path::Path) -> Option<Value> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["plugin", "list", "--json"]).stdin(std::process::Stdio::null());
    checkin_spawn(&mut cmd);
    let o = cmd.output().ok()?;
    let v: Value = serde_json::from_slice(&o.stdout).ok()?;
    v.get("providers").cloned()
}

/// 判断一个 method 能否被 Host 子进程自动完成：Host 的 stdin=null，凡是需要用户输入值的
/// method（带 `placeholder` 的 api-key 型，或 label 里写明「输入…」的企业域名型）一打就
/// EOF/挂死，只能留给终端。返回 true = 可自动完成。
fn method_usable(m: &Value) -> bool {
    let label = m.get("label").and_then(Value::as_str).unwrap_or("").trim();
    !label.is_empty() && m.get("placeholder").is_none() && !label.contains("输入")
}

/// 从 provider 的 `methods[]` 里挑一个可自动完成的 method（偏好浏览器 OAuth，其次复用本机
/// CLI/IDE 登录态，最后取第一个可用的）。
fn usable_method(p: &Value) -> Option<String> {
    let ms = p.get("methods")?.as_array()?;
    let cands: Vec<String> = ms
        .iter()
        .filter(|m| method_usable(m))
        .filter_map(|m| m.get("label").and_then(Value::as_str).map(|s| s.trim().to_string()))
        .collect();
    if let Some(l) = cands.iter().find(|l| l.contains("browser")) {
        return Some(l.clone());
    }
    if let Some(l) = cands.iter().find(|l| l.contains("CLI's or")) {
        return Some(l.clone());
    }
    cands.into_iter().next()
}

/// POST /api/upstream/login?provider=workbuddy：弹 `magpie` 登录窗（CLI 子进程跑
/// `magpie plugin login <provider> <method>`，GUI 完成 OTP 后子进程自然退出）。请求会阻塞到
/// 登录窗关闭——前端按钮自行 disable + 等待；宿主每连接独立 spawn，不会卡其它请求。
pub(crate) async fn upstream_login(stream: &mut TcpStream, query: &str) -> anyhow::Result<()> {
    let Some(provider) = checkin_provider(query) else {
        return json_resp(stream, 400, json!({"ok": false, "error": {"code": "K400", "message": "缺少或非法 provider（形如 trae-cn / workbuddy；可用清单见 GET /api/upstream/providers）"}})).await;
    };
    let exe = tokio::task::spawn_blocking(find_magpie_exe).await.unwrap_or(None);
    let Some(exe) = exe else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie CLI（可设 MAGPIE_EXE env，或装到 %USERPROFILE%\\.local\\bin\\magpie.exe）"}})).await;
    };
    // 先问 CLI 现有哪些渠道、目标渠道有哪些 method——provider 是否存在只能这样判定：
    // `magpie plugin login nosuchprovider` 可能退出 0，凭退出码判断会放行不存在的渠道。
    let probe_exe = exe.clone();
    let probe_pid = provider.clone();
    let probe = tokio::task::spawn_blocking(move || -> Result<String, (u16, Value)> {
        let Some(ps) = plugin_providers(&probe_exe) else {
            return Err((502, json!({"ok": false, "error": {"code": "K502", "message": "读取 magpie plugin list --json 失败，无法确认登录渠道"}})));
        };
        let arr = ps.as_array().cloned().unwrap_or_default();
        let ids: Vec<String> = arr
            .iter()
            .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let Some(p) = arr.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(probe_pid.as_str())) else {
            return Err((
                400,
                json!({"ok": false, "error": {"code": "K400", "message": format!("未安装的 provider: {probe_pid}（当前可用: {}）", ids.join(" / "))}}),
            ));
        };
        match usable_method(p) {
            Some(m) => Ok(m),
            None => Err((
                400,
                json!({"ok": false, "error": {"code": "K400", "message": format!("{probe_pid} 没有能在面板里自动完成的登录方式（需要交互输入或企业域名），请在终端执行: magpie plugin login {probe_pid}")}}),
            )),
        }
    })
    .await;
    let method = match probe {
        Ok(Ok(m)) => m,
        Ok(Err((status, body))) => return json_resp(stream, status, body).await,
        Err(_) => {
            return json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": "magpie CLI 执行失败"}})).await
        }
    };
    let pid = provider.clone();
    let r = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["plugin", "login", provider.as_str(), method.as_str()])
            .stdin(std::process::Stdio::null());
        checkin_spawn(&mut cmd);
        cmd.output()
    })
    .await;
    match r {
        Ok(Ok(o)) if o.status.success() => {
            json_resp(stream, 200, json!({"ok": true, "provider": pid})).await
        }
        Ok(Ok(o)) => {
            let msg = String::from_utf8_lossy(&o.stderr);
            let msg = msg.lines().next().unwrap_or("CLI 退出非 0").to_string();
            json_resp(stream, 502, json!({"ok": false, "error": {"code": "K502", "message": format!("{pid} 登录未完成: {msg}")}})).await
        }
        _ => json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": "magpie CLI 执行失败"}})).await,
    }
}

/// GET /api/upstream/providers：登录渠道清单（动态，来自 `magpie plugin list --json`）。
/// 每个 provider 给出 id / name / usable / methods[{label,usable}]，前端据此渲染登录按钮——
/// 装了什么插件就有什么按钮，MiniMax 这类不存在的渠道不会再出现。
pub(crate) async fn upstream_providers(stream: &mut TcpStream) -> anyhow::Result<()> {
    let exe = tokio::task::spawn_blocking(find_magpie_exe).await.unwrap_or(None);
    let Some(exe) = exe else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie CLI"}})).await;
    };
    let r = tokio::task::spawn_blocking(move || plugin_providers(&exe)).await;
    let Some(ps) = r.ok().flatten() else {
        return json_resp(stream, 502, json!({"ok": false, "error": {"code": "K502", "message": "读取 magpie plugin list --json 失败"}})).await;
    };
    let mut list: Vec<Value> = Vec::new();
    for p in ps.as_array().cloned().unwrap_or_default() {
        let id = p.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| id.clone());
        let mut methods: Vec<Value> = Vec::new();
        for m in p.get("methods").and_then(Value::as_array).cloned().unwrap_or_default() {
            let label = m.get("label").and_then(Value::as_str).unwrap_or("").trim().to_string();
            methods.push(json!({"label": label, "usable": method_usable(&m)}));
        }
        let usable = methods.iter().any(|m| m.get("usable").and_then(Value::as_bool).unwrap_or(false));
        list.push(json!({"id": id, "name": name, "usable": usable, "methods": methods}));
    }
    json_resp(stream, 200, json!({"ok": true, "providers": list})).await
}

/// POST /api/upstream/checkin：全量签到（跑 `magpie accounts checkin`，幂等），返回可读结果行。
pub(crate) async fn upstream_checkin(stream: &mut TcpStream) -> anyhow::Result<()> {
    let exe = tokio::task::spawn_blocking(find_magpie_exe).await.unwrap_or(None);
    let Some(exe) = exe else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie CLI"}})).await;
    };
    let r = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["accounts", "checkin"]).stdin(std::process::Stdio::null());
        checkin_spawn(&mut cmd);
        cmd.output()
    })
    .await;
    match r {
        Ok(Ok(o)) => {
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            let lines: Vec<String> = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            json_resp(stream, 200, json!({"ok": o.status.success(), "lines": lines})).await
        }
        _ => json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": "magpie CLI 执行失败"}})).await,
    }
}

/// GET /api/upstream/accounts：转发 magpie accounts list --json（账号清单，供前端显示账号数）。
pub(crate) async fn upstream_accounts(stream: &mut TcpStream) -> anyhow::Result<()> {
    let exe = tokio::task::spawn_blocking(find_magpie_exe).await.unwrap_or(None);
    let Some(exe) = exe else {
        return json_resp(stream, 404, json!({"ok": false, "error": {"code": "K404", "message": "未找到 magpie CLI"}})).await;
    };
    let r = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["accounts", "--json"]).stdin(std::process::Stdio::null());
        checkin_spawn(&mut cmd);
        cmd.output()
    })
    .await;
    let Ok(Ok(o)) = r else {
        return json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": "magpie CLI 执行失败"}})).await;
    };
    let v: Value = serde_json::from_slice(&o.stdout).unwrap_or(json!([]));
    json_resp(stream, 200, json!({"ok": true, "accounts": v})).await
}

// ── 自更新（SELF-UPDATE-3）：交接换血 ────────────────────────────────────────
// Windows 约束：运行中 exe 镜像被锁（不能边跑边替换），无 SO_REUSEPORT（不能共享端口）。
// 因此：构建进隔离目录（产物路径不同于运行中 exe）；交接用「等待-换绑」——新进程
// RSI_HANDOVER=1 反复重试 bind（见 web/mod.rs），旧进程确认其就绪后排水退出。
// fail-safe：任何一步失败 = 旧进程继续服务；日志落 %TEMP%/rsi-selfupdate-<port>.log。

/// 当前运行体构建时间（编译期注入，作为版本指纹与仓库源码时间对比）。
fn self_build_time() -> Option<std::time::SystemTime> {
    let exe = std::env::current_exe().ok()?;
    std::fs::metadata(exe).and_then(|m| m.modified()).ok()
}

/// 运行时 Cargo 工程根——布局自适应：rsi-agent 内嵌在 `<repo>/runtime/`，react-agent
/// 就是 `<repo>`。自更新三处路径（源码 mtime / 隔离构建目录 / cargo cwd）统一经此，
/// 两仓同一份代码。判据用 `Cargo.toml` 而非目录存在：前者说明「这是工程根」。
fn runtime_root(repo: &std::path::Path) -> std::path::PathBuf {
    let embedded = repo.join("runtime");
    if embedded.join("Cargo.toml").is_file() {
        embedded
    } else {
        repo.to_path_buf()
    }
}

/// GET /api/self/update：版本指纹 + 交接状态（供前端/调用方判断是否需要换血）。
pub(crate) async fn self_update_status(stream: &mut TcpStream) -> anyhow::Result<()> {
    let handover = std::env::var("RSI_HANDOVER").map(|v| v == "1").unwrap_or(false);
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let repo = std::path::PathBuf::from(crate::config::workspace_root());
    let src_mtime = std::fs::metadata(runtime_root(&repo).join("crates/host/src"))
        .and_then(|m| m.modified())
        .ok()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    let exe_mtime = self_build_time()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    // 源码比运行体新 = 仓库里有尚未生效的变更
    let stale = match (src_mtime, exe_mtime) {
        (Some(s), Some(e)) => s > e,
        _ => false,
    };
    json_resp(
        stream,
        200,
        json!({
            "ok": true,
            "exe": exe,
            "exe_mtime": exe_mtime,
            "src_mtime": src_mtime,
            "stale": stale,
            "handover_waiting": handover,
        }),
    )
    .await
}

/// POST /api/self/update：隔离构建 → 孵化新进程 → 等就绪 → 排水退出。立即回 202。
pub(crate) async fn self_update_start(stream: &mut TcpStream) -> anyhow::Result<()> {
    let addr = std::env::var("WEB_ADDR").unwrap_or_else(|_| "127.0.0.1:8710".into());
    let port = addr.rsplit(':').next().unwrap_or("8710").to_string();
    let repo = std::path::PathBuf::from(crate::config::workspace_root());
    let log_path = std::env::temp_dir().join(format!("rsi-selfupdate-{port}.log"));
    let log_display = log_path.display().to_string();
    let stamp = { let lp = log_path.clone(); move |msg: &str| stamp_line(&lp, msg) };
    stamp("POST /api/self/update 收到，开始自更新流程");
    tracing::info!("self-update：构建 + 交接开始（日志 {}）", log_display);

    // 后台执行；本请求立即返回 202（浏览器面板随后会经历一次 SSE 断线自动重连）。
    tokio::spawn(async move {
        // 1. 隔离构建：CARGO_TARGET_DIR 指 target-selfupdate，产物与运行中 exe 不同路径，
        //    避开 Windows 运行中镜像锁；同时防止动到开发中 target 目录的构建锁。
        let rt = runtime_root(&repo);
        let out = rt.join("target-selfupdate");
        // zip-update path (no cargo needed): scripts/update_check.py checks GitHub Releases,
        // downloads + verifies the newer zip and leaves .rsi/update-staging/ready.json pointing
        // at the staged exe (no-op when ready.json already exists). Copy it into the isolated
        // output dir and skip cargo entirely. Any failure falls back to the cargo build.
        let zip_ready = {
            stamp("step1 查询 release 更新包（update_check.py ensure）");
            let helper = repo.join("scripts/update_check.py");
            let run = tokio::process::Command::new("python")
                .arg(&helper).arg("ensure")
                .current_dir(&repo)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output().await;
            let ok = matches!(&run, Ok(o) if o.status.success());
            if !ok {
                let tail = match &run { Ok(o) => String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("").to_string(), Err(e) => e.to_string() };
                stamp(&format!("release 更新包不可用（{tail}），回退 cargo 构建"));
                false
            } else {
                let ready_json = repo.join(".rsi/update-staging/ready.json");
                let src = std::fs::read_to_string(&ready_json).ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v["exe"].as_str().map(std::path::PathBuf::from));
                match src {
                    Some(s) if s.is_file() => {
                        let dst = out.join("release/react-agent-host.exe");
                        // sandbox-run.exe must sit next to the spawned host (assemble.rs resolves it via
                        // current_exe().parent(), fail-closed without it -> bash dropped from TOOLS_ENABLED)
                        let sandbox_src = s.parent().map(|p| p.join("sandbox-run.exe"));
                        if let Some(sb) = sandbox_src.filter(|p| p.is_file()) {
                            let _ = std::fs::copy(&sb, out.join("release/sandbox-run.exe"));
                        }
                        if let Err(e) = std::fs::create_dir_all(dst.parent().unwrap()).and_then(|_| std::fs::copy(&s, &dst)) {
                            stamp(&format!("ABORT 更新包落位失败：{e}"));
                            return;
                        }
                        // web-dist/ must travel with the exe: the spawned host serves the SPA
                        // from current_exe().parent()/web-dist (web/mod.rs candidate 3). Without
                        // it a released build answers K500 on /vendor/manifest.json right after
                        // the handover, so the "update finished" page looks broken. Only the
                        // compile-time CARGO_MANIFEST_DIR candidate hides this on a dev machine --
                        // an installed tree has no such fallback, so it only shows up there.
                        if let Some(w) = s.parent().map(|p| p.join("web-dist")).filter(|p| p.is_dir()) {
                            let mut stack = vec![(w, out.join("release/web-dist"))];
                            while let Some((sdir, ddir)) = stack.pop() {
                                let _ = std::fs::create_dir_all(&ddir);
                                if let Ok(rd) = std::fs::read_dir(&sdir) {
                                    for ent in rd.flatten() {
                                        let p = ent.path();
                                        let t = ddir.join(ent.file_name());
                                        if p.is_dir() {
                                            stack.push((p, t));
                                        } else {
                                            let _ = std::fs::copy(&p, &t);
                                        }
                                    }
                                }
                            }
                        }
                        stamp(&format!("step1 使用已下载的更新包 {}，跳过 cargo 构建", s.display()));
                        true
                    }
                    _ => {
                        stamp("ABORT ready.json 无效（exe 路径不存在），回退 cargo 构建");
                        false
                    }
                }
            }
        };
        if !zip_ready {
        stamp("step1 隔离构建开始（cargo build --release，首次可能数分钟）");
        let build = tokio::process::Command::new("cargo")
            .args(["build", "--release", "-p", "react-agent-host"])
            .current_dir(&rt)
            .env("CARGO_TARGET_DIR", &out)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await;
        let Ok(b) = build else {
            stamp("ABORT cargo 无法启动（未安装或 PATH 不含 cargo）");
            tracing::error!("self-update：cargo 启动失败，放弃（旧进程继续服务）");
            return;
        };
        if !b.status.success() {
            let tail: String = String::from_utf8_lossy(&b.stderr).lines().rev().take(15).collect::<Vec<_>>().join("\\n");
            stamp(&format!("ABORT 构建失败（保留旧版本继续服务）：{tail}"));
            tracing::error!("self-update：构建失败，放弃（旧进程继续服务）");
            return;
        }
        }
        let new_exe = out.join("release/react-agent-host.exe");
        if !new_exe.is_file() {
            stamp("ABORT 构建产物不存在");
            return;
        }
        stamp("step1 隔离构建完成");

        // 2. 孵化新进程：HANDOVER=1（等待-换绑）+ 就绪 marker（写盘时间戳，供旧进程确认）。
        let marker = std::env::temp_dir().join(format!("rsi-handover-ready-{port}.flag"));
        let _ = std::fs::remove_file(&marker);
        stamp("step2 孵化新进程（RSI_HANDOVER=1，等待-换绑）");
        let child = tokio::process::Command::new(&new_exe)
            .env("RSI_HANDOVER", "1")
            .env("RSI_HANDOVER_MARKER", &marker)
            .env("REACT_FRONTEND", "web")
            .env("WEB_ADDR", &addr)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                stamp(&format!("ABORT 新进程孵化失败：{e}"));
                tracing::error!("self-update：新进程孵化失败，放弃（旧进程继续服务）");
                return;
            }
        };

        // 3. 等就绪：marker 出现 = 新进程完成装配、正在抢端口；60s 超时则放弃并回收新进程。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        let ready = loop {
            if marker.is_file() {
                break true;
            }
            if tokio::time::Instant::now() >= deadline {
                break false;
            }
            if let Ok(Some(_st)) = child.try_wait() {
                // 新进程提前退出 = 它自己交接着失败了（如 90s 抢不到端口），旧进程继续。
                break false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        };
        if !ready {
            stamp("ABORT 新进程 60s 未就绪或提前退出，回收并放弃（旧进程继续服务）");
            let _ = child.kill().await;
            let _ = std::fs::remove_file(&marker);
            return;
        }
        stamp("step3 新进程就绪（装配完成，正在接管端口）；排水 2s 后退出");
        // 4. 排水：停 2s 让在途 HTTP 应答收尾（会话/事件均有持久层与断线续传，不丢状态），
        //    然后退出——端口随即释放，新进程的下一次 bind 重试即成功（commit point）。
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        stamp("step4 旧进程退出，交出端口");
        // zip-update path: the running exe is the staged copy under .rsi/update-staging;
        // spawn a detached python helper that waits for THIS pid to exit, then moves the
        // staged exe into runtime/target/release/ (cannot overwrite a running image).
        if zip_ready {
            let helper = repo.join("scripts/update_check.py");
            let me = std::process::id();
            let py = "python";
            let _ = std::process::Command::new(py)
                .arg(&helper)
                .args(["finalize", "--wait", &me.to_string()])
                .current_dir(&repo)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|_| stamp("step4 已派发 finalize 助手（等旧进程退出后落位新 exe）"))
                .map_err(|e| stamp(&format!("finalize 助手派发失败（新 exe 留在 staging，下次 run.cmd 仍可用）：{e}")));
        }
        // P1b 自更新看门狗（接力进程）：上面这跳 exit(0) 若因外部原因未遂（镜像句柄未
        // 释放 / 收尾挂起 / 崩溃），换血失败且没有任何进程收拾残局。此处孵化一个与宿主
        // 完全解耦的普通线程进程——宿主死活不影响它：marker 被旧进程清掉（正常交接成功）
        // 即自杀；25s 仍在则判定旧进程收尾失败，以 RSI_SELF_UPDATE_RELAUNCH=1 重拉新
        // 二进制（无 HANDOVER，正常装配 + 90s bind 指数退避，由 web::run_inner 兜底）。
        // 全程失败不报警不二次重启：旧进程可能仍在服务（fail-safe 语义不变），仅留日志。
        let handover_marker = std::env::temp_dir().join(format!(
            "rsi-handover-ready-{}.flag",
            addr.rsplit(':').next().unwrap_or("8710")
        ));
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
            loop {
                if !std::path::Path::new(&handover_marker).is_file() {
                    // marker 清理 = 旧进程走完 run_inner 收尾（交接正常完成）
                    std::process::exit(0);
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(_) => std::process::exit(0),
            };
            stamp("watchdog 旧进程 25s 未退场（marker 未清），接力重拉新二进制");
            let child = std::process::Command::new(&exe)
                .env("RSI_SELF_UPDATE_RELAUNCH", "1")
                .env("REACT_FRONTEND", "web")
                .env("WEB_ADDR", &addr)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match child {
                Ok(mut c) => {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                    loop {
                        if std::path::Path::new(&handover_marker).is_file() {
                            break; // 重拉进程已装配完成并接管端口，看门狗功成身退
                        }
                        if std::time::Instant::now() >= deadline {
                            stamp("watchdog 重拉进程 120s 未就绪，放弃（需人工核对）");
                            let _ = c.kill();
                            break;
                        }
                        if let Ok(Some(st)) = c.try_wait() {
                            stamp(&format!("watchdog 重拉进程提前退出（{st}），放弃"));
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
                Err(e) => stamp(&format!("watchdog 重拉失败：{e}（旧进程可能仍在服务，请人工核对）")),
            }
            std::process::exit(0);
        });
        std::process::exit(0);
    });

    json_resp(stream, 202, json!({"ok": true, "accepted": true, "log": log_display})).await
}

fn stamp_line(log_path: &std::path::Path, msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "[{}] {msg}", chrono_now());
    }
}

fn chrono_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rsi-misc-sessions-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_index(dir: &std::path::Path, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("session.index.json"), body).unwrap();
    }

    /// 会话读盘：缺文件 / 坏 JSON / 缺 id 的条目都是「没有」，不是错误；
    /// 索引没收的 trace 文件（索引只留 200 条）要补出来，且已收的不重复列。
    #[test]
    fn sessions_in_dir_reads_index_and_fills_from_traces() {
        let d = sandbox("index");
        assert!(sessions_in_dir(&d).is_empty(), "目录在但无 session.index.json → 空列表");
        write_index(&d, "{not json");
        assert!(sessions_in_dir(&d).is_empty(), "坏 JSON → 空列表（不 panic、不报错）");

        write_index(
            &d,
            r#"{"sessions":[{"id":"main#sub-1","title":"","updated_at":7,"event_count":12,"last_cursor":12},{"title":"缺 id"}]}"#,
        );
        // main#sub-1 落盘叫 main_sub-1.jsonl：已收的不该再以 trace 身份列一遍
        std::fs::create_dir_all(d.join("traces")).unwrap();
        std::fs::write(d.join("traces").join("main_sub-1.jsonl"), "{}\n{}\n").unwrap();
        std::fs::write(d.join("traces").join("old-chat.jsonl"), "{}\n{}\n{}\n").unwrap();
        std::fs::write(d.join("traces").join("notes.txt"), "ignore").unwrap();

        let v = sessions_in_dir(&d);
        assert_eq!(v.len(), 2, "索引 1 条 + trace 补 1 条；缺 id 的不进树");
        let sub = v.iter().find(|r| r["id"] == json!("main#sub-1")).unwrap();
        assert_eq!(sub["event_count"], json!(12), "索引条目的字段原样带出");
        assert_eq!(sub["updated_at"], json!(7));
        assert!(sub.get("trace_only").is_none());
        let old = v.iter().find(|r| r["id"] == json!("old-chat")).unwrap();
        assert_eq!(old["trace_only"], json!(true));
        assert_eq!(old["event_count"], json!(3), "trace 条目按非空行数计");
        assert!(v.iter().position(|r| r["id"] == json!("main#sub-1")).unwrap()
            <= 60, "排序后可枚举");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 聚合：本机一条 + 每个注册实例一条；**离线实例仍在树里但 sessions 为空**
    /// （前端据此整组置灰）；在线实例目录缺失 → 空数组；名字非法的实例不进树。
    #[test]
    fn sessions_overview_offline_instance_returns_empty_list() {
        let root = sandbox("overview");
        let local = root.join("local");
        write_index(&local, r#"{"sessions":[{"id":"main","updated_at":1,"event_count":3}]}"#);
        let on = root.join("1125");
        write_index(&on.join("memory"), r#"{"sessions":[{"id":"main","updated_at":2,"event_count":9}]}"#);
        let off = root.join("1108");
        write_index(&off.join("memory"), r#"{"sessions":[{"id":"main","updated_at":3,"event_count":5}]}"#);
        let metas = vec![
            json!({"name": "1125", "workspace": "D:\\ws\\1125", "online": true}),
            json!({"name": "1108", "workspace": "D:\\ws\\1108", "online": false}),
            json!({"name": "missing", "workspace": "D:\\ws\\missing", "online": true}),
            json!({"name": "../evil", "workspace": "x", "online": true}),
        ];
        let rows = sessions_overview_in(&root, &local, "D:\\ws\\main", &metas);
        assert_eq!(rows.len(), 4, "本机 + 三个合法实例；非法名不进树");
        assert_eq!(rows[0]["local"], json!(true));
        assert_eq!(rows[0]["online"], json!(true));
        assert_eq!(rows[0]["workspace"], json!("D:\\ws\\main"));
        assert_eq!(rows[0]["sessions"][0]["id"], json!("main"));
        let online_row = rows.iter().find(|r| r["name"] == json!("1125")).unwrap();
        assert_eq!(online_row["online"], json!(true));
        assert_eq!(online_row["sessions"][0]["event_count"], json!(9), "在线实例照读它的盘");
        let offline_row = rows.iter().find(|r| r["name"] == json!("1108")).unwrap();
        assert_eq!(offline_row["online"], json!(false), "离线实例仍在树里（前端整组置灰）");
        assert_eq!(offline_row["sessions"], json!([]), "离线实例 → 空列表，不读它盘上的旧数据");
        let missing_row = rows.iter().find(|r| r["name"] == json!("missing")).unwrap();
        assert_eq!(missing_row["sessions"], json!([]), "在线但目录缺失 → 空列表不报错");
        // 本机数据目录整个不存在（全新安装）→ 也是空数组而不是 null
        let rows = sessions_overview_in(&root, &root.join("nope"), "D:\\ws\\main", &[]);
        assert_eq!(rows[0]["sessions"], json!([]));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 单实例入口的名字闸门：与 instances.rs 同一套 validate_name（非法名在前端就 400，
    /// 不落到「拼路径再探活」那段）；中文名是合法实例名（工作区文件夹名自动取）。
    #[test]
    fn instance_sessions_name_gate_matches_instances_validate_name() {
        for bad in ["", "../x", "a/b", "T-1", "i-2", "a:b"] {
            assert!(crate::instances::validate_name(bad).is_err(), "{bad:?} 应被拒");
        }
        for good in ["1125", "1104转格式", "ws-a"] {
            assert!(crate::instances::validate_name(good).is_ok(), "{good:?} 应通过");
        }
        assert!(session_safe("main#sub-1") == "main_sub-1", "trace 文件名口径");
    }
}
