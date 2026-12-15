//! 群定义的 Web 端点（P3）：`GET/POST /api/groups`、`GET/DELETE /api/groups/<gid>`。
//!
//! 存储与形状纪律全在 [`crate::groups`]（原子写、坏文件跳过、id 规则）；本文件只做
//! 三件事：解析请求体、**建群前的 fail-closed 探活**、把结果包成响应。
//!
//! 为什么建群要探活（fail-closed）：群的全部意义是「往里派活」。允许把离线/不存在的
//! 名字写进名册，等于让用户建出一个**看起来成功、一用就报 K404** 的群，而错误要到
//! 第一次派活才出现——那时已经没有人会怀疑是建群那一刻的问题。
//! 探活走 `instances::agent_target`（名字校验 + `instance.json` 自述名比对 +
//! `identity_alive` 身份探活），**不在本文件重抄一份**：抄第二份就是第二个 bug 源。
//!
//! 建群**不创建会话**：`grp-<gid>` 只是一个会话名，agent-loop 在第一次 chat 时按需
//! 建会话文件。这里凭空造一个空会话只会让「会话列表」多一条永远没有内容的记录。
//!
//! 形状校验与探活**分两步**（`validate_shape` → `probe_members`）：形状错要立刻回，
//! 不必等 8 次可能各退 1.5s 的探活；而探活本身并行做，串行就是 12s 干等。

use super::super::{bad_request, json_resp};
use crate::groups::{self, Group};
use serde_json::{json, Value};
use tokio::net::TcpStream;

/// 只验形状（不联网、不落盘）：建群请求 → `Group`。
/// 错误一律 `(状态码, 响应体)`，形状同 `board.rs::err`（`K400 + field + details`）；
/// **不复用 K403**——`agent-loop/src/lib.rs` 已占用它表示「回合不属于此会话」。
pub(super) fn validate_shape(body: &Value) -> Result<Group, (u16, Value)> {
    // ── id：显式给了就用，否则由名字折（中文名折不出 → 明确报错，不猜拼音）──
    let explicit = body
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let id = match explicit {
        Some(s) => s.to_string(),
        None => groups::slug(&name),
    };
    if id.is_empty() {
        return Err((
            400,
            err(
                "K400",
                "群 id 缺失：名字里没有可折成 id 的字符（中文名请显式给 id）",
                Some("id"),
            ),
        ));
    }
    if !groups::valid_id(&id) {
        return Err((
            400,
            err(
                "K400",
                format!("id 非法（须匹配 ^[a-z0-9][a-z0-9-]{{0,22}}[a-z0-9]$）：{id:?}"),
                Some("id"),
            ),
        ));
    }
    if groups::load_group(&id).is_some() {
        return Err((
            400,
            err("K400", format!("群 {id} 已存在（先删再建，或换一个 id）"), Some("id")),
        ));
    }

    // ── 名册：去重保序、非空、上限 MAX_MEMBERS ──
    let Some(raw) = body.get("members").and_then(Value::as_array) else {
        return Err((400, err("K400", "members 必须是字符串数组", Some("members"))));
    };
    let mut members: Vec<String> = Vec::new();
    for (i, m) in raw.iter().enumerate() {
        let Some(s) = m.as_str() else {
            return Err((
                400,
                err("K400", format!("members[{i}] 必须是字符串"), Some("members")),
            ));
        };
        let s = s.trim();
        if s.is_empty() {
            return Err((
                400,
                err("K400", format!("members[{i}] 不能为空"), Some("members")),
            ));
        }
        if !members.iter().any(|x| x == s) {
            members.push(s.to_string());
        }
    }
    if members.is_empty() {
        return Err((400, err("K400", "members 不能为空", Some("members"))));
    }
    if members.len() > groups::MAX_MEMBERS {
        return Err((
            400,
            err(
                "K400",
                format!("members 最多 {} 个（在途上限同 agents 插件）", groups::MAX_MEMBERS),
                Some("members"),
            ),
        ));
    }

    // ── 编排者：必须在名册里。不是特权角色，只是「这个群的会话由谁跑」──
    let orchestrator = body
        .get("orchestrator")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let orchestrator = if orchestrator.is_empty() {
        members[0].clone() // 缺省取名册第一位：让「只想快点建个群」不必填两遍
    } else {
        orchestrator
    };
    if !members.contains(&orchestrator) {
        return Err((
            400,
            err(
                "K400",
                format!("orchestrator {orchestrator:?} 必须是 members 之一"),
                Some("orchestrator"),
            ),
        ));
    }

    let display = if name.is_empty() { id.clone() } else { name };
    if display.chars().count() > groups::MAX_NAME_CHARS {
        return Err((
            400,
            err(
                "K400",
                format!("name 最多 {} 字符", groups::MAX_NAME_CHARS),
                Some("name"),
            ),
        ));
    }
    Ok(Group {
        session_id: groups::session_id_for(&id),
        id,
        name: display,
        members,
        orchestrator,
        created_at: groups::now_secs(),
    })
}

