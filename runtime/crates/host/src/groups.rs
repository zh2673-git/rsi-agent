//! 群定义（P3）：群 = **成员名册**，不是调度器。
//!
//! 为什么只有名册、没有「任务→agent」映射：派给谁由**编排者 agent 在会话里判断**
//! （它跑在自己的实例里，受 K409 与预算约束，是一个普通 agent）。群定义里若出现
//! 映射，就等于在看板之外长出一个特权调度器——`program.md` §7 明确不做，§10 #15
//! 记了这条边界：群不读写 `.rsi/board.json`，只消费用户消息。
//!
//! 数据落点：`<data_root>/.rsi/groups/<gid>.json`，**一个群一个文件**。
//! 为什么不合并成一个 `groups.json`：合并就要「读-改-写」整份文件，两个窗口同时
//! 建群会互相覆盖（文件完整、少一个群，最难查的那种；`web/api/board.rs:11-14`
//! 记的正是这个教训）。一文件一群让新建/删除都是**单文件原子操作**
//! （tmp 同目录 + rename），不需要跨进程文件锁。
//!
//! 为什么放 host 而不是新插件：与看板同理——群定义是**视图数据**，没有自己的执行
//! 流，只有「读一个 JSON、校验几个字段、原子写回」。放进内核会污染运行时语义，
//! 放进 guest 插件又要跨进程只为读一个文件。host 是组合根，UI 数据的位置天然在这里。
//!
//! 与 `instances.rs` 的分工：**成员是否真的活着**由 `instances::agent_target`
//! 判定（它已经做了名字校验 + `instance.json` 自述名比对 + `identity_alive` 探活），
//! 本文件不重抄那套判据——抄第二份就是第二个 bug 源。

use serde_json::{json, Value};
use std::path::PathBuf;

/// 成员上限。取 8 不是随手写的：`agents` 插件 manifest 的 `max_inflight` 也是 8
/// （`agents.rs`），更大的群无法并发扇出，只能串行——那就不该假装它是「群」。
pub const MAX_MEMBERS: usize = 8;

/// 群名长度上限（展示用，不影响 id）。
pub const MAX_NAME_CHARS: usize = 40;

/// id 长度上限：与 `profile.rs::valid_domain`、`scripts/board.py` 的域/名字口径同量级，
/// 也保证 `<gid>.json` 不会在 Windows 路径长度上出问题。
const ID_MAX: usize = 24;

/// 编排者会话前缀：群 `gid` 的编排者会话固定为 `grp-<gid>`。
/// 用前缀而不是裸 gid，是为了让「这是群会话」在 trace 文件名/前端车道里一眼可辨，
/// 且永远不可能与用户手建的会话名撞车（用户会话名没有强制前缀，但 `grp-` 足够窄）。
pub const SESSION_PREFIX: &str = "grp-";

/// 一个群的定义（纯数据，无行为；序列化手写以免为一个结构体引入 derive 依赖）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    /// 名册（去重后的顺序即展示顺序）
    pub members: Vec<String>,
    /// 编排者：必须是 `members` 里的一员（不是特权角色，只是「这个群的会话由谁跑」）
    pub orchestrator: String,
    /// 编排者会话 id，恒为 `grp-<id>`（由 [`session_id_for`] 派生，不接受客户端指定）
    pub session_id: String,
    /// Unix 秒（与 `instance.json` 的 `created_at` 同口径）
    pub created_at: u64,
}

