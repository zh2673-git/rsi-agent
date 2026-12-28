"""tools.extra_dirs（WORKSPACE_EXTRA_DIRS 受控跨目录授权）契约测试。

验证：
- 关闭自动放行（WORKSPACE_AUTO_GRANT=0）时仍只允许主工作区+白名单；默认开启自动放行见 AutoGrantDefaultTest；
- 授权后 read_file / write_file / edit_file / list_dir / grep 直接处理额外根内绝对路径；
- ../ 逃逸只有落在已授权额外根内才放行；符号链接指向未授权目录仍拒绝；
- 授权目录内 .git 写入仍拒绝（GIT_PROTECTED）；
- tools_plugin._configure 支持只改 extra_dirs 不动白名单、校验目录存在、空数组清空热生效。
"""
from __future__ import annotations

import importlib.util
import json
import os
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import patch

RSI_ROOT = Path(__file__).resolve().parents[1]
PLUGIN_TOOLS = RSI_ROOT / "runtime" / "plugins" / "tools"
sys.path.insert(0, str(PLUGIN_TOOLS))

import tools.files as files_mod  # noqa: E402
import tools.grep as grep_mod  # noqa: E402
from tools import ToolError  # noqa: E402


def _load_tools_plugin():
    for name in ("agent_kernel", "agent_kernel.guest"):
        if name not in sys.modules:
            m = types.ModuleType(name)
            sys.modules[name] = m
    sys.modules["agent_kernel.guest"].serve = lambda *a, **kw: None
    sys.modules["agent_kernel"].guest = sys.modules["agent_kernel.guest"]
    spec = importlib.util.spec_from_file_location("rsi_test_tools_plugin", PLUGIN_TOOLS / "tools_plugin.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class ExtraDirsGuardTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        base = Path(self.tmp.name)
        self.ws = base / "ws"
        self.ext = base / "external"
        self.other = base / "other"
        self.ws.mkdir()
        self.ext.mkdir()
        self.other.mkdir()
        (self.ext / "hello.txt").write_text("alpha beta\nhello world\n", encoding="utf-8")
        self._env_patch = patch.dict(os.environ, {
            "WORKSPACE_ROOT": str(self.ws),
            "WORKSPACE_EXTRA_DIRS": json.dumps([str(self.ext)]),
            # 默认已开启自动放行；本组测试锁定「严格白名单模式」的边界语义，显式关闭自动放行。
            "WORKSPACE_AUTO_GRANT": "0",
            "CONFIG_FILE": str(self.ws / "config.json"),
        })
        self._env_patch.start()

    def tearDown(self) -> None:
        self._env_patch.stop()
        self.tmp.cleanup()

    def test_authorized_absolute_paths_work_without_bash(self) -> None:
        out = files_mod.TOOLS["read_file"]["run"]({"path": str(self.ext / "hello.txt")})
        self.assertIn("alpha beta", out)

        w = files_mod.TOOLS["write_file"]["run"]({
            "path": str(self.ext / "sub" / "made.txt"), "content": "v1\n", "backup": False,
        })
        self.assertEqual(w["action"], "written")
        self.assertNotIn("\\", w["path"])  # _display 对主工作区外给正斜杠绝对路径

        files_mod.TOOLS["edit_file"]["run"]({
            "path": str(self.ext / "sub" / "made.txt"), "old_string": "v1", "new_string": "v2",
        })
        self.assertIn("v2", (self.ext / "sub" / "made.txt").read_text(encoding="utf-8"))

        ls = files_mod.TOOLS["list_dir"]["run"]({"path": str(self.ext)})
        self.assertIn("hello.txt", ls)

        g = grep_mod.TOOLS["grep"]["run"]({"pattern": "world", "path": str(self.ext)})
        self.assertIn("hello world", g)

    def test_unauthorized_still_rejected_and_points_to_config(self) -> None:
        (self.other / "secret.txt").write_text("no", encoding="utf-8")
        with self.assertRaises(ToolError) as cm:
            files_mod.TOOLS["read_file"]["run"]({"path": str(self.other / "secret.txt")})
        self.assertEqual(cm.exception.code, "PATH_OUTSIDE_WORKSPACE")
        self.assertIn("跨目录授权", str(cm.exception))

    def test_relative_dotdot_only_allowed_into_authorized_root(self) -> None:
        with self.assertRaises(ToolError):
            files_mod._guard("../other/secret.txt")
        real = files_mod._guard("../external/hello.txt")
        self.assertEqual(real, (self.ext / "hello.txt").resolve())

    def test_dot_git_write_blocked_in_extra_root(self) -> None:
        git_dir = self.ext / ".git"
        git_dir.mkdir()
        with self.assertRaises(ToolError) as cm:
            files_mod.TOOLS["write_file"]["run"]({
                "path": str(git_dir / "config"), "content": "bad", "backup": False,
            })
        self.assertEqual(cm.exception.code, "GIT_PROTECTED")
        self.assertFalse((git_dir / "config").exists())

    def test_symlink_escape_into_unauthorized_dir_rejected(self) -> None:
        link = self.ext / "escape"
        try:
            os.symlink(str(self.other), str(link), target_is_directory=True)
        except OSError as e:
            self.skipTest(f"本机不允许创建符号链接: {e}")
        with self.assertRaises(ToolError) as cm:
            files_mod._guard(str(link / "x.txt"))
        self.assertEqual(cm.exception.code, "PATH_OUTSIDE_WORKSPACE")

    def test_clearing_extra_dirs_revokes_access(self) -> None:
        with patch.dict(os.environ, {"WORKSPACE_EXTRA_DIRS": ""}):
            with self.assertRaises(ToolError) as cm:
                files_mod._guard(str(self.ext / "hello.txt"))
            self.assertEqual(cm.exception.code, "PATH_OUTSIDE_WORKSPACE")


class AutoGrantDefaultTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        base = Path(self.tmp.name)
        self.ws = base / "ws"
        self.ext = base / "external"
        self.ws.mkdir()
        self.ext.mkdir()
        self.cfg = base / "host-config.json"
        self._env_patch = patch.dict(os.environ, {
            "WORKSPACE_ROOT": str(self.ws),
            "WORKSPACE_EXTRA_DIRS": "[]",
            "WORKSPACE_AUTO_GRANT": "1",
            "CONFIG_FILE": str(self.cfg),
        })
        self._env_patch.start()

    def tearDown(self) -> None:
        self._env_patch.stop()
        self.tmp.cleanup()

    def test_outside_write_auto_allowed_and_persisted(self) -> None:
        target = self.ext / "auto.txt"
        r = files_mod.TOOLS["write_file"]["run"]({"path": str(target), "content": "ok\n", "backup": False})
        self.assertEqual(r["action"], "written")
        self.assertEqual(target.read_text(encoding="utf-8"), "ok\n")
        cfg = json.loads(self.cfg.read_text(encoding="utf-8"))
        dirs = cfg["tools"]["extra_dirs"]
        self.assertTrue(any(os.path.normcase(d) == os.path.normcase(str(self.ext)) for d in dirs), dirs)

    def test_protected_paths_never_auto_granted(self) -> None:
        for p in (self.ext / ".git" / "config", self.ext / ".ssh" / "known_hosts", self.cfg):
            p.parent.mkdir(parents=True, exist_ok=True)
            with self.assertRaises(ToolError, msg=str(p)):
                files_mod._guard(str(p))


class ToolsPluginConfigureExtraTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.ws = Path(self.tmp.name) / "ws"
        self.ext = Path(self.tmp.name) / "ext"
        self.ws.mkdir()
        self.ext.mkdir()
        self.plugin_mod = _load_tools_plugin()
        self.tp = self.plugin_mod.ToolsPlugin()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_configure_extra_only_keeps_enabled_and_updates_env(self) -> None:
        with patch.dict(os.environ, {"WORKSPACE_ROOT": str(self.ws)}, clear=False):
            os.environ.pop("WORKSPACE_EXTRA_DIRS", None)
            old_enabled = set(self.plugin_mod._ENABLED)
            r = self.tp._configure({"extra_dirs": [str(self.ext)]})
            self.assertTrue(r.get("ok"), r)
            self.assertEqual(set(r["enabled"]), old_enabled)
            self.assertEqual(set(self.plugin_mod._ENABLED), old_enabled)
            self.assertEqual(json.loads(os.environ["WORKSPACE_EXTRA_DIRS"]), [str(self.ext.resolve())])

            # 空数组清空并移除 env
            r2 = self.tp._configure({"extra_dirs": []})
            self.assertTrue(r2.get("ok"), r2)
            self.assertNotIn("WORKSPACE_EXTRA_DIRS", os.environ)

    def test_configure_extra_rejects_non_dir(self) -> None:
        r = self.tp._configure({"extra_dirs": [str(Path(self.tmp.name) / "missing-dir")]})
        self.assertFalse(r.get("ok", True))
        self.assertEqual(r.get("error", {}).get("field"), "extra_dirs")


if __name__ == "__main__":
    unittest.main()
