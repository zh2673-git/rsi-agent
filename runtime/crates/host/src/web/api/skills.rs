//! 技能 CRUD（/api/skills）：GET 列表（含配套工具视图）/ GET 单个 / PUT 写入（frontmatter
//! 校验 + origin 打标）/ DELETE（出厂件拒删）。（W17 迭代七自 api.rs 按域拆出，纯搬家零逻辑改动。）
use super::super::{bad_request, dispatch_or_err, json_resp};
use crate::config;
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use tokio::net::TcpStream;

/// GET /api/skills：转发 assets skills.list（每次重扫，Web 端即见最新目录）。
/// R9/W6：技能条目合入「配套工具」视图（tools.skill_tools all=true 按 skill 分组，含未启用
/// 项 + enabled 标记）——技能 tab 就地启停的数据源；tools 不可用 → 静默省略（软依赖不阻塞）。
pub(crate) async fn get_skills(stream: &mut TcpStream, kernel: &Kernel) -> anyhow::Result<()> {
    let mut v = match dispatch_or_err(kernel, "assets", json!({"op": "skills.list"})).await {
        Ok(v) => v,
        Err(e) => return json_resp(stream, 503, e).await,
    };
    if let Some(skills) = v.get_mut("skills").and_then(Value::as_array_mut) {
        let by_skill: std::collections::HashMap<String, Vec<Value>> =
            match dispatch_or_err(kernel, "tools", json!({"op": "skill_tools", "all": true})).await {
                Ok(t) => t
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|mut tool| {
                        let sk = tool.get("skill").and_then(Value::as_str)?.to_string();
                        if let Some(o) = tool.as_object_mut() {
                            o.remove("parameters"); // 清单视图不需要 schema
                        }
                        Some((sk, tool))
                    })
                    .fold(std::collections::HashMap::new(), |mut m, (sk, tool)| {
                        m.entry(sk).or_insert_with(Vec::new).push(tool);
                        m
                    }),
                Err(_) => std::collections::HashMap::new(),
            };
        for s in skills.iter_mut() {
            if let Some(name) = s.get("name").and_then(Value::as_str).map(str::to_string) {
                if let Some(tools) = by_skill.get(&name) {
                    if let Some(obj) = s.as_object_mut() {
                        obj.insert("tools_detail".into(), json!(tools));
                    }
                }
            }
        }
    }
    json_resp(stream, 200, v).await
}

/// GET /api/skills/{name}：读回 SKILL.md 原文（技能编辑）。直读文件（与 put/delete 同源，绕过 assets）。
pub(crate) async fn get_skill(stream: &mut TcpStream, name: &str) -> anyhow::Result<()> {
    if !valid_skill_name(name) {
        return json_resp(stream, 400, bad_request("非法技能名（仅字母数字/_/-，≤64 字符）", Some("name"))).await;
    }
    let skill_md = config::skills_dir().join(name).join("SKILL.md");
    match std::fs::read_to_string(&skill_md) {
        Ok(content) => json_resp(stream, 200, json!({"ok": true, "name": name, "content": content})).await,
        Err(_) if !config::skills_dir().join(name).is_dir() => json_resp(
            stream,
            404,
            json!({"ok": false, "error": {"code": "K404", "message": format!("技能不存在: {name}")}}),
        )
        .await,
        Err(e) => json_resp(
            stream,
            500,
            json!({"ok": false, "error": {"code": "K500", "message": format!("读取失败: {e}")}}),
        )
        .await,
    }
}

/// 技能名约束：字母数字/下划线/连字符（同时杜绝路径注入——不含分隔符即无法越出 skills 根）。
pub(super) fn valid_skill_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 来源判定：SKILL.md frontmatter 显式 `origin: preset` → 出厂件；缺省/其他 → 用户件
/// （出厂件必须显式声明——预置技能归 git 管理并打标，存量用户技能缺字段即正确放开）。
/// 行式解析，与 assets guest 同语义（不引 YAML）。
fn skill_origin(content: &str) -> &'static str {
    let Some(rest) = content.strip_prefix("---") else {
        return "user";
    };
    for line in rest.lines() {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(v) = t.strip_prefix("origin:") {
            return if v.trim() == "preset" { "preset" } else { "user" };
        }
    }
    "user"
}