impl Group {
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "members": self.members,
            "orchestrator": self.orchestrator,
            "session_id": self.session_id,
            "created_at": self.created_at,
        })
    }

    /// 读侧宽容但不自欺：形状不自洽（id 非法 / 空名册 / 编排者不在名册）一律 `None`，
    /// 让调用方当「这个群不存在」处理，而不是把一个坏群带进 UI 再炸在下游。
    pub fn from_value(v: &Value) -> Option<Group> {
        let id = v.get("id").and_then(Value::as_str)?.trim().to_string();
        if !valid_id(&id) {
            return None;
        }
        let name = v.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let members: Vec<String> = v
            .get("members")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if members.is_empty() {
            return None;
        }
        let orchestrator = v
            .get("orchestrator")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !members.contains(&orchestrator) {
            return None;
        }
        // session_id 恒由 id 派生，**不读文件里的值**：手工改过的 session_id 一旦被采信，
        // 两个群就可能指向同一个会话（上下文串台），而串台是最难回溯的一类 bug。
        Some(Group {
            id: id.clone(),
            name,
            members,
            orchestrator,
            session_id: session_id_for(&id),
            created_at: v.get("created_at").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}

/// 编排者会话 id（`grp-<gid>`）。唯一派生点：web 层建群与读群都走它，不各写一遍。
pub fn session_id_for(id: &str) -> String {
    format!("{SESSION_PREFIX}{id}")
}

/// id 形状：小写字母 / 数字 / 连字符，1..=24，**首尾不能是连字符**。
/// 首尾禁连字符是为了让 `-<gid>-` 这类拼路径/拼会话名的用法不会产生 `--` 歧义。
pub fn valid_id(s: &str) -> bool {
    let n = s.chars().count();
    if n == 0 || n > ID_MAX {
        return false;
    }
    if !s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return false;
    }
    let first = s.chars().next().unwrap_or('-');
    let last = s.chars().last().unwrap_or('-');
    first != '-' && last != '-'
}

/// 由群名推 id：小写、非 `[a-z0-9]` 折成 `-`、折叠连续 `-`、去首尾 `-`、截断 24。
/// 中文名会折成空串——此时调用方必须显式给 `id`（不猜、不拼音化：猜错比报错糟）。
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.trim().chars() {
        let lc = c.to_ascii_lowercase();
        if lc.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(lc);
        } else {
            dash = true;
        }
        if out.chars().count() >= ID_MAX {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    trimmed.chars().take(ID_MAX).collect::<String>().trim_end_matches('-').to_string()
}

/// 群定义目录。`RSI_GROUPS_DIR` 可覆盖（测试隔离用），否则 `<data_root>/.rsi/groups`。
///
/// `data_root` 判定与 `web/api/board.rs::data_root` **同源**（`RSI_HOME` → `WORKSPACE_ROOT`
/// → cwd）：群定义必须与看板/画像落在同一个根上，否则「新窗口看不到群」会变成
/// 又一条只在多窗口形态下复现的怪症。改一侧必须改另一侧。
pub fn groups_dir() -> PathBuf {
    let raw = std::env::var("RSI_GROUPS_DIR").unwrap_or_default();
    let raw = raw.trim();
    if !raw.is_empty() {
        return PathBuf::from(raw);
    }
    for key in ["RSI_HOME", "WORKSPACE_ROOT"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if !v.is_empty() {
                return PathBuf::from(v).join(".rsi").join("groups");
            }
        }
    }
    std::env::current_dir()
        .unwrap_or_default()
        .join(".rsi")
        .join("groups")
}

fn group_path(id: &str) -> PathBuf {
    groups_dir().join(format!("{id}.json"))
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 读一个群；id 非法 / 文件缺失 / JSON 坏 / 形状不自洽 → `None`（不 panic、不清零）。
pub fn load_group(id: &str) -> Option<Group> {
    if !valid_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(group_path(id)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let g = Group::from_value(&v)?;
    // 文件名与自述 id 必须一致：注册表被手工改过时，按文件名删群会删到「另一个群」上
    if g.id != id {
        return None;
    }
    Some(g)
}

/// 列出全部群（按 id 排序）。坏文件跳过而不是整体失败——一个手改坏的群不该让整个
/// 群面板白屏（与 `board.rs::load_board` 的「坏文件不覆盖、不静默清零」同一纪律）。
pub fn list_groups() -> Vec<Group> {
    let Ok(rd) = std::fs::read_dir(groups_dir()) else {
        return Vec::new();
    };
    let mut out: Vec<Group> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(g) = load_group(stem) {
            out.push(g);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 原子写：tmp 同目录 + rename（NTFS 上是替换语义，崩溃不留半截 JSON）。
pub fn save_group(g: &Group) -> std::io::Result<()> {
    let p = group_path(&g.id);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&g.to_value()).unwrap_or_else(|_| "{}".into());
    let tmp = p.with_file_name(format!("{}.json.tmp", g.id));
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, &p)
}

/// 删一个群。返回 `Ok(false)` = 本来就没有（调用方据此回 404，而不是假装删掉了）。
pub fn delete_group(id: &str) -> Result<bool, String> {
    if !valid_id(id) {
        return Err(format!("id 非法: {id:?}"));
    }
    let p = group_path(id);
    match std::fs::remove_file(&p) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("删群定义失败: {e}")),
    }
}