/// 并行探活：离线实例每次 connect 失败要退 ~1.5s，串行 8 个成员就是 12s 干等。
/// 与 `instances::list_instances` 的 `thread::scope` 同一手法（阻塞 IO 放线程里）。
/// 返回与 `members` 等长的 `Option<失败原因>`（`None` = 在线）。
pub(super) fn probe_members(members: &[String]) -> Vec<Option<String>> {
    std::thread::scope(|s| {
        let handles: Vec<_> = members
            .iter()
            .map(|m| s.spawn(move || crate::instances::agent_target(m).err()))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Some("探活线程 panic".into())))
            .collect()
    })
}

/// 把探活结果里失败的那几个挑成 `details.offline`（成功的不进响应体，减少噪音）。
pub(super) fn offline_rows(members: &[String], results: Vec<Option<String>>) -> Vec<Value> {
    members
        .iter()
        .zip(results)
        .filter_map(|(n, e)| e.map(|why| json!({"name": n, "reason": why})))
        .collect()
}

/// 有离线成员 → 整条拒绝（fail-closed）。抽成函数是为了让这条判据能单测，
/// 不必真的起实例或真的退 1.5s。
pub(super) fn reject_offline(offline: &[Value]) -> (u16, Value) {
    (
        400,
        json!({
            "ok": false,
            "error": {
                "code": "K400",
                "message": format!("{} 个成员未在线，群未创建（离线成员派活必然失败）", offline.len()),
                "field": "members",
                "details": {"offline": offline},
            }
        }),
    )
}

fn err(code: &str, message: impl Into<String>, field: Option<&str>) -> Value {
    let mut e = json!({"code": code, "message": message.into()});
    if let Some(f) = field {
        e["field"] = json!(f);
    }
    json!({"ok": false, "error": e})
}

