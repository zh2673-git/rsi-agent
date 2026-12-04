# -*- coding: utf-8 -*-
"""deck_build 的工具执行器（协议适配层）。

协议：stdin 读 {"args":{...}}，stdout 回单个 JSON：
  {"ok":true,"result":{...}} | {"ok":false,"error":{"code","message"}}

存在理由：tools.json 的 exec.cmd 是静态 argv，不能把参数拼进去；而技能工具
的 cwd 是技能目录，用户的 `outputs/x.pptx` 这类相对路径必须按 WORKSPACE_ROOT
解析。这里只做两件事：解析路径、转发给 scripts/build_deck.py，并把子进程
输出尾部带回来（构建失败时人要知道是哪一页、哪个页型）。

不在这里做生成逻辑——规则只在 scripts/build_deck.py 一处，避免双源漂移。
"""

from __future__ import annotations

import subprocess
from pathlib import Path

from _common import fail, emit, read_args, resolve_user_path, workspace_root
from _py import find_python

HERE = Path(__file__).resolve().parent
SKILL_DIR = HERE.parent
BUILD = SKILL_DIR / "scripts" / "build_deck.py"
TIMEOUT_SECS = 300


def main() -> None:
    args = read_args()
    spec = str(args.get("spec") or "").strip()
    out = str(args.get("out") or "").strip()
    if not spec:
        fail("SPEC_REQUIRED", "缺少 spec（deck.spec.json 路径）")
    if not out:
        fail("OUT_REQUIRED", "缺少 out（输出 pptx 路径，建议 outputs/ 下）")
    if not BUILD.is_file():
        fail("BUILD_MISSING", "找不到生成器: %s" % BUILD)

    spec_p = resolve_user_path(spec)
    if not spec_p.is_file():
        fail("SPEC_NOT_FOUND", "spec 文件不存在: %s" % spec_p)
    out_p = resolve_user_path(out)
    out_p.parent.mkdir(parents=True, exist_ok=True)

    try:
        py, pptx_ver = find_python()
    except RuntimeError as exc:
        fail("NO_PPTX_PYTHON", str(exc))

    # cwd 用工作区根：build_deck.py 解析 spec 里的相对媒体路径时，先相对 spec 所在目录，
    # 再相对 cwd。用户写 `.scratch/ast/media1.mp4` 这种工作区相对路径时，cwd 必须是
    # 工作区根，否则会报「找不到媒体」——而那个错看起来像用户路径写错了。
    cwd = workspace_root() if workspace_root().is_dir() else SKILL_DIR
    cmd = [py, str(BUILD), "--spec", str(spec_p), "--out", str(out_p)]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8",
                              errors="replace", timeout=TIMEOUT_SECS, cwd=str(cwd))
    except subprocess.TimeoutExpired:
        fail("BUILD_TIMEOUT", "生成超时（%ds）" % TIMEOUT_SECS)

    tail = (proc.stdout or "").strip().splitlines()[-20:]
    if proc.returncode != 0:
        err_tail = (proc.stderr or "").strip().splitlines()[-20:]
        fail("BUILD_FAILED", "exit %d\n%s" % (proc.returncode, "\n".join(err_tail or tail)))
    if not out_p.is_file():
        fail("OUT_NOT_CREATED", "生成器 exit 0 但产物不存在: %s" % out_p)

    emit({"ok": True, "result": {
        "path": str(out_p),
        "bytes": out_p.stat().st_size,
        "python": py,
        "pptx_version": pptx_ver,
        "log": tail,
        "next": "跑 deck_check 机检这份课件（exit 0 才算过门）",
    }})


if __name__ == "__main__":
    main()