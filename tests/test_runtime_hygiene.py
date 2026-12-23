"""运行时卫生与权限/缓存契约用例（0.3.3）。

覆盖：
- board.py 归档轮转：archived_tasks 超 BOARD_ARCHIVE_KEEP 的最旧条目落 board-archive.jsonl；
- tools.permissions 声明式规则表：write_allow/deny、bash_allow/deny、AGENT_PERMISSIONS
  仅追加拒绝、非法 JSON fail-closed、与 files._guard_write 集成；
- anthropic provider prompt caching：显式 cache_control 断点 + LLM_PROMPT_CACHE=off 关闭；
- 离线归档脚本与 events 轮转代码存在性（结构契约）。
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

RSI_ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = RSI_ROOT / "scripts"
PLUGIN_TOOLS = RSI_ROOT / "runtime" / "plugins" / "tools"
LLM_PROVIDERS = RSI_ROOT / "runtime" / "plugins" / "llm_adapter"

sys.path.insert(0, str(SCRIPTS))
sys.path.insert(0, str(PLUGIN_TOOLS))
sys.path.insert(0, str(LLM_PROVIDERS))

import board  # noqa: E402
import tools.files as files_mod  # noqa: E402
import tools.permissions as perms  # noqa: E402
from tools import ToolError  # noqa: E402


class BoardArchiveRotationTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_trim_archive_moves_oldest_to_jsonl(self) -> None:
        env = {
            "RSI_HOME": str(self.root),
            "WORKSPACE_ROOT": str(self.root),
            "BOARD_ARCHIVE_KEEP": "3",
        }
        with patch.dict(os.environ, env, clear=False):
            b = board.empty_board()
            b["tasks"] = [{"id": "T-20260102-01", "status": "doing"}]
            b["archived_tasks"] = [
                {"id": f"T-20260101-{i:02d}", "status": "done"} for i in range(1, 6)
            ]
            board.save(b)
            saved = json.loads(board.board_path().read_text(encoding="utf-8"))
            self.assertEqual([t["id"] for t in saved["archived_tasks"]],
                             ["T-20260101-03", "T-20260101-04", "T-20260101-05"],
                             "保留最近 3 条，最旧 2 条移出")
            arch_file = board.board_path().parent / "board-archive.jsonl"
            lines = [json.loads(l) for l in arch_file.read_text(encoding="utf-8").splitlines() if l]
            self.assertEqual([t["id"] for t in lines], ["T-20260101-01", "T-20260101-02"])

    def test_keep_zero_disables_rotation(self) -> None:
        env = {
            "RSI_HOME": str(self.root),
            "WORKSPACE_ROOT": str(self.root),
            "BOARD_ARCHIVE_KEEP": "0",
        }
        with patch.dict(os.environ, env, clear=False):
            b = board.empty_board()
            b["archived_tasks"] = [{"id": f"T-20260101-{i:02d}"} for i in range(1, 5)]
            board.save(b)
            saved = json.loads(board.board_path().read_text(encoding="utf-8"))
            self.assertEqual(len(saved["archived_tasks"]), 4, "0=不轮转")


class PermissionsRulesTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.base_env = {
            "WORKSPACE_ROOT": str(self.root),
            "CONFIG_FILE": str(self.root / "no-such-config.json"),
            "TOOL_PERMISSIONS": "",
            "AGENT_PERMISSIONS": "",
        }

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _env(self, **extra):
        env = dict(self.base_env)
        env.update(extra)
        return patch.dict(os.environ, env, clear=False)

    def test_default_allows_all(self) -> None:
        with self._env():
            perms.check_write("outputs/a.txt")
            perms.check_bash("git status")

    def test_write_allow_restricts_and_deny_wins(self) -> None:
        rules = json.dumps({"write_allow": ["outputs/**"], "write_deny": ["**/*.key"]})
        with self._env(TOOL_PERMISSIONS=rules):
            perms.check_write("outputs/report.md")
            with self.assertRaises(ToolError) as c1:
                perms.check_write("src/main.rs")
            self.assertEqual(c1.exception.code, "PERMISSION_DENIED")
            with self.assertRaises(ToolError) as c2:
                perms.check_write("outputs/secret.key")
            self.assertEqual(c2.exception.code, "PERMISSION_DENIED")

    def test_bash_allow_and_deny(self) -> None:
        rules = json.dumps({"bash_allow": ["^python ", "^git status"], "bash_deny": ["rm -rf"]})
        with self._env(TOOL_PERMISSIONS=rules):
            perms.check_bash("python scripts/board.py stats")
            perms.check_bash("git status")
            with self.assertRaises(ToolError):
                perms.check_bash("python x.py && rm -rf /tmp/x")
            with self.assertRaises(ToolError):
                perms.check_bash("curl http://example.com")

    def test_agent_permissions_only_appends_denies(self) -> None:
        narrow = json.dumps({"write_allow": ["*"], "write_deny": ["**/*.bak"], "bash_deny": ["drop table"]})
        with self._env(AGENT_PERMISSIONS=narrow):
            perms.check_write("src/anything.rs")  # write_allow 被忽略（只接受 deny）
            with self.assertRaises(ToolError):
                perms.check_write("src/old.bak")
            with self.assertRaises(ToolError):
                perms.check_bash("psql -c 'DROP TABLE users'")

    def test_invalid_json_fails_closed(self) -> None:
        with self._env(TOOL_PERMISSIONS="{not-json"):
            with self.assertRaises(ToolError) as ctx:
                perms.check_write("outputs/a.txt")
            self.assertEqual(ctx.exception.code, "PERMISSION_CONFIG_ERROR")

    def test_files_guard_write_applies_rules(self) -> None:
        (self.root / "outputs").mkdir(parents=True, exist_ok=True)
        rules = json.dumps({"write_deny": ["outputs/*.log"]})
        with self._env(TOOL_PERMISSIONS=rules):
            ok = files_mod._guard_write(files_mod._guard("outputs/a.txt"), "outputs/a.txt")
            self.assertTrue(str(ok).endswith("a.txt"))
            with self.assertRaises(ToolError) as ctx:
                files_mod._guard_write(files_mod._guard("outputs/a.log"), "outputs/a.log")
            self.assertEqual(ctx.exception.code, "PERMISSION_DENIED")


class AnthropicPromptCacheTest(unittest.TestCase):
    def _call(self, env_extra: dict):
        from providers import anthropic

        captured: dict = {}

        class FakeResp:
            status_code = 200
            text = ""

            def json(self):
                return {"content": [{"type": "text", "text": "ok"}], "model": "m", "stop_reason": "end_turn"}

        def fake_post(url, json=None, headers=None, timeout=None):
            captured["body"] = json
            return FakeResp()

        payload = {
            "messages": [
                {"role": "system", "content": "SYS"},
                {"role": "user", "content": "hi"},
            ]
        }
        env = {"ANTHROPIC_API_KEY": "test-key", "LLM_PROMPT_CACHE": "1"}
        env.update(env_extra)
        with patch.dict(os.environ, env, clear=False), patch("httpx.post", fake_post):
            out = anthropic.chat(payload)
        return out, captured["body"]

    def test_system_and_last_message_get_cache_control(self) -> None:
        out, body = self._call({})
        self.assertTrue(out.get("ok"))
        sys_blocks = body["system"]
        self.assertIsInstance(sys_blocks, list)
        self.assertEqual(sys_blocks[0]["cache_control"], {"type": "ephemeral"})
        last = body["messages"][-1]
        self.assertIsInstance(last["content"], list)
        self.assertEqual(last["content"][-1]["cache_control"], {"type": "ephemeral"})
        self.assertEqual(last["content"][-1]["text"], "hi")

    def test_env_off_disables_cache_control(self) -> None:
        _, body = self._call({"LLM_PROMPT_CACHE": "off"})
        self.assertIsInstance(body["system"], str)
        self.assertEqual(body["messages"][-1]["content"], "hi")


class HygieneArtifactsTest(unittest.TestCase):
    def test_events_rotation_and_archive_script_exist(self) -> None:
        ts = (RSI_ROOT / "runtime" / "plugins" / "memory" / "memory_plugin.ts").read_text(encoding="utf-8")
        self.assertIn("rotateEventsIfNeeded", ts)
        self.assertIn("EVENT_ROTATE_BYTES", ts)
        script = SCRIPTS / "archive_traces.py"
        self.assertTrue(script.is_file(), "离线 trace 归档脚本应存在")
        compile(script.read_text(encoding="utf-8"), str(script), "exec")


if __name__ == "__main__":
    unittest.main()
