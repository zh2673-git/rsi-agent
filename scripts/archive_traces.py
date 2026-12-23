"""离线归档旧 trace（`.rsi/traces/<session>.jsonl`）——空间卫生工具。

为什么是离线脚本而不是 memory 插件在线轮转：
trace 的游标（turn 的 start_cursor / end_cursor、前端增量拉取的 after）是**事件序号**
（索引 offsets.length）。在线截断/轮转会让序号重置，导致回合区间错位、前端重放错乱。
故在线侧保持 trace 只追加不动；归档由运维在确认会话不再活跃后显式执行：

  python scripts/archive_traces.py                 # 只列出候选（不改动）
  python scripts/archive_traces.py --days 30 --apply

规则：
- 只归档 mtime 早于 `--days`（缺省 30）天的 trace 文件；
- 跳过 `.rsi/heartbeat/` 里仍有心跳的会话（正在跑）；
- 归档动作：移动到 `.rsi/traces/archive/<name>.<ts>.jsonl`（同盘 rename，原子）；
- 归档后该会话的 trace 游标从 0 重新开始（旧事件仍在 archive 里，可人工回查）。

不删除任何数据；只移动文件。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path


def data_root() -> Path:
    for key in ("RSI_HOME", "WORKSPACE_ROOT"):
        env = os.environ.get(key, "").strip()
        if env:
            return Path(env)
    return Path.cwd()


def traces_dir() -> Path:
    return data_root() / ".rsi" / "traces"


def heartbeat_dir() -> Path:
    return data_root() / ".rsi" / "heartbeat"


def active_sessions() -> set[str]:
    """仍有心跳文件的会话（.rsi/heartbeat/<session>.json）视为活跃，跳过。"""
    d = heartbeat_dir()
    if not d.is_dir():
        return set()
    out: set[str] = set()
    for p in d.glob("*.json"):
        out.add(p.stem)
    return out


def safe_name(session: str) -> str:
    return "".join(c if (c.isalnum() or c in "._-") else "_" for c in session)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="归档不活跃会话的 trace（移动到 traces/archive/）")
    ap.add_argument("--days", type=float, default=30.0, help="mtime 早于多少天视为候选（缺省 30）")
    ap.add_argument("--apply", action="store_true", help="真正移动文件（缺省只列出候选）")
    args = ap.parse_args(argv)

    root = traces_dir()
    if not root.is_dir():
        print(json.dumps({"ok": True, "note": f"无 trace 目录: {root}", "candidates": 0}, ensure_ascii=False))
        return 0
    cutoff = time.time() - max(0.0, args.days) * 86400
    active = {safe_name(s) for s in active_sessions()}
    candidates: list[tuple[Path, int]] = []
    skipped_active: list[str] = []
    for p in sorted(root.glob("*.jsonl")):
        try:
            st = p.stat()
        except OSError:
            continue
        if p.stem in active:
            skipped_active.append(p.stem)
            continue
        if st.st_mtime < cutoff:
            candidates.append((p, st.st_size))

    moved: list[dict] = []
    if args.apply and candidates:
        arch = root / "archive"
        arch.mkdir(parents=True, exist_ok=True)
        stamp = time.strftime("%Y%m%d-%H%M%S")
        for p, size in candidates:
            dest = arch / f"{p.name}.{stamp}.jsonl"
            try:
                os.replace(p, dest)
                moved.append({"file": p.name, "bytes": size, "to": str(dest)})
            except OSError as exc:
                moved.append({"file": p.name, "error": str(exc)})

    out = {
        "ok": True,
        "traces_dir": str(root),
        "days": args.days,
        "applied": bool(args.apply),
        "candidates": len(candidates),
        "candidate_files": [{"file": p.name, "bytes": sz} for p, sz in candidates],
        "skipped_active": skipped_active,
        "moved": moved,
    }
    print(json.dumps(out, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