/// Phase A：frontmatter 注入 `origin: user`（Web CRUD 写入自动打标，缺省视为出厂件）。
/// 在闭合 `---` 前插入一行；已有 origin 行则替换其值（幂等）。frontmatter 无闭合围栏时
/// 原样返回（写入前另有校验拦截）。
fn tag_origin_user(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return content.to_string();
    }
    // 闭合围栏 = 首行之后第一个 `---` 行；其后全部视为正文
    let Some(close) = lines.iter().skip(1).position(|l| l.trim() == "---").map(|i| i + 1) else {
        return content.to_string();
    };
    let mut head: Vec<String> = lines[1..close].iter().map(|l| l.to_string()).collect();
    match head.iter().position(|l| l.trim_start().starts_with("origin:")) {
        Some(i) => head[i] = "origin: user".into(), // 替换旧 origin 行
        None => head.push("origin: user".into()),
    }
    let mut out = String::from("---");
    for l in &head {
        out.push('\n');
        out.push_str(l);
    }
    out.push_str("\n---");
    let tail = lines[close + 1..].join("\n");
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(&tail);
    }
    if content.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// frontmatter 最小校验：`---` 开头，闭合前含 `name: {name}`（与目录名一致）与非空 `description:`。
fn skill_frontmatter_ok(content: &str, name: &str) -> Result<(), String> {
    let Some(rest) = content.strip_prefix("---") else {
        return Err("SKILL.md 须以 '---' frontmatter 开头".into());
    };
    let mut has_desc = false;
    for line in rest.lines() {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(v) = t.strip_prefix("name:") {
            if v.trim() != name {
                return Err(format!("frontmatter name '{}' 与目录名 '{name}' 不一致", v.trim()));
            }
        }
        if let Some(v) = t.strip_prefix("description:") {
            if !v.trim().is_empty() {
                has_desc = true;
            }
        }
    }
    // name 行存在性：由闭合前的循环保证（未找到即失败）
    let name_found = rest
        .lines()
        .map(str::trim)
        .take_while(|t| *t != "---")
        .any(|t| t.strip_prefix("name:").map(|v| v.trim() == name).unwrap_or(false));
    if !name_found {
        return Err(format!("frontmatter 缺 name: {name}"));
    }
    if !has_desc {
        return Err("frontmatter 缺非空 description".into());
    }
    Ok(())
}

/// PUT /api/skills/{name}：写 SKILL.md（文件即注册表；assets 重扫后下轮对话目录可见）。
pub(crate) async fn put_skill(stream: &mut TcpStream, name: &str, body: &[u8]) -> anyhow::Result<()> {
    if !valid_skill_name(name) {
        return json_resp(stream, 400, bad_request("非法技能名（仅字母数字/_/-，≤64 字符）", Some("name"))).await;
    }
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await;
    };
    let Some(content) = req.get("content").and_then(Value::as_str) else {
        return json_resp(stream, 400, bad_request("缺 content（SKILL.md 全文）", Some("content"))).await;
    };
    if let Err(e) = skill_frontmatter_ok(content, name) {
        return json_resp(stream, 400, bad_request(e, Some("content"))).await;
    }
    // Phase A：Web CRUD 写入自动打标 origin: user（用户件可删；出厂件不经验此通道不改动）
    let content = tag_origin_user(content);
    let dir = config::skills_dir().join(name);
    let skill_md = dir.join("SKILL.md");
    match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&skill_md, content)) {
        Ok(()) => json_resp(
            stream,
            200,
            json!({
                "ok": true,
                "name": name,
                "path": skill_md.to_string_lossy(),
                "note": "已写入；下轮对话技能目录自动可见（list 每次重扫）"
            }),
        )
        .await,
        Err(e) => json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": format!("写入失败: {e}")}})).await,
    }
}

