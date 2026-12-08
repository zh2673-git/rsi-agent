"""I-2 溢出落盘回归（独立于工具契约套件；python -m unittest discover -s tests -v 可收）。

用例锚定 `_result` / `_spill_output` 的行为契约：
- 未超 64KB：不截断、不落盘（便利通道不制造噪音）；
- 超 64KB：头 40KB + 尾 20KB + 中段标记，且「完整输出：」后面的路径真实存在、内容等于原输出；
- 滚动保留：.log 超过 `_SPILL_KEEP` 个时按 mtime 删最旧，只留最近 50；
- 落盘上限：超 `_SPILL_MAX_BYTES` 时文件被截断并追加「其后 N 字节未写入」标记；
- 落盘失败：不抛异常、不影响命令结果本身（便利通道不是正确性前提）。
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path

RSI_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(RSI_ROOT / "runtime" / "plugins" / "tools"))

import tools.bash as bash_mod  # noqa: E402


class OverflowSpillTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.ws = Path(self._tmp.name)
        self._saved = os.environ.get("WORKSPACE_ROOT")
        os.environ["WORKSPACE_ROOT"] = str(self.ws)

    def tearDown(self):
        if self._saved is None:
            os.environ.pop("WORKSPACE_ROOT", None)
        else:
            os.environ["WORKSPACE_ROOT"] = self._saved
        self._tmp.cleanup()

    def test_small_output_untouched(self):
        out = "a" * 1000
        r = bash_mod._result(0, False, out)
        self.assertFalse(r["truncated"])
        self.assertNotIn("output_file", r)
        self.assertEqual(r["output"], out)
        self.assertFalse((self.ws / bash_mod._SPILL_DIR).exists(), "没截断就不该建溢出目录")

    def test_truncated_keeps_head_tail_and_spills(self):
        body = "H" * 40_000 + "M" * 50_000 + "T" * 20_000
        r = bash_mod._result(1, False, body)
        self.assertTrue(r["truncated"])
        out = r["output"]
        self.assertIn("中段略去约", out)
        self.assertTrue(out.startswith("H" * 100), "头部必须保留")
        self.assertIn("T" * 100, out, "尾部必须保留")
        self.assertNotIn("M" * 100, out, "中段在返回文本里被略去")
        self.assertIn("完整输出：", out)
        rel = r["output_file"]
        p = self.ws / rel
        self.assertTrue(p.is_file(), f"取件单路径必须真实存在: {rel}")
        self.assertEqual(p.read_text(encoding="utf-8"), body, "落盘内容必须是完整输出")
        self.assertIn(rel, out, "返回文本必须点名那个文件")

    def test_spill_keeps_latest_fifty(self):
        d = self.ws / bash_mod._SPILL_DIR
        d.mkdir(parents=True)
        base = 1_700_000_000
        for i in range(60):
            p = d / f"old{i:03d}.log"
            p.write_text("x", encoding="utf-8")
            os.utime(p, (base + i, base + i))
        got = bash_mod._spill_output("payload")
        self.assertIsNotNone(got)
        logs = sorted(x.name for x in d.iterdir() if x.suffix == ".log")
        self.assertEqual(len(logs), bash_mod._SPILL_KEEP, f"应只留 {bash_mod._SPILL_KEEP} 个")
        self.assertNotIn("old000.log", logs, "最旧的必须被删")
        self.assertIn("old059.log", logs, "最新的必须留下")
        self.assertIn(Path(got[0]).name, logs)

    def test_spill_caps_bytes(self):
        saved = bash_mod._SPILL_MAX_BYTES
        bash_mod._SPILL_MAX_BYTES = 1000
        try:
            got = bash_mod._spill_output("y" * 5000)
        finally:
            bash_mod._SPILL_MAX_BYTES = saved
        self.assertIsNotNone(got)
        rel, nbytes = got
        self.assertEqual(nbytes, 1000, "回给模型的字节数是真正写下的量")
        text = (self.ws / rel).read_text(encoding="utf-8")
        self.assertTrue(text.startswith("y" * 1000))
        self.assertIn("未写入", text, "超上限必须留标记，不能静默少一截")

    def test_spill_failure_is_silent(self):
        # 让 `.scratch/tool-output` 变成一个普通文件：mkdir 必抛 OSError，落盘通道必须自吞
        (self.ws / ".scratch").mkdir()
        (self.ws / bash_mod._SPILL_DIR).write_text("not a dir", encoding="utf-8")
        self.assertIsNone(bash_mod._spill_output("z" * 10))
        r = bash_mod._result(0, False, "H" * 70_000)
        self.assertTrue(r["truncated"], "落盘失败不影响截断语义")
        self.assertNotIn("output_file", r)
        self.assertIn("中段略去约", r["output"])
        self.assertNotIn("完整输出：", r["output"])


if __name__ == "__main__":
    unittest.main()