/// 测试用进程级环境锁：`RSI_GROUPS_DIR` 是共享可变状态，而 `groups.rs` 与
/// `web/api/groups.rs` 两个测试模块都要改它——**必须共用同一把锁**，
/// 各自声明一个 `static ENV_LOCK` 只会让两个模块的用例互相踩（实证：一模块的
/// `Drop` 清掉环境变量，另一模块的断言随即读到空目录）。
#[cfg(test)]
pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox {
        _g: std::sync::MutexGuard<'static, ()>,
        dir: PathBuf,
    }

    impl Sandbox {
        fn new(tag: &str) -> Sandbox {
            let g = env_lock();
            let dir = std::env::temp_dir().join(format!("rsi-groups-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("RSI_GROUPS_DIR", &dir);
            Sandbox { _g: g, dir }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
            std::env::remove_var("RSI_GROUPS_DIR");
        }
    }

    /// `groups_dir()` 每次调用都现读环境变量，但 `std::env::set_var` 与其它线程的读
    /// 之间没有同步——而 cargo test 默认多线程跑用例，`Sandbox` 的锁只串行本模块的
    /// 用例。为让「目录就是我以为的那个」这件事有断言而不是靠运气，这里显式比对一次。
    fn assert_dir_is(sb: &Sandbox) {
        assert_eq!(groups_dir(), sb.dir, "RSI_GROUPS_DIR 未生效（环境被别的线程改过？）");
    }

    fn sample(id: &str) -> Group {
        Group {
            id: id.to_string(),
            name: "审查组".into(),
            members: vec!["a".into(), "b".into()],
            orchestrator: "a".into(),
            session_id: session_id_for(id),
            created_at: now_secs(),
        }
    }

    #[test]
    fn group_crud_roundtrip() {
        let sb = Sandbox::new("crud");
        assert_dir_is(&sb);
        let g = sample("review-1");
        save_group(&g).unwrap();
        // 落盘位置必须是 groups_dir()/<id>.json，且没有残留 .tmp
        assert!(sb.dir.join("review-1.json").is_file());
        assert!(!sb.dir.join("review-1.json.tmp").exists(), "rename 后不许留 tmp");
        assert_eq!(load_group("review-1").as_ref(), Some(&g));
        assert_eq!(list_groups(), vec![g.clone()]);

        // 第二个群：列表按 id 排序
        let g2 = sample("alpha");
        save_group(&g2).unwrap();
        let ids: Vec<String> = list_groups().into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec!["alpha".to_string(), "review-1".to_string()]);

        assert!(delete_group("review-1").unwrap());
        assert!(!delete_group("review-1").unwrap(), "重复删必须回 false（调用方据此回 404）");
        assert_eq!(list_groups().len(), 1);
    }

    #[test]
    fn group_id_shape_and_slug() {
        let max24 = "x".repeat(24);
        let max25 = "x".repeat(25);
        for ok in ["a", "review-1", "team2", max24.as_str()] {
            assert!(valid_id(ok), "{ok} 应当合法");
        }
        for bad in ["", "Review", "a_b", "-a", "a-", "a b", max25.as_str(), "群"] {
            assert!(!valid_id(bad), "{bad:?} 应当非法");
        }
        assert_eq!(slug("Review Team"), "review-team");
        assert_eq!(slug("  a//b  "), "a-b");
        assert_eq!(slug("审查组"), "", "中文名折不出 id：必须由调用方显式给，不猜拼音");
        assert_eq!(slug("A-1"), "a-1");
        assert!(valid_id(&slug(&"z".repeat(40))), "slug 结果必须总能过 valid_id");
    }

    #[test]
    fn group_session_id_namespaced() {
        // 编排者会话恒为 grp-<gid>：不同群永不共用一个会话（共用即上下文串台）
        assert_eq!(session_id_for("review-1"), "grp-review-1");
        let mut g = sample("review-1");
        // 文件里被手改成别的 session_id：以派生值为准，不接受客户端/手工指定
        let mut v = g.to_value();
        v["session_id"] = json!("someone-else");
        assert_eq!(Group::from_value(&v).unwrap().session_id, "grp-review-1");
        g.session_id = session_id_for("x");
        assert_eq!(g.session_id, "grp-x");
    }

    #[test]
    fn group_read_side_rejects_inconsistent_shape() {
        let g = sample("review-1");
        let base = g.to_value();
        // 编排者不在名册 → 整条作废（否则「谁跑这个群」没有答案）
        let mut v = base.clone();
        v["orchestrator"] = json!("nobody");
        assert!(Group::from_value(&v).is_none());
        // 空名册
        let mut v = base.clone();
        v["members"] = json!([]);
        assert!(Group::from_value(&v).is_none());
        // id 非法
        let mut v = base.clone();
        v["id"] = json!("Bad_ID");
        assert!(Group::from_value(&v).is_none());
        // 正样本仍能读回
        assert_eq!(Group::from_value(&base).unwrap(), g);
    }

    #[test]
    fn group_bad_file_is_skipped_not_fatal() {
        let sb = Sandbox::new("corrupt");
        save_group(&sample("good")).unwrap();
        std::fs::write(sb.dir.join("broken.json"), "{ not json").unwrap();
        std::fs::write(sb.dir.join("Bad_Name.json"), "{}").unwrap();
        std::fs::write(sb.dir.join("note.txt"), "ignore me").unwrap();
        let ids: Vec<String> = list_groups().into_iter().map(|x| x.id).collect();
        assert_eq!(ids, vec!["good".to_string()], "坏文件与非 json 一律跳过，不拖垮列表");
    }
}
