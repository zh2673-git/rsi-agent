# -*- coding: utf-8 -*-
"""技能工具共用的小函数：路径解析 + 协议回包。

为什么需要 resolve：技能工具被宿主以子进程方式起，**cwd 是技能目录**。
用户/看板给的路径几乎都是相对工作区写的（`outputs/xx.pptx`、
`.scratch/demo.spec.json`），直接 open 会落在技能目录下、报「文件不存在」，
而且错得很像「用户路径写错了」。所以相对路径一律拼 WORKSPACE_ROOT。
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path


def workspace_root() -> Path:
    """工作区根；去掉 Windows 的 `\\\\?\\` 扩展前缀。

    为什么要剥（踩过）：宿主注入的 WORKSPACE_ROOT 是 `\\\\?\\D:\\...`。带这个
    前缀时 Windows **不做路径规范化**——`os.path.join(root, 'a/b.png')` 保留正斜杠，
    于是 `\\\\?\\D:\\x\\y\\.scratch/ast/image1.png` 被判定为不存在（同一个文件用
    反斜杠写就在）。表现为「找不到媒体」，错得完全不像路径写法问题。
    """
    raw = os.environ.get("WORKSPACE_ROOT") or os.getcwd()
    if raw.startswith("\\\\?\\"):
        raw = raw[4:]
    return Path(os.path.normpath(raw)).resolve()


def resolve_user_path(raw: str) -> Path:
    """相对路径按 WORKSPACE_ROOT 解析；绝对路径原样。不检查存在性。"""
    p = Path(os.path.expandvars(os.path.expanduser(str(raw).strip())))
    if p.is_absolute():
        return p
    return (workspace_root() / p).resolve()


def emit(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False))
    sys.stdout.flush()


def fail(code: str, message: str, extra: dict | None = None) -> None:
    err = {"code": code, "message": message}
    if extra:
        err.update(extra)
    emit({"ok": False, "error": err})
    raise SystemExit(0)


def read_args() -> dict:
    try:
        payload = json.loads(sys.stdin.read() or "{}")
    except ValueError:
        fail("BAD_STDIN", "stdin 不是合法 JSON")
    if not isinstance(payload, dict):
        fail("BAD_STDIN", "stdin 必须是 JSON 对象")
    args = payload.get("args")
    if args is None:
        return {}
    if not isinstance(args, dict):
        fail("BAD_ARGS", "args 必须是 JSON 对象")
    return args