/// DELETE /api/skills/{name}：删除技能目录（名字约束已杜绝路径注入）。
/// 删除保护：出厂件（frontmatter 显式 `origin: preset`）拒删——出厂技能归 git
/// 管理，Web / agent 代删同一 API 同一规则；用户件（含缺省）可删。
pub(crate) async fn delete_skill(stream: &mut TcpStream, name: &str) -> anyhow::Result<()> {
    if !valid_skill_name(name) {
        return json_resp(stream, 400, bad_request("非法技能名（仅字母数字/_/-，≤64 字符）", Some("name"))).await;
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
    let origin = match std::fs::read_to_string(dir.join("SKILL.md")) {
        Ok(c) => skill_origin(&c),
        Err(_) => "preset", // 读不到 SKILL.md 无法证明是用户件，按出厂件保护（fail-closed）
    };
    if origin != "user" {
        return json_resp(
            stream,
            400,
            json!({"ok": false, "error": {"code": "K400", "field": "origin",
                "message": format!("技能 '{name}' 为出厂件（origin=preset），不可删除；如需定制请复制为用户技能")}}),
        )
        .await;
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => json_resp(stream, 200, json!({"ok": true, "name": name})).await,
        Err(e) => json_resp(stream, 500, json!({"ok": false, "error": {"code": "K500", "message": format!("删除失败: {e}")}})).await,
    }
}

// ───────────────────── 技能总仓库安装通道（0.2.0） ─────────────────────

/// 候选代码根（安装器与内嵌 python 都从这里找）：rsi_home → WORKSPACE_ROOT →
/// exe 祖先 → cwd。顺序即优先级：离「代码」越近越优先。
///
/// 为什么不是一个写死的路径：宿主有三种运行形态——仓库里 `cargo run`、安装副本
/// （只有 runtime/target/release + scripts/board.py）、打包后只有 exe + web-dist，
/// 而安装器只随**代码根**走。`config::rsi_home()` 只认 `scripts/board.py` /
/// `scripts/profile.py`，安装副本恰好没有 `skill_install.py`，所以逐个候选探测。
fn helper_roots() -> Vec<std::path::PathBuf> {
    let mut v: Vec<std::path::PathBuf> = vec![crate::config::rsi_home()];
    if let Ok(ws) = std::env::var("WORKSPACE_ROOT") {
        if !ws.trim().is_empty() {
            v.push(std::path::PathBuf::from(ws));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        v.extend(exe.ancestors().skip(1).map(|p| p.to_path_buf()));
    }
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd);
    }
    v
}

/// 定位 `scripts/skill_install.py`（技能安装器）。
///
/// 找不到时**不降级**：回退成「跳过哈希校验直接写盘」等于把安装通道变成任意代码
/// 写入，那比装不上更糟。错误文案要说清「把哪个文件放到哪里」。
fn find_skill_installer() -> Option<std::path::PathBuf> {
    helper_roots()
        .into_iter()
        .map(|r| r.join("scripts").join("skill_install.py"))
        .find(|p| p.is_file())
}

/// 定位 python：内嵌 `runtime-env/python/python.exe` 优先（打包机不一定有全局
/// python），退化到 PATH 上的 `python`。与 run.cmd 的 PATH 前置同一取向。
fn python_exe() -> std::path::PathBuf {
    for r in helper_roots() {
        for rel in ["runtime-env/python/python.exe", "runtime-env/bin/python"] {
            let p = r.join(rel);
            if p.is_file() {
                return p;
            }
        }
    }
    std::path::PathBuf::from(if cfg!(target_os = "windows") { "python" } else { "python3" })
}

/// 跑安装器（`--json` 输出），返回它打印的 JSON。
///
/// 为什么必须带超时：安装器要访问 GitHub（HEAD → registry → 并发 raw）。网络黑洞
/// 时它自己会等 TCP 超时，而 HTTP 层没有全局 deadline，于是请求会一直挂着，
/// 前端只看到「安装中…」不动。超时后明确报 504，而不是让用户猜。
async fn run_installer(args: &[String], timeout_secs: u64) -> Result<Value, (u16, String)> {
    let Some(helper) = find_skill_installer() else {
        return Err((
            500,
            "找不到 scripts/skill_install.py：技能安装通道需要它（随仓库分发）。\
             把它放到代码根的 scripts/ 下即可，例如 <代码根>\\scripts\\skill_install.py"
                .into(),
        ));
    };
    let py = python_exe();
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        tokio::process::Command::new(&py)
            .arg(&helper)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output(),
    )
    .await;
    let out = match out {
        Err(_) => {
            return Err((
                504,
                format!("技能安装器 {timeout_secs} 秒未返回（网络或技能总仓库不可达）"),
            ))
        }
        Ok(Err(e)) => return Err((500, format!("启动 python 失败（{}）：{e}", py.display()))),
        Ok(Ok(o)) => o,
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    match serde_json::from_str::<Value>(stdout.trim()) {
        Ok(v) => Ok(v),
        Err(e) => {
            let tail = |s: &str| {
                s.lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect::<String>()
            };
            let why = if tail(&stderr).is_empty() { tail(&stdout) } else { tail(&stderr) };
            Err((
                502,
                format!(
                    "技能安装器输出无法解析（{e}，退出码 {:?}）：{why}",
                    out.status.code()
                ),
            ))
        }
    }
}

