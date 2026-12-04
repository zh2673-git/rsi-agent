# -*- coding: utf-8 -*-
"""deck_check 的工具执行器（协议适配层）。

协议：stdin 读 {"args":{...}}，stdout 回单个 JSON：
  {"ok":true,"result":{verdict,scanned,coverage,...}} | {"ok":false,"error":{...}}

存在理由：exec.cmd 是静态 argv，且技能工具 cwd 在技能目录，`outputs/x.pptx`
这类相对路径必须按 WORKSPACE_ROOT 解析。这里把 --deck / --json 转发给
scripts/check_deck.py，并把「跑没跑通」与「课件过没过门」分成两件事：
- PASS → ok=true，返回完整报告（含 scanned，证明没空转）
- FAIL → ok=false，error.code=CHECK_FAILED，附未归因 ERROR 明细
- 采到 0 个对象 → error.code=CHECK_FATAL，与「有错」区分开，绝不判 PASS
"""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

from _common import fail, emit, read_args, resolve_user_path
from _py import find_python

HERE = Path(__file__).resolve().parent
SKILL_DIR = HERE.parent
CHECK = SKILL_DIR / "scripts" / "check_deck.py"
TIMEOUT_SECS = 180


def main() -> None:
    args = read_args()
    deck = str(args.get("deck") or "").strip()
    json_out = str(args.get("json_out") or "").strip()
    if not deck:
        fail("DECK_REQUIRED", "缺少 deck（待检 pptx 路径）")
    if not CHECK.is_file():
        fail("CHECK_MISSING", "找不到检查器: %s" % CHECK)

    deck_p = resolve_user_path(deck)
    if not deck_p.is_file():
        fail("DECK_NOT_FOUND", "课件不存在: %s" % deck_p)

    # 检查器只读标准 JSON、不 import pptx，任何 python3 都能跑；但统一用同一个
    # 解释器，避免「生成用 A、检查用 B」两边环境不同带来的假差异。
    try:
        py, _ = find_python()
    except RuntimeError:
        import sys
        py = sys.executable or "python"

    json_p = resolve_user_path(json_out) if json_out else None
    cmd = [py, str(CHECK), "--deck", str(deck_p)]
    if json_p:
        json_p.parent.mkdir(parents=True, exist_ok=True)
        cmd += ["--json", str(json_p)]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8",
                              errors="replace", timeout=TIMEOUT_SECS, cwd=str(SKILL_DIR))
    except subprocess.TimeoutExpired:
        fail("CHECK_TIMEOUT", "机检超时（%ds）" % TIMEOUT_SECS)

    out = proc.stdout or ""
    if "[FATAL]" in out:
        fail("CHECK_FATAL", "验收器采不到对象，拒绝判 PASS:\n%s"
             % "\n".join(out.strip().splitlines()[:10]))

    report = None
    if json_p and json_p.is_file():
        try:
            report = json.loads(json_p.read_text(encoding="utf-8"))
        except ValueError:
            report = None

    if proc.returncode != 0:
        detail = []
        if report:
            for e in (report.get("unexplained") or [])[:8]:
                detail.append("p%s %s %s" % (e.get("slide"), e.get("rule"), e.get("msg")))
        head = "课件未过门（未归因 ERROR=%s）" % (
            report.get("unexplained_count") if report else "?")
        fail("CHECK_FAILED", head + ("\n" + "\n".join(detail) if detail else ""),
             {"report": report, "log": out.strip().splitlines()[-15:]})

    if report is None:
        report = {"verdict": "PASS", "raw_log": out.strip().splitlines()[-15:]}
    emit({"ok": True, "result": {
        "report": report,
        "json": str(json_p) if json_p else None,
        "log": out.strip().splitlines()[-15:],
    }})


if __name__ == "__main__":
    main()