"""P1/P3：设置外壳的 JS 行为冒烟（分组 / 搜索打分 / 深链 / 打开跳转）。

为什么要有这条：`tests/test_settings_manifest.py` 只做**静态**契约（id 存在、集合相等、
拼音覆盖）。它证明不了「搜 mx 真的能搜到模型」「深链真的能切页签」——那是运行期行为，
只有把 shell.js 真跑一遍才知道。手工在浏览器点一遍不算守护：下次改打分公式没人会重跑。

做法：用 Node 的 vm 造一个只实现 shell.js 真正用到的那几个 DOM API 的桩，
把 manifest / pinyin / shell 三个脚本按真实顺序灌进去，然后调它的导出函数断言结果。
不装 jsdom：整站零构建，为一个冒烟脚本引入 npm 依赖等于给 CI 加一条会烂的安装路径。
Node 缺席时 skip（不是 fail）：仓库没有 Node 依赖，装不装 Node 不该决定测试红绿。
"""
from __future__ import annotations

import shutil
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "runtime" / "crates" / "host" / "web-dist"
SMOKE = Path(__file__).resolve().parent / "js" / "settings_shell_smoke.js"

NODE = shutil.which("node")


@unittest.skipIf(NODE is None, "没装 Node，跳过 JS 行为冒烟")
class SettingsShellBehaviour(unittest.TestCase):
    def test_shell_smoke(self):
        proc = subprocess.run(
            [NODE, str(SMOKE), str(WEB)],
            capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(
            proc.returncode, 0,
            "设置外壳行为冒烟失败：\n" + (proc.stdout or "") + (proc.stderr or ""),
        )
        self.assertIn("全部通过", proc.stdout)


if __name__ == "__main__":
    unittest.main()