/// 安装器错误码：单技能失败在 `results[]` 里，整批失败在顶层 `code`。
fn helper_code(v: &Value) -> String {
    if let Some(c) = v.get("code").and_then(Value::as_str) {
        return c.to_string();
    }
    if let Some(r) = v.get("results").and_then(Value::as_array) {
        if let Some(c) = r
            .iter()
            .filter(|x| x.get("ok").and_then(Value::as_bool) != Some(true))
            .find_map(|x| x.get("code").and_then(Value::as_str))
        {
            return c.to_string();
        }
    }
    "K500".into()
}

/// 哈希前缀（错误文案里只展示 12 位，够分辨、不刷屏）。
fn short_hash(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(|s| s.chars().take(12).collect::<String>())
        .unwrap_or_else(|| "?".into())
}

/// 把安装器的机器码翻成「用户能照做」的一句话。
///
/// 为什么要翻：安装器的错误码是给脚本用的（`E_HASH_MISMATCH`），前端 `api()`
/// 只认 `error.message`，不翻就只剩一个 HTTP 状态码——用户看到「安装失败：400」。
fn helper_message(v: &Value) -> String {
    if let Some(m) = v.get("message").and_then(Value::as_str) {
        return m.to_string();
    }
    if let Some(list) = v.get("skills").and_then(Value::as_array) {
        let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
        if !names.is_empty() {
            return format!("技能总仓库里没有：{}", names.join("、"));
        }
    }
    if let Some(r) = v.get("results").and_then(Value::as_array) {
        let fails: Vec<String> = r
            .iter()
            .filter(|x| x.get("ok").and_then(Value::as_bool) != Some(true))
            .map(|x| {
                let name = x.get("skill").and_then(Value::as_str).unwrap_or("?");
                let code = x.get("code").and_then(Value::as_str).unwrap_or("E_UNKNOWN");
                let hint = match code {
                    "E_HASH_MISMATCH" => format!(
                        "内容哈希不符（期望 {}…，实际 {}…），已拒绝落盘",
                        short_hash(x.get("expected")),
                        short_hash(x.get("actual"))
                    ),
                    "E_PRESET_PROTECTED" => "是出厂件（origin=preset），安装通道不覆盖".to_string(),
                    "E_NO_SKILL_MD" => "包里没有 SKILL.md".to_string(),
                    "E_NO_EXPECTED_HASH" => {
                        "总仓库 registry 缺 sha256（先跑 hub install.py --reindex）".to_string()
                    }
                    "E_FETCH" => format!(
                        "下载失败：{}",
                        x.get("message").and_then(Value::as_str).unwrap_or("")
                    ),
                    other => other.to_string(),
                };
                format!("{name}: {hint}")
            })
            .collect();
        if !fails.is_empty() {
            return fails.join("；");
        }
    }
    "安装失败（安装器未给出原因）".into()
}

/// GET /api/skills/catalog：技能总仓库清单 + 本地已装状态（same / differs / missing）。
///
/// 路由必须排在泛化的 `GET /api/skills/<name>` **之前**——match 首个命中即生效，
/// 否则 `catalog` 会被当成技能名去读，返回 K404「技能不存在: catalog」。
pub(crate) async fn get_skills_catalog(stream: &mut TcpStream) -> anyhow::Result<()> {
    let args = vec![
        "--list".to_string(),
        "--json".to_string(),
        "--to".to_string(),
        crate::config::skills_dir().display().to_string(),
    ];
    match run_installer(&args, 60).await {
        Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
            json_resp(stream, 200, v).await
        }
        Ok(v) => {
            json_resp(
                stream,
                502,
                json!({"ok": false, "error": {"code": helper_code(&v), "message": helper_message(&v)}}),
            )
            .await
        }
        Err((code, msg)) => {
            json_resp(
                stream,
                code,
                json!({"ok": false, "error": {"code": format!("K{code}"), "message": msg}}),
            )
            .await
        }
    }
}

