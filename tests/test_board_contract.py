# -*- coding: utf-8 -*-
"""B 轮（单会话形态 + 任务看板 / 灵感看板）的轻量契约回归。

只读源码文本断言 + 纯函数级 CLI 测试，不启动 host；覆盖「补丁幂等 + 关键不变量」，
防止后续升级运行时快照时把本轮的 UI/提示词/数据契约整体冲掉而毫无报警。
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PDIR = ROOT / "scripts" / "patches"
BOARD_PY = ROOT / "scripts" / "board.py"


def read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def board_json(*args: str, ws: Path) -> tuple[int, dict]:
    """在指定工作区跑 board.py，返回 (exit_code, 解析后的输出)。"""
    env = dict(os.environ)
    env["WORKSPACE_ROOT"] = str(ws)
    env.pop("RSI_BOARD_PATH", None)
    r = subprocess.run(
        [sys.executable, str(BOARD_PY), *args],
        capture_output=True, text=True, encoding="utf-8", env=env,
    )
    try:
        out = json.loads(r.stdout)
    except ValueError:
        raise AssertionError(f"board.py 输出不是 JSON: stdout={r.stdout!r} stderr={r.stderr!r}")
    return r.returncode, out


def seed_inspiration(ws: Path, text: str, *, tags: list[str] | None = None,
                     status: str = "open", tasks: list[str] | None = None) -> str:
    """直接写 board.json 造一条灵感，返回其 id。

    为什么不走 CLI：G 轮起 **agent 侧没有灵感写命令**（I-20261108-04「agent 不能编辑，
    用户可以编辑」）。灵感的增删改只走 UI。测试要造灵感数据，就必须像 UI 那样直接
    写文件——这既是新的正确契约，也让测试不再依赖一条被刻意移除的通道。
    """
    day = "20261108"
    p = ws / ".rsi" / "board.json"
    p.parent.mkdir(parents=True, exist_ok=True)
    board = json.loads(p.read_text(encoding="utf-8")) if p.is_file() else {
        "version": 1, "tasks": [], "inspirations": [],
    }
    items = board.setdefault("inspirations", [])
    n = len(items) + 1
    iid = f"I-{day}-{n:02d}"
    items.insert(0, {
        "id": iid, "text": text, "tags": tags or [], "status": status,
        "tasks": tasks or [], "created_at": "2026-11-08T00:00:00Z",
        "updated_at": "2026-11-08T00:00:00Z",
    })
    p.write_text(json.dumps(board, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    return iid


class PatchSetTest(unittest.TestCase):
    def test_b_round_patches_well_formed(self):
        ids = []
        for f in sorted(PDIR.glob("*.json")):
            d = json.loads(f.read_text(encoding="utf-8"))
            ids.append(d["id"])
            self.assertTrue(d.get("description"), f"{f.name} 缺 description")
            if d.get("create"):
                self.assertTrue((PDIR / d["content_file"]).is_file(), f"{f.name} content_file 缺失")
                self.assertTrue(d.get("create_marker"), f"{f.name} 缺 create_marker")
            else:
                self.assertTrue((ROOT / d["file"]).is_file(), f"{f.name} 目标不存在: {d['file']}")
                for key in ("anchor_file", "patch_file"):
                    if key in d:
                        self.assertTrue((PDIR / d[key]).is_file(), f"{f.name} {key} 缺失")
                self.assertTrue("anchor" in d or "anchor_file" in d, f"{f.name} 既无 anchor 也无 anchor_file")
                self.assertTrue("patch" in d or "patch_file" in d, f"{f.name} 既无 patch 也无 patch_file")
        self.assertEqual(len(ids), len(set(ids)), "补丁 id 必须全局唯一")

    def test_b_round_patches_present(self):
        """B/FE/C/D 四轮补丁在位（被误删时立刻可见）。

        退役口径（P5b 先例，逐轮累积）：区域被后继补丁合法改写、**终态内容仍在位**时，
        补丁转 `retired/` 留档——退役不等于功能消失。故这里查「活跃 ∪ retired」并集，
        另单独断言「退役的那批确实有留档」，防止有人删了补丁又删了留档。
        C 轮退役：`B5`、`FE1`（区域被 `C-CTX-CHAT` / `FE8-SIDEBAR` 改写）。
        D 轮退役：`B2`/`B3`/`C5-LAYOUT-OP`（board.rs 与 web 路由被 D6/D11/D13 拆散）、
        `C-CTX-MOD`/`C-CTX-CHAT`（chat.rs/lib.rs 被 D3/D5 改写）、`FE2`/`FE7-BOARD`
        （index.html 与 app-board.js 被 D9/D14/D16 改写）。
        """
        ids = {json.loads(f.read_text(encoding="utf-8"))["id"] for f in PDIR.glob("*.json")}
        retired_names = {f.name for f in (PDIR / "retired").glob("*.retired")}
        retired_ids = set()
        for f in (PDIR / "retired").glob("*.retired"):
            try:
                retired_ids.add(json.loads(f.read_text(encoding="utf-8"))["id"])
            except (ValueError, KeyError):
                continue
        every = ids | retired_ids
        for pid in ("B1", "B4a", "B4b", "B4c", "B6", "B7", "FE3", "FE4", "FE5", "FE6",
                    "C-CTX-MODULE", "C-CTX-SKILLS", "C-TESTS", "C1-BOARD-FNS", "C2-LOAD-LAYOUT",
                    "C3-GET-HEAD", "C4-GET-BODY", "C6-OP-DOC", "C8-BOARD-TESTS", "C-STYLE",
                    "FE8-SIDEBAR"):
            self.assertIn(pid, every, f"补丁 {pid} 缺失（活跃或 retired 都应有）")
        for fname in ("b5-chat-want-plan.json.retired", "fe1-index-sidebar.json.retired",
                      "b2-api-mod-export.json.retired", "b3-web-board-routes.json.retired",
                      "c5-layout-op.json.retired", "c-ctx-mod.json.retired",
                      "c-ctx-chat.json.retired", "fe2-index-header.json.retired",
                      "fe7-board.json.retired"):
            self.assertIn(fname, retired_names, f"退役补丁需留档: {fname}")
        # D 轮新增补丁在位（活跃）
        for pid in ("D1-PROFILE-MODULE", "D2-PROFILE-MOD", "D3-CHAT-PROFILE", "D4-SKILLS-PROFILE",
                    "D5-USER-REFS", "D6-BOARD-INSP-OPS", "D7-INSP-EDIT-FNS", "D8-INSP-ROW-ED",
                    "D9-BOARD-WIN", "D10-REFRESH-WIN", "D11-BOARD-LINK", "D12-BOARD-LINK-EXPORT",
                    "D13-BOARD-LINK-ROUTE", "D14-INDEX-HEAD", "D15-INDEX-WIN", "D16-INDEX-SCRIPTS",
                    "D17-STYLE-WIN", "D18-QUEUE-EDIT", "D19-ROLLBACK-DRAFT", "D20-INDEX-QHEAD",
                    "D21-BOARD-DECOMPOSE", "D22-SKILLS-DECOMPOSE"):
            self.assertIn(pid, ids, f"D 轮补丁 {pid} 缺失")


class SingleSessionUITest(unittest.TestCase):
    def test_sidebar_has_board_not_sessions(self):
        html = read("runtime/crates/host/web-dist/index.html")
        # 单会话：无会话列表容器、无「新建对话」、无会话小标
        self.assertNotIn('id="sessions"', html, "左栏不得再有会话列表容器")
        self.assertNotIn('id="newchat"', html, "左栏不得再有「新建对话」")
        self.assertNotIn('id="session-tag"', html, "header 不得再显示会话名")
        # C 轮：左栏不再是两个写死分区，而是布局装配容器（章节由 app-board.js 按 layout 装配）
        self.assertIn('id="board-sections"', html, "左栏必须有布局装配容器")
        self.assertLess(html.index('id="board-sections"'), html.index('id="btn-newwin"'),
                        "章节容器必须在底部窗口操作之前")
        # 新窗口入口保留（多实例仍需要）
        self.assertIn('id="btn-newwin"', html)

    def test_board_js_registered_and_contract(self):
        html = read("runtime/crates/host/web-dist/index.html")
        self.assertIn("/vendor/app-board.js", html, "app-board.js 必须被引入")
        js = read("runtime/crates/host/web-dist/vendor/app-board.js")
        # 约束布局：固定组序 + 优先级/时间排序，不提供拖拽
        self.assertIn('const BOARD_ORDER = ["planning", "doing", "verifying", "done", "blocked", "cancelled"]', js)
        self.assertIn("PRIO_RANK", js)
        self.assertNotIn("draggable", js, "看板不得引入自由拖拽（约束排布是前提）")
        # 只读任务 + 可写灵感（权限的界面表达）
        self.assertIn('op: "inspiration.add"', js)
        self.assertIn('op: "inspiration.set"', js)
        self.assertNotIn("task-upsert", js, "UI 不得直接写任务（任务归 agent）")
        # @引用以纯文本注入，不新增事件类型
        self.assertIn("function mentionRef", js)
        self.assertIn("`@${id} `", js)

    def test_core_single_session_keeps_compat_shims(self):
        core = read("runtime/crates/host/web-dist/vendor/app-core.js")
        self.assertIn('const SESSION_ID = "main"', core)
        # 旧调用点仍在 app-events.js 中使用 → 兼容层必须保留这些名字，否则运行期 ReferenceError
        events = read("runtime/crates/host/web-dist/vendor/app-events.js")
        for name in ("touchSession(session)", "autoName(session"):
            self.assertIn(name, events, f"app-events.js 仍调用 {name}")
        for name in ("function touchSession()", "function autoName()", "function renderSessions()"):
            self.assertIn(name, core, f"兼容层缺 {name}（否则发送路径 ReferenceError）")
        # 旧多会话 key 必须清理
        self.assertIn('localStorage.removeItem("ra.sessions#"', core)

    def test_style_has_board_sections(self):
        css = read("runtime/crates/host/web-dist/style.css")
        for marker in (".board-sec", ".tgroup", ".trow", ".tprio.p-P0", ".insp-add",
                       ".dplan .pdot.completed", ".tdetail"):
            self.assertIn(marker, css, f"style.css 缺 {marker}")


class BoardContractTest(unittest.TestCase):
    """CLI 侧数据契约（与 Rust board.rs 同源常量的可执行断言）。"""

    def test_constants_match_rust_side(self):
        py = read("scripts/board.py")
        rs = read("runtime/crates/host/src/web/api/board.rs")
        for status in ("planning", "doing", "verifying", "done", "blocked", "cancelled"):
            self.assertIn(f'"{status}"', py)
            self.assertIn(f'"{status}"', rs)
        for status in ("open", "adopted", "archived"):
            self.assertIn(f'"{status}"', py)
            self.assertIn(f'"{status}"', rs)
        for limit in ("MAX_TASKS = 200", "MAX_INSP = 500", "MAX_INSP_TEXT = 2000"):
            self.assertIn(limit, py)
        for limit in ("MAX_TASKS: usize = 200", "MAX_INSP: usize = 500", "MAX_INSP_TEXT: usize = 2000"):
            self.assertIn(limit, rs)
        # 归档键：两个写者（Python CLI 与 Rust host）都必须带出这个键，否则谁漏谁抹掉归档。
        self.assertIn("archived_tasks", py)
        self.assertIn("archived_tasks", rs)

    def _mk(self, ws: Path, title: str, status: str = "planning") -> str:
        pfile = ws / f"{title}.json"
        pfile.write_text(json.dumps({"title": title, "status": status}), encoding="utf-8")
        code, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
        self.assertEqual(code, 0, out)
        return out["id"]

    def test_archive_moves_finished_tasks_out_of_quota(self):
        """方案 A：done/cancelled 归档后退出热区，不占上限；数据仍在，digest/show/resolve 可查。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            a = self._mk(ws, "归档用例A", "done")
            self._mk(ws, "归档用例B", "done")
            self._mk(ws, "归档用例C", "doing")
            code, out = board_json("task-archive", a, ws=ws)
            self.assertEqual(code, 0, out)
            self.assertEqual(out["ids"], [a])
            code, out = board_json("stats", ws=ws)
            self.assertEqual(out["tasks"]["total"], 2)
            self.assertEqual(out["archived"], 1)
            code, out = board_json("list", ws=ws)
            self.assertNotIn(a, {t["id"] for t in out["tasks"]})
            for cmd in (("show", a), ("digest", "--status", "done"), ("resolve", f"@{a}")):
                code, out = board_json(*cmd, ws=ws)
                self.assertEqual(code, 0, (cmd, out))
            code, out = board_json("show", a, ws=ws)
            self.assertEqual(out["task"]["id"], a)
            code, out = board_json("resolve", f"@{a}", ws=ws)
            self.assertIn(a, {b["ref"] for b in out["refs"]})
            # 归档后新建 ID 不与归档 ID 撞号（候选集并入归档）
            new = self._mk(ws, "归档后新建")
            self.assertNotIn(new, {a})
            # 已归档 ID 的 upsert 不悄悄复活
            pfile = ws / "revive.json"
            pfile.write_text(json.dumps({"id": a, "title": "复活", "status": "doing"}), encoding="utf-8")
            code, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            self.assertEqual(code, 1)
            self.assertEqual(out["error"]["code"], "ARCHIVED")
            # 取回：挪回热区并重新占额度
            code, out = board_json("task-unarchive", a, ws=ws)
            self.assertEqual(code, 0, out)
            code, out = board_json("stats", ws=ws)
            self.assertEqual(out["tasks"]["total"], 4)
            self.assertEqual(out["archived"], 0)

    def test_archive_rejects_unfinished_task(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            tid = self._mk(ws, "未完结")
            code, out = board_json("task-archive", tid, ws=ws)
            self.assertEqual(code, 1)
            self.assertEqual(out["error"]["code"], "NOT_FINISHED")
            code, out = board_json("stats", ws=ws)
            self.assertEqual(out["tasks"]["total"], 1)
            self.assertEqual(out["archived"], 0)

    def test_archive_all_done(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            self._mk(ws, "批量A", "done")
            self._mk(ws, "批量B", "cancelled")
            self._mk(ws, "批量C", "doing")
            code, out = board_json("task-archive", "--all-done", ws=ws)
            self.assertEqual(code, 0, out)
            self.assertEqual(out["archived"], 2)
            code, out = board_json("stats", ws=ws)
            self.assertEqual(out["tasks"]["total"], 1)
            self.assertEqual(out["archived"], 2)

    def test_workspace_relative_board_path(self):
        """无 RSI_HOME 时看板落在工作区（单窗口/独立检出的默认形态）。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            code, out = board_json("stats", ws=ws)
            self.assertEqual(code, 0, out)
            self.assertEqual(Path(out["path"]), ws / ".rsi" / "board.json",
                             "无 RSI_HOME 时看板必须落在工作区内的 .rsi/board.json")

    def test_board_follows_code_root_not_workspace(self):
        """I-20261108-14：多窗口必须共用一块板。

        v10 只修了「能力在哪」（子窗口找得到 board.py），数据仍绑 WORKSPACE_ROOT，
        于是每个窗口各有一块板：主窗口 22 条、子窗口 0 条，两边的板永不相见。
        用户实测「新窗口里任务在跑、左侧看板没变化」。

        本测试钉死判据：`RSI_HOME` 在场时，**无论 WORKSPACE_ROOT 指向哪个项目**，
        看板都落在代码根——否则主窗口与子窗口就是两本账。
        """
        with tempfile.TemporaryDirectory() as code_root, \
             tempfile.TemporaryDirectory() as proj_a, \
             tempfile.TemporaryDirectory() as proj_b:
            env = dict(os.environ)
            env["RSI_HOME"] = code_root
            env.pop("RSI_BOARD_PATH", None)
            paths = []
            for proj in (proj_a, proj_b):
                env["WORKSPACE_ROOT"] = proj
                r = subprocess.run(
                    [sys.executable, str(BOARD_PY), "stats"],
                    capture_output=True, text=True, encoding="utf-8", env=env,
                )
                self.assertEqual(r.returncode, 0, r.stderr[:300])
                paths.append(Path(json.loads(r.stdout)["path"]))
            self.assertEqual(paths[0], paths[1],
                             f"两个工作区解析出两块板: {paths}")
            self.assertEqual(paths[0], Path(code_root) / ".rsi" / "board.json",
                             "看板必须锚在 RSI_HOME（代码根）")
            self.assertFalse((Path(proj_a) / ".rsi" / "board.json").exists(),
                             "工作区里不该再长出私有的板")

    def test_profile_shares_board_data_root(self):
        """画像与看板必须同一根：否则出现「看板在代码根、画像在项目目录」的分裂。"""
        with tempfile.TemporaryDirectory() as code_root, \
             tempfile.TemporaryDirectory() as proj:
            env = {**os.environ, "RSI_HOME": code_root, "WORKSPACE_ROOT": proj}
            env.pop("RSI_BOARD_PATH", None)
            env.pop("RSI_PROFILE_PATH", None)
            b = subprocess.run(
                [sys.executable, str(ROOT / "scripts" / "board.py"), "stats"],
                capture_output=True, text=True, encoding="utf-8", env=env,
            )
            p = subprocess.run(
                [sys.executable, str(ROOT / "scripts" / "profile.py"), "brief"],
                capture_output=True, text=True, encoding="utf-8", env=env,
            )
            board_p = Path(json.loads(b.stdout)["path"])
            # profile brief 不开 --json，改从源码层验证同一 data_root 判据
            prof_src = read("scripts/profile.py")
            self.assertIn("def data_root()", prof_src)
            self.assertIn("for key in (\"RSI_HOME\", \"WORKSPACE_ROOT\")", prof_src)
            self.assertEqual(board_p.parent.parent, Path(code_root),
                             "看板根应等于代码根")
            self.assertEqual(p.returncode, 0, p.stderr[:300])

    def test_task_lifecycle_and_progress(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            plan = {"title": "左栏改看板", "goal": "UI 不分会话", "priority": "P1",
                    "plan": [{"step": "契约"}, {"step": "Rust"}, {"step": "前端"}],
                    "resourcing": {"model": "current", "effort": "large",
                                   "skills": ["project-dev"], "tools": ["bash"]},
                    "acceptance": ["GET /api/board 可用", "左栏无会话列表"]}
            pfile = ws / "plan.json"
            pfile.write_text(json.dumps(plan, ensure_ascii=False), encoding="utf-8")
            code, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            self.assertEqual(code, 0, out)
            tid = out["id"]
            self.assertRegex(tid, r"^T-\d{8}-\d{2}$")
            self.assertTrue(out["created"])

            # 进度：3/5 且从 planning 自动转 doing
            code, out = board_json("task-progress", tid, "1/3", "--note", "契约已定", ws=ws)
            self.assertEqual(code, 0, out)
            self.assertEqual(out["progress"], {"done": 1, "total": 3, "note": "契约已定"})
            self.assertEqual(out["status"], "doing", "有进展应自动离开始计划态")

            # 状态迁移 + 人财物读回
            code, out = board_json("task-status", tid, "verifying", ws=ws)
            self.assertEqual(code, 0, out)
            code, out = board_json("show", tid, ws=ws)
            self.assertEqual(code, 0, out)
            t = out["task"]
            self.assertEqual(t["status"], "verifying")
            self.assertEqual(t["resourcing"]["skills"], ["project-dev"])
            self.assertEqual(t["resourcing"]["effort"], "large")
            self.assertEqual(len(t["acceptance"]), 2)
            self.assertEqual(len(t["plan"]), 3)

    def test_status_enum_is_closed(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            pfile = ws / "p.json"
            pfile.write_text(json.dumps({"title": "x"}), encoding="utf-8")
            _, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            tid = out["id"]
            code, out = board_json("task-status", tid, "weird", ws=ws)
            self.assertEqual(code, 1, "非法状态必须失败")
            self.assertEqual(out["error"]["code"], "BAD_ARG")
            self.assertEqual(out["error"]["field"], "status")
            # 文件未被改写
            code, out = board_json("show", tid, ws=ws)
            self.assertEqual(out["task"]["status"], "planning")

    def test_acceptance_gate_warns_but_does_not_block(self):
        """验收闸是提示级：硬闸会逼模型为「改个错别字」编造验收条目。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            pfile = ws / "p.json"
            pfile.write_text(json.dumps({"title": "无验收的任务"}), encoding="utf-8")
            _, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            tid = out["id"]
            code, out = board_json("task-status", tid, "done", ws=ws)
            self.assertEqual(code, 0, "空验收不得阻断状态迁移")
            self.assertIn("warning", out)
            self.assertIn("acceptance", out["warning"])

    def test_overlong_and_blank_rejected(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            pfile = ws / "p.json"
            pfile.write_text(json.dumps({"title": "  "}), encoding="utf-8")
            code, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            self.assertEqual(code, 1)
            self.assertEqual(out["error"]["field"], "title")
            # G 轮：灵感写命令已移除——「记一条超长灵感被拒」不再是本层契约，
            # 改为断言 agent 侧根本没有这条通道（见 InspirationSovereigntyTest）。

    def test_inspiration_adopt_links_both_ways(self):
        """灵感被任务采纳：关联记在**任务一侧**（G 轮后 agent 不改灵感对象）。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            iid = seed_inspiration(ws, "左栏不该是会话列表", tags=["ui", "idea"])
            self.assertRegex(iid, r"^I-\d{8}-\d{2}$")
            pfile = ws / "p.json"
            pfile.write_text(json.dumps({"title": "看板改造", "inspirations": [iid]}), encoding="utf-8")
            _, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            tid = out["id"]
            _, task = board_json("show", tid, ws=ws)
            self.assertEqual(task["task"]["inspirations"], [iid])
            # 灵感本身一字未动：status 仍是 open，tasks 仍为空——agent 没碰它。
            _, insp = board_json("show", iid, ws=ws)
            self.assertEqual(insp["inspiration"]["status"], "open")
            self.assertEqual(insp["inspiration"]["tasks"], [])

    def test_corrupt_board_is_not_silently_zeroed(self):
        """坏 JSON → 按空板返回 + corrupt 标记，原文件一字不动。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            bad = ws / ".rsi" / "board.json"
            bad.parent.mkdir(parents=True)
            bad.write_text("{oops", encoding="utf-8")
            code, out = board_json("list", ws=ws)
            self.assertEqual(code, 0)
            self.assertTrue(out.get("corrupt"), "坏文件必须显式上报 corrupt")
            self.assertEqual(bad.read_text(encoding="utf-8"), "{oops", "坏文件不得被覆盖")

    def test_cli_and_ui_merge_by_id_not_whole_table(self):
        """两侧都「读-改-写 + 按 id 合并」：先后写不同对象，两者都要在。"""
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            iid = seed_inspiration(ws, "先记一条灵感")
            pfile = ws / "p.json"
            pfile.write_text(json.dumps({"title": "后建的任务"}), encoding="utf-8")
            _, out = board_json("task-upsert", "--file", str(pfile), ws=ws)
            tid = out["id"]
            data = json.loads((ws / ".rsi" / "board.json").read_text(encoding="utf-8"))
            self.assertEqual([i["id"] for i in data["inspirations"]], [iid], "CLI 写任务不得吞掉灵感")
            self.assertEqual([t["id"] for t in data["tasks"]], [tid])
            # Rust 侧同款：模拟「读现有板 + 只追加灵感」后写回
            board = data
            board["inspirations"] = [{
                "id": "I-20990101-01", "text": "UI 侧新增", "tags": [], "status": "open",
                "tasks": [], "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            }] + board["inspirations"]
            (ws / ".rsi" / "board.json").write_text(json.dumps(board, ensure_ascii=False), encoding="utf-8")
            code, out = board_json("list", ws=ws)
            self.assertEqual(code, 0)
            self.assertEqual(len(out["tasks"]), 1, "UI 写灵感不得吞掉任务")
            self.assertEqual(len(json.loads((ws / ".rsi" / "board.json").read_text(encoding="utf-8"))["inspirations"]), 2)

    def test_refresh_fills_missing_fields_without_deleting(self):
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            p = ws / ".rsi" / "board.json"
            p.parent.mkdir(parents=True)
            p.write_text(json.dumps({"tasks": [{"id": "T-20260101-01"}], "inspirations": []}), encoding="utf-8")
            code, out = board_json("stats", ws=ws)
            self.assertEqual(code, 0, out)
            self.assertEqual(out["tasks"]["total"], 1)
            code, out = board_json("refresh", ws=ws)
            self.assertEqual(code, 0, out)
            self.assertGreater(out["fixed"], 0)
            data = json.loads(p.read_text(encoding="utf-8"))
            self.assertEqual(len(data["tasks"]), 1, "refresh 不得删条目")
            t = data["tasks"][0]
            for key in ("status", "priority", "plan", "acceptance", "resourcing", "progress"):
                self.assertIn(key, t, f"refresh 应补齐 {key}")


class PromptSectionTest(unittest.TestCase):
    """agent 侧：看板纪律必须进提示词，且通道写死 CLI（不依赖技能工具启用）。"""

    def test_skills_rs_has_task_board_section(self):
        rs = read("runtime/crates/agent-loop/src/skills.rs")
        self.assertIn("fn task_board_section", rs)
        self.assertIn("fn user_wants_task_plan", rs)
        self.assertIn("scripts/board.py", rs, "提示词必须点明 CLI 通道")
        # 人财物四问 + 验收标准
        for marker in ("resourcing.skills", "resourcing.model", "resourcing.tools", "acceptance"):
            self.assertIn(marker, rs, f"任务看板段缺 {marker}")
        # 按需注入：brief 与 full 两档
        self.assertIn("if !full {", rs)
        # 通道写死理由必须写在注释里（防后人「优化」成技能工具）
        self.assertIn("未启用", rs)

    def test_chat_passes_want_task_plan(self):
        chat = read("runtime/crates/agent-loop/src/chat.rs")
        self.assertIn("Self::user_wants_task_plan(&req.user_text)", chat)
        self.assertIn("want_task_plan).await", chat)

    def test_board_injection_requires_cli_presence(self):
        """CLI 能力锚定**代码根**，与工作区无关；没有 CLI 仍不注入。

        v10 语义变更：旧断言要求 `skills.rs` 里出现 `is_file()`——那条规则本来就是 bug：
        它把「这套工具带不带看板」挂在 `WORKSPACE_ROOT` 上，用户一开「新窗口」绑到自己的
        项目，看板段就整段消失，子窗口的看板永远收不到任务。
        现在门控收敛到 `board_ctx::has_board_cli` → `config::rsi_home`（代码根），
        所以这里断言的是**结构**（谁负责判定）+ **行为**（无 CLI 时返回空）。
        """
        bc = read("runtime/crates/agent-loop/src/board_ctx.rs")
        # 判定只在 board_ctx 一处，且锚定 rsi_home（代码根）而非 WORKSPACE_ROOT
        self.assertIn("pub(super) fn board_cli_path() -> Option<PathBuf>", bc)
        self.assertIn("super::config::rsi_home()", bc)
        self.assertIn('join("scripts").join("board.py")', bc)
        # skills.rs 只消费判定结果，不再自己探测工作区
        rs = read("runtime/crates/agent-loop/src/skills.rs")
        seg = rs.split("fn task_board_section_body")[1][:800]
        self.assertIn("super::board_ctx::has_board_cli()", seg)
        self.assertIn("return String::new()", seg)
        self.assertNotIn('join("scripts").join("board.py")', seg,
                         "skills.rs 不得再自行探测工作区 scripts/board.py（那正是 v10 修的 bug）")


class FrozenSurfaceTest(unittest.TestCase):
    """本轮不碰的面：SSE 事件类型集合、rollback 语义、memory 视图。"""

    def test_sse_event_types_unchanged(self):
        rs = read("runtime/crates/host/src/web/gateway.rs")
        # 看板不得引入 SSE 事件类型（轮询是刻意的选择）
        for banned in ('"board"', '"task"'):
            self.assertNotIn(f'"type": {banned}', rs)

    def test_no_new_dependency(self):
        py = read("scripts/board.py")
        for banned in ("import requests", "import httpx", "import pytz", "import dateutil"):
            self.assertNotIn(banned, py, "board.py 只用标准库")
        # Rust 侧：不新增 crate 依赖（看板自带 civil_from_unix，不引入 chrono）
        manifest = read("runtime/crates/host/Cargo.toml")
        for banned in ("chrono", "time ="):
            self.assertNotIn(banned, manifest, "host 侧不得新增时间库依赖")


class ChildWindowBoardTest(unittest.TestCase):
    """子窗口（新窗口绑别的项目）必须与主窗口共用同一块看板。

    这一组是 I-20261108-14 的回归壁：上一轮（v10）只修了「能力在哪」，
    `instances.rs` 里那句「显式给代码根」实际传的是 `workspace_dir()`——而它返回
    **`runtime/`**（`crates/host` 上溯两级），那里没有 `scripts/`。子实例于是
    探测不到 CLI，提示词里看板段整段消失；同时数据仍绑 WORKSPACE_ROOT，主窗口
    22 条、子窗口 0 条。两个缺陷叠加，用户看到的就是「新窗口里任务在跑、
    左侧看板没有任何变化」。

    源码断言只钉「谁负责取值」，行为断言（test_board_follows_code_root_not_workspace）
    钉真实结果——两者缺一个，就还能用另一种写法把 bug 放回来。
    """

    def test_instances_uses_real_code_root(self):
        rs = read("runtime/crates/host/src/instances.rs")
        self.assertIn('.env("RSI_HOME", crate::config::rsi_home())', rs,
                      "子实例的 RSI_HOME 必须是真代码根，不能是 workspace_dir()（=runtime/）")
        self.assertNotIn('.env("RSI_HOME", crate::config::workspace_dir())', rs,
                         "workspace_dir() 返回 runtime/，其间没有 scripts/board.py")

    def test_host_has_rsi_home_helper(self):
        cfg = read("runtime/crates/host/src/config.rs")
        self.assertIn("pub fn rsi_home()", cfg)
        # 三项探测：显式 env → 含 CLI 的工作区祖先 → exe/cwd 祖先
        seg = cfg.split("pub fn rsi_home()")[1][:2000]
        self.assertIn('var_os("RSI_HOME")', seg)
        self.assertIn('var_os("WORKSPACE_ROOT")', seg)
        self.assertIn('join("board.py")', seg)

    def test_rust_board_and_profile_share_data_root(self):
        """Rust 侧两条写通道必须同一根，且都以 RSI_HOME 优先。"""
        rs = read("runtime/crates/host/src/web/api/board.rs")
        self.assertIn("pub(super) fn data_root()", rs)
        seg = rs.split("pub(super) fn data_root()")[1][:900]
        self.assertIn('"RSI_HOME"', seg)
        self.assertIn('"WORKSPACE_ROOT"', seg)
        prof = read("runtime/crates/host/src/web/api/profile.rs")
        self.assertIn("super::board::data_root()", prof,
                      "画像必须复用 board 的根，不能自己再判一次")

    def test_python_data_root_matches_rust_order(self):
        """跨语言同源：判据顺序写反了就会写两份文件（最难查的一种不一致）。"""
        for rel, name in (("scripts/board.py", ".rsi/board.json"),
                          ("scripts/profile.py", ".rsi/profile.json")):
            src = read(rel)
            self.assertIn("def data_root()", src, f"{rel} 缺 data_root")
            seg = src.split("def data_root()")[1][:800]
            order = [seg.find('"RSI_HOME"'), seg.find('"WORKSPACE_ROOT"')]
            self.assertTrue(order[0] != -1 and order[1] != -1, f"{rel} 两个 env 都要有")
            self.assertLess(order[0], order[1], f"{rel}: RSI_HOME 必须优先于 WORKSPACE_ROOT")

    def test_bug3_stale_annotation_is_read_only(self):
        """BUG-3：doing 任务超阈值只标注 stale=True，不改 status、不写板。"""
        import importlib.util
        from datetime import datetime as DT, timedelta as TD, timezone as TZ
        spec = importlib.util.spec_from_file_location("board_bug3", BOARD_PY)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        old = (DT.now(TZ.utc) - TD(minutes=30)).strftime("%Y-%m-%dT%H:%M:%SZ")
        fresh = mod.now_iso()
        self.assertTrue(mod.task_is_stale({"status": "doing", "updated_at": old}))
        self.assertFalse(mod.task_is_stale({"status": "doing", "updated_at": fresh}))
        self.assertFalse(mod.task_is_stale({"status": "done", "updated_at": old}))
        self.assertFalse(mod.task_is_stale({"status": "doing", "updated_at": ""}))
        self.assertEqual(mod.stale_minutes(), 20)


if __name__ == "__main__":
    unittest.main()
