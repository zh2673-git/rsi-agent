# -*- coding: utf-8 -*-
"""挑一个「真的装了 python-pptx」的解释器。

为什么需要这一步（踩过）：宿主的技能工具是用 exec.cmd 里的 "python" 起的，
而本机 PATH 上的 python 指向 runtime-env 的精简解释器，**没有 python-pptx**。
直接用它跑 build_deck.py 会 ModuleNotFoundError，而且报错发生在生成器里，
看起来像是「标准文件坏了」，极难定位。

所以先探一遍候选解释器，谁 import pptx 成功就用谁；一个都没有就明确报
NO_PPTX_PYTHON，并给出安装命令，而不是让下游脚本抛 ImportError。

探测结果按 (解释器路径, mtime 无关) 缓存到环境变量，同一进程内只探一次。
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

PROBE = "import pptx,sys; sys.stdout.write(pptx.__version__)"


def _candidates() -> list[str]:
    seen, out = set(), []

    def add(p: str | None) -> None:
        if not p:
            return
        try:
            key = str(Path(p).resolve()).lower()
        except OSError:
            return
        if key in seen or not Path(p).is_file():
            return
        seen.add(key)
        out.append(p)

    add(sys.executable)
    add(os.environ.get("COURSEWARE_PYTHON"))
    for name in ("python", "python3"):
        add(shutil.which(name))
    # 本机已知安装位置（Windows 常见装法；不存在就自动跳过）
    for guess in (r"D:\anaconda3\python.exe", r"C:\ProgramData\anaconda3\python.exe",
                  os.path.expanduser(r"~\anaconda3\python.exe"),
                  os.path.expanduser(r"~\miniconda3\python.exe")):
        add(guess)
    return out


def find_python() -> tuple[str, str]:
    """返回 (解释器路径, pptx 版本)。全都不行则抛 RuntimeError。"""
    cached = os.environ.get("COURSEWARE_PYTHON")
    if cached and Path(cached).is_file():
        return cached, os.environ.get("COURSEWARE_PPTX_VERSION", "cached")
    tried = []
    for exe in _candidates():
        try:
            proc = subprocess.run([exe, "-c", PROBE], capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", timeout=60)
        except (OSError, subprocess.TimeoutExpired):
            tried.append("%s -> 起不来" % exe)
            continue
        if proc.returncode == 0 and (proc.stdout or "").strip():
            ver = proc.stdout.strip()
            os.environ["COURSEWARE_PYTHON"] = exe
            os.environ["COURSEWARE_PPTX_VERSION"] = ver
            return exe, ver
        tried.append("%s -> 没有 python-pptx" % exe)
    raise RuntimeError(
        "找不到装了 python-pptx 的 Python 解释器。试过：%s。"
        "安装：<你的 python> -m pip install python-pptx，或设环境变量 "
        "COURSEWARE_PYTHON 指向它。" % "; ".join(tried))