/// POST /api/skills/install：从技能总仓库装一个（或一批）技能。
///
/// 三条不降级（任何一条放宽，这个端点就成了远程任意写盘）：
/// 1. 技能名先过 `valid_skill_name`（与 PUT/DELETE 同一把尺，不含分隔符即无法越出根）；
/// 2. 目标根固定 `config::skills_dir()`，**不由请求体指定**；
/// 3. 哈希校验在安装器里做，host 只转发结论——不回退成「跳过校验」。
pub(crate) async fn post_skill_install(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let Ok(req) = serde_json::from_slice::<Value>(body) else {
        return json_resp(stream, 400, bad_request("body 非法 JSON", None)).await;
    };
    // `name` 单个 / `names` 数组都收：前端一次装一个，批量留给命令行。
    let mut names: Vec<String> = Vec::new();
    if let Some(arr) = req.get("names").and_then(Value::as_array) {
        names.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(one) = req.get("name").and_then(Value::as_str) {
        names.push(one.to_string());
    }
    if names.is_empty() {
        return json_resp(stream, 400, bad_request("缺 name（或 names 数组）", Some("name"))).await;
    }
    if names.len() > 32 {
        return json_resp(stream, 400, bad_request("一次最多安装 32 个技能", Some("names"))).await;
    }
    if let Some(bad) = names.iter().find(|n| !valid_skill_name(n)) {
        return json_resp(
            stream,
            400,
            bad_request(
                format!("非法技能名: {bad}（仅字母数字/_/-，≤64 字符）"),
                Some("name"),
            ),
        )
        .await;
    }
    let dry = req.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let mut args = vec![
        "--json".to_string(),
        "--to".to_string(),
        crate::config::skills_dir().display().to_string(),
    ];
    if dry {
        args.push("--dry-run".to_string());
    }
    args.extend(names.iter().cloned());
    // 180s：单个技能 14 个文件实测约 3s，但要给「registry 4.7s + 慢网」留足余量。
    match run_installer(&args, 180).await {
        Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => json_resp(stream, 200, v).await,
        Ok(v) => {
            json_resp(
                stream,
                400,
                json!({"ok": false, "error": {"code": helper_code(&v), "message": helper_message(&v)}}),
            )
            .await
        }
        Err((code, msg)) => {
            json_resp(
                stream,
                code,
                json!({"ok": false, "error": {"code": format!("K{code}"), "message": msg}}),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_origin_and_tag_user() {
        // 来源判定——显式 preset / 缺省 user / 非法值 user / 无 frontmatter user
        let user_md = "---\nname: a\ndescription: d\norigin: user\n---\nbody";
        let preset_md = "---\nname: a\ndescription: d\norigin: preset\n---\nbody";
        assert_eq!(skill_origin(user_md), "user");
        assert_eq!(skill_origin(preset_md), "preset");
        assert_eq!(skill_origin("---\nname: a\ndescription: d\n---\n"), "user");
        assert_eq!(skill_origin("no frontmatter"), "user");

        // 打标：缺 origin → 闭合围栏前插入；已有 origin → 替换；无围栏 → 原样
        let tagged = tag_origin_user(preset_md);
        assert_eq!(skill_origin(&tagged), "user");
        assert!(tagged.contains("description: d\norigin: user\n---"));
        assert!(tagged.ends_with("body"));
        let retagged = tag_origin_user(user_md);
        assert_eq!(retagged.matches("origin").count(), 1, "重复打标幂等（旧行被替换）");
        assert_eq!(tag_origin_user("no fence"), "no fence");

        // 打标后正文不被复制/丢失
        let md_with_body = "---\nname: a\ndescription: d\n---\n\n# H\n\ntext\n";
        let t = tag_origin_user(md_with_body);
        assert_eq!(t.matches("# H").count(), 1);
        assert!(t.starts_with("---\nname: a\n"));
        assert!(t.ends_with("text\n"));
    }
}