/// GET /api/groups：全部群（前端群面板一次拿全，不做多次往返）。
pub(crate) async fn groups_list(stream: &mut TcpStream) -> anyhow::Result<()> {
    let list: Vec<Value> = tokio::task::spawn_blocking(|| {
        groups::list_groups().iter().map(Group::to_value).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    json_resp(stream, 200, json!({"ok": true, "groups": list})).await
}

/// GET /api/groups/<gid>：单个群 + 成员的实时在线快照（进群面板时刷新用）。
pub(crate) async fn groups_show(stream: &mut TcpStream, gid: &str) -> anyhow::Result<()> {
    let gid = gid.trim().trim_end_matches('/').to_string();
    if gid.is_empty() || !groups::valid_id(&gid) {
        return json_resp(stream, 400, bad_request("群 id 非法", Some("id"))).await;
    }
    let found = tokio::task::spawn_blocking({
        let gid = gid.clone();
        move || {
            groups::load_group(&gid).map(|g| {
                let results = probe_members(&g.members);
                let rows = offline_rows(&g.members, results);
                let mut v = g.to_value();
                let names: Vec<Value> = g
                    .members
                    .iter()
                    .map(|n| {
                        let off = rows.iter().find(|r| r["name"] == json!(n));
                        json!({"name": n, "online": off.is_none(), "reason": off.map(|r| r["reason"].clone())})
                    })
                    .collect();
                v["members_online"] = json!(names);
                v
            })
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match found {
        Some(v) => json_resp(stream, 200, json!({"ok": true, "group": v})).await,
        None => {
            json_resp(
                stream,
                404,
                json!({"ok": false, "error": {"code": "K404", "message": format!("群不存在: {gid}")}}),
            )
            .await
        }
    }
}

/// POST /api/groups：建群（形状错立刻回，探活不过整条拒绝，见模块文档）。
pub(crate) async fn groups_create(stream: &mut TcpStream, body: &[u8]) -> anyhow::Result<()> {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            return json_resp(stream, 400, bad_request(format!("body 非法 JSON: {e}"), None)).await
        }
    };
    // 形状校验纯计算，放当前线程即可（不阻塞：没有 IO）
    let g = match validate_shape(&req) {
        Ok(g) => g,
        Err((status, v)) => return json_resp(stream, status, v).await,
    };
    let members = g.members.clone();
    let results = tokio::task::spawn_blocking(move || probe_members(&members))
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    let offline = offline_rows(&g.members, results);
    if !offline.is_empty() {
        let (status, v) = reject_offline(&offline);
        return json_resp(stream, status, v).await;
    }
    let saved = tokio::task::spawn_blocking({
        let g = g.clone();
        move || groups::save_group(&g)
    })
    .await
    .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match saved {
        Ok(()) => {
            tracing::info!(group = %g.id, orchestrator = %g.orchestrator, "已建群");
            json_resp(stream, 200, json!({"ok": true, "group": g.to_value()})).await
        }
        Err(e) => {
            json_resp(
                stream,
                500,
                json!({"ok": false, "error": {"code": "K500", "message": format!("写群定义失败: {e}")}}),
            )
            .await
        }
    }
}

/// DELETE /api/groups/<gid>：删群定义。**不删会话**——`grp-<gid>` 里的对话是历史，
/// 用户可能还想翻；删群只表示「不再用这个名册」，与删会话是两个动作。
pub(crate) async fn groups_delete(stream: &mut TcpStream, gid: &str) -> anyhow::Result<()> {
    let gid = gid.trim().trim_end_matches('/').to_string();
    if gid.is_empty() || !groups::valid_id(&gid) {
        return json_resp(stream, 400, bad_request("群 id 非法", Some("id"))).await;
    }
    let res = tokio::task::spawn_blocking({
        let gid = gid.clone();
        move || groups::delete_group(&gid)
    })
    .await
    .map_err(|e| anyhow::anyhow!("spawn_blocking 失败: {e}"))?;
    match res {
        Ok(true) => json_resp(stream, 200, json!({"ok": true, "deleted": gid})).await,
        Ok(false) => {
            json_resp(
                stream,
                404,
                json!({"ok": false, "error": {"code": "K404", "message": format!("群不存在: {gid}")}}),
            )
            .await
        }
        Err(e) => {
            json_resp(
                stream,
                500,
                json!({"ok": false, "error": {"code": "K500", "message": e}}),
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 与 `groups.rs` 的用例共享**同一把**环境锁（`crate::groups::env_lock`）：
    /// 两个测试模块都改 `RSI_GROUPS_DIR`，各自声明一个 static 就会互相踩。
    struct Sandbox {
        _g: std::sync::MutexGuard<'static, ()>,
        dir: PathBuf,
    }

    impl Sandbox {
        fn new(tag: &str) -> Sandbox {
            let g = groups::env_lock();
            let dir = std::env::temp_dir()
                .join(format!("rsi-groups-api-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("RSI_GROUPS_DIR", &dir);
            // 目录断言：让「落盘落在我以为的地方」成为可核对的判据，而不是靠运气
            assert_eq!(groups::groups_dir(), dir, "RSI_GROUPS_DIR 未生效");
            Sandbox { _g: g, dir }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
            std::env::remove_var("RSI_GROUPS_DIR");
        }
    }

    #[test]
    fn group_crud_roundtrip_via_api() {
        let _sb = Sandbox::new("roundtrip");
        let req = json!({"name": "review", "members": ["a", "b"], "orchestrator": "b"});
        let g = validate_shape(&req).unwrap();
        assert_eq!(g.id, "review", "名字能折出 id 时不必显式给");
        assert_eq!(g.session_id, "grp-review");
        assert_eq!(g.orchestrator, "b");
        groups::save_group(&g).unwrap();
        assert!(groups::load_group("review").is_some());

        // 同名再建：拒绝（不是静默覆盖——覆盖会丢掉原有名册）
        let e = validate_shape(&req).unwrap_err();
        assert_eq!(e.0, 400);
        assert_eq!(e.1["error"]["field"], json!("id"));
        assert!(groups::delete_group("review").unwrap());
        assert!(validate_shape(&req).is_ok(), "删掉后同名可重建");
    }

    #[test]
    fn group_rejects_unknown_member() {
        let _sb = Sandbox::new("unknown");
        let g = validate_shape(&json!({"name": "g1", "members": ["a", "ghost"], "orchestrator": "a"}))
            .unwrap();
        // 假探活结果：a 在线、ghost 离线（真探活走 instances::agent_target，需起实例）
        let results = vec![None, Some("实例 ghost 未在线".to_string())];
        let offline = offline_rows(&g.members, results);
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0]["name"], json!("ghost"));
        let (status, v) = reject_offline(&offline);
        assert_eq!(status, 400);
        assert_eq!(v["error"]["field"], json!("members"));
        assert_eq!(v["error"]["details"]["offline"][0]["name"], json!("ghost"));
        assert!(groups::load_group("g1").is_none(), "探活不过不许落盘");
    }

    #[test]
    fn group_orchestrator_must_be_member() {
        let _sb = Sandbox::new("orch");
        let e = validate_shape(&json!({"name": "g2", "members": ["a", "b"], "orchestrator": "c"}))
            .unwrap_err();
        assert_eq!(e.0, 400);
        assert_eq!(e.1["error"]["field"], json!("orchestrator"));
        // 缺省编排者 = 名册第一位（只想快点建群时不必填两遍）
        let g = validate_shape(&json!({"name": "g3", "members": ["a", "b"]})).unwrap();
        assert_eq!(g.orchestrator, "a");
    }

    #[test]
    fn group_members_deduped_and_capped() {
        let _sb = Sandbox::new("cap");
        let g = validate_shape(&json!({"name": "g4", "members": ["a", "a", " b ", "b"]})).unwrap();
        assert_eq!(g.members, vec!["a".to_string(), "b".to_string()], "去重保序、trim");

        let many = vec!["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9"];
        let e = validate_shape(&json!({"name": "g5", "members": many})).unwrap_err();
        assert_eq!(e.1["error"]["field"], json!("members"), "超过 8 个必须拒（在途上限）");

        assert!(validate_shape(&json!({"name": "g6", "members": []})).is_err());
        assert!(validate_shape(&json!({"name": "g7", "members": ["a", 1]})).is_err(), "非字符串元素必须拒");
        assert!(validate_shape(&json!({"name": "g8"})).is_err(), "缺 members 必须拒");
    }

    #[test]
    fn group_id_comes_from_explicit_or_slug() {
        let _sb = Sandbox::new("id");
        // 中文名折不出 id → 必须显式给（不猜拼音）
        let e = validate_shape(&json!({"name": "审查组", "members": ["a"]})).unwrap_err();
        assert_eq!(e.1["error"]["field"], json!("id"));
        // 显式 id 优先，name 保留中文用于展示
        let g = validate_shape(&json!({"id": "review-2", "name": "审查组", "members": ["a"]})).unwrap();
        assert_eq!((g.id.as_str(), g.name.as_str()), ("review-2", "审查组"));
        // 非法 id（大写 / 下划线 / 中文）一律拒
        for bad in ["Review", "a_b", "群", "a--"] {
            assert!(
                validate_shape(&json!({"id": bad, "members": ["a"]})).is_err(),
                "{bad} 应当被拒"
            );
        }
        // 名字超长
        let long = "长".repeat(groups::MAX_NAME_CHARS + 1);
        let e = validate_shape(&json!({"id": "g9", "name": long, "members": ["a"]})).unwrap_err();
        assert_eq!(e.1["error"]["field"], json!("name"));
    }
}
