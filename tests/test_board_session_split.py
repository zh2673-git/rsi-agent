# -*- coding: utf-8 -*-
"""P1-B④：任务看板把单 `session` 拆成两路会话（origin_session / dispatch_session）。

钉两件事：
  1. **写入**：`task-upsert` 写两个新字段，旧 `session` 作兼容别名保留；只给旧键的老调用方
     仍能把值落到 `origin_session`（读侧回落，不是「写丢了」）。
  2. **回填**：`backfill-sessions` 幂等——第一次把旧账的 `session` 抄进 `origin_session`、
     `dispatch_session` 只在 `.rsi/dispatch-deliveries.jsonl` 能**唯一**推出时才填；
     第二次跑 `changed == 0` 且文件一个字节都不变（含不删旧 `session`）。
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BOARD_PY = ROOT / "scripts" / "board.py"


def run_board(ws: Path, *args: str, session: str = "") -> tuple[int, dict]:
    """在指定工作区跑 board.py，返回 (exit_code, 解析后的输出)。"""
    env = dict(os.environ)
    env["WORKSPACE_ROOT"] = str(ws)
    # 账本根：RSI_HOME 优先于 WORKSPACE_ROOT（data_root()），不清掉就会写进真账
    env.pop("RSI_HOME", None)
    env.pop("RSI_BOARD_PATH", None)
    if session:
        env["RSI_SESSION"] = session
    else:
        env.pop("RSI_SESSION", None)
    r = subprocess.run([sys.executable, str(BOARD_PY), *args],
                       capture_output=True, text=True, encoding="utf-8", env=env)
    try:
        return r.returncode, json.loads(r.stdout)
    except ValueError:
        raise AssertionError(f"board.py 输出不是 JSON: stdout={r.stdout!r} stderr={r.stderr!r}")


def board_file(ws: Path) -> Path:
    return ws / ".rsi" / "board.json"


class SessionSplitWriteTest(unittest.TestCase):
    """写入面：两字段落盘 + 旧键兼容。"""

    def test_upsert_writes_both_sessions_and_keeps_legacy_alias(self) -> None:
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            plan = w / "plan.json"
            plan.write_text(json.dumps({
                "title": "拆会话字段", "status": "planning", "priority": "P1",
                "acceptance": ["两字段都在"],
                "origin_session": "main",
                "dispatch_session": "to-rsi-agent-b4",
            }, ensure_ascii=False), encoding="utf-8")
            code, out = run_board(w, "task-upsert", "--file", str(plan))
            self.assertEqual(code, 0, out)
            tid = out["id"]
            code, shown = run_board(w, "show", tid)
            self.assertEqual(code, 0, shown)
            t = shown["task"]
            self.assertEqual(t["origin_session"], "main")
            self.assertEqual(t["dispatch_session"], "to-rsi-agent-b4")
            # 旧键仍是兼容别名：不删、可读，值跟 origin_session 一致
            self.assertEqual(t["session"], "main")

    def test_legacy_session_key_still_lands_in_origin_session(self) -> None:
        """老调用方只写 `session`：值必须落到 origin_session（不是被默默丢掉）。"""
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            plan = w / "plan.json"
            plan.write_text(json.dumps({
                "title": "老调用方", "session": "to-rsi-agent-9",
            }, ensure_ascii=False), encoding="utf-8")
            code, out = run_board(w, "task-upsert", "--file", str(plan))
            self.assertEqual(code, 0, out)
            code, shown = run_board(w, "show", out["id"])
            self.assertEqual(shown["task"]["origin_session"], "to-rsi-agent-9")
            # 没派发过 → dispatch_session 空串，不猜
            self.assertEqual(shown["task"]["dispatch_session"], "")

    def test_new_task_defaults_to_current_session_and_empty_dispatch(self) -> None:
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            plan = w / "plan.json"
            plan.write_text(json.dumps({"title": "缺省会话"}, ensure_ascii=False), encoding="utf-8")
            code, out = run_board(w, "task-upsert", "--file", str(plan), session="main#sub-3")
            self.assertEqual(code, 0, out)
            code, shown = run_board(w, "show", out["id"])
            self.assertEqual(shown["task"]["origin_session"], "main",
                             "子代理会话必须归到父会话")
            self.assertEqual(shown["task"]["dispatch_session"], "")


class SessionBackfillTest(unittest.TestCase):
    """回填面：幂等 + 只补两字段 + 不删旧键。"""

    LEGACY = {
        "version": 1,
        "updated_at": "2026-12-01T00:00:00Z",
        "tasks": [
            {"id": "T-20261201-01", "title": "旧账甲", "status": "doing", "priority": "P1",
             "session": "to-rsi-agent-7", "plan": [{"step": "a", "status": "pending", "owner": "self"}]},
            {"id": "T-20261201-02", "title": "旧账乙", "status": "done", "priority": "P2",
             "session": "main"},
        ],
        "archived_tasks": [
            {"id": "T-20261101-01", "title": "归档的旧账", "status": "done", "session": "main"},
        ],
        "inspirations": [],
    }

    def _write_legacy(self, w: Path, deliveries: list[dict] | None = None) -> None:
        p = board_file(w)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps(self.LEGACY, ensure_ascii=False), encoding="utf-8")
        if deliveries is not None:
            (p.parent / "dispatch-deliveries.jsonl").write_text(
                "\n".join(json.dumps(d, ensure_ascii=False) for d in deliveries) + "\n",
                encoding="utf-8",
            )

    def test_backfill_is_idempotent_and_keeps_legacy_session(self) -> None:
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            self._write_legacy(w)
            code, out = run_board(w, "backfill-sessions")
            self.assertEqual(code, 0, out)
            self.assertTrue(out["written"])
            self.assertEqual(out["changed"], 3, "热区 2 + 归档 1 都要回填")
            self.assertTrue(Path(out["backup"]).is_file(), "改前必须留整份备份")

            data = json.loads(board_file(w).read_text(encoding="utf-8"))
            by_id = {t["id"]: t for t in data["tasks"] + data["archived_tasks"]}
            self.assertEqual(by_id["T-20261201-01"]["origin_session"], "to-rsi-agent-7")
            self.assertEqual(by_id["T-20261201-02"]["origin_session"], "main")
            self.assertEqual(by_id["T-20261101-01"]["origin_session"], "main")
            for t in by_id.values():
                self.assertEqual(t["dispatch_session"], "", "无派发记录 → 留空，不猜")
                self.assertIn("session", t, "旧 session 键不得删除（旧前端还在读）")
            # 只补两字段：status/plan 一个都不能动
            self.assertEqual(by_id["T-20261201-01"]["status"], "doing")
            self.assertEqual(by_id["T-20261201-01"]["plan"][0]["owner"], "self")

            before = board_file(w).read_bytes()
            code, out2 = run_board(w, "backfill-sessions")
            self.assertEqual(code, 0, out2)
            self.assertEqual(out2["changed"], 0, "第二次必须无变更（幂等）")
            self.assertFalse(out2["written"])
            self.assertEqual(board_file(w).read_bytes(), before, "幂等：文件一个字节都不该变")

    def test_dispatch_session_only_filled_when_unambiguous(self) -> None:
        """同一条任务派过多个会话 → 留空（猜一个只会让前端 tab 打开错会话）。"""
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            self._write_legacy(w, deliveries=[
                {"task_id": "T-20261201-01", "session_id": "to-a", "origin_session": "main"},
                {"task_id": "T-20261201-01", "session_id": "to-b", "origin_session": "main"},
                {"task_id": "T-20261201-02", "session_id": "to-c", "origin_session": "main"},
                {"task_id": "T-20261201-02", "session_id": "to-c", "origin_session": "main"},
            ])
            code, out = run_board(w, "backfill-sessions")
            self.assertEqual(code, 0, out)
            self.assertEqual(out["dispatch_filled"], ["T-20261201-02"])
            data = json.loads(board_file(w).read_text(encoding="utf-8"))
            by_id = {t["id"]: t for t in data["tasks"]}
            self.assertEqual(by_id["T-20261201-01"]["dispatch_session"], "")
            self.assertEqual(by_id["T-20261201-02"]["dispatch_session"], "to-c")

    def test_dry_run_writes_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as ws:
            w = Path(ws)
            self._write_legacy(w)
            before = board_file(w).read_bytes()
            code, out = run_board(w, "backfill-sessions", "--dry-run")
            self.assertEqual(code, 0, out)
            self.assertEqual(out["changed"], 3)
            self.assertFalse(out["written"])
            self.assertEqual(board_file(w).read_bytes(), before)
            self.assertEqual(list(board_file(w).parent.glob("board.json.bak-*")), [],
                             "dry-run 不该留备份")


if __name__ == "__main__":
    unittest.main()
