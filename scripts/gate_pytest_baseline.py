#!/usr/bin/env python
"""回归闸门：pytest 结果不得比既有基线更差。

为什么需要它：本仓库 tests/ 有 15 条**既有**失败（board/G 轮/perf/tools_deferred
的契约测试，与手机远端入口无关）。「python -m pytest tests -q 全绿」这条验收在
基线上永远不成立，假装绿就等于把真回归也一起吞掉。故改为基线闸门：

    exit 0  ← 失败集合 ⊆ 基线集合（老毛病照旧，新毛病一个也没有）
    exit 1  ← 出现基线之外的失败，或 pytest 自身没跑起来（rc >= 2）

顺带打印两类信息（不影响退出码）：新增失败（红）、基线里已经变绿的条目（可下账）。

用法：
    python scripts/gate_pytest_baseline.py [repo_root] [--python <exe>]
不给 --python 时用当前解释器；为了让 cwd 落在仓库根，本脚本自己传 cwd 给 pytest。
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys

# 2026-12-30 实测基线（555 passed / 15 failed / 1 skipped）。
# 只允许缩小，不允许在此默默增加——新增失败必须当场修。
BASELINE = {
    "tests/test_board_contract.py::PatchSetTest::test_b_round_patches_well_formed",
    "tests/test_board_g_round.py::ParallelContractTest::test_tool_wave_runs_in_parallel",
    "tests/test_board_g_round.py::G5TwoLineOutcomeTest::test_ui_renders_outcome_block",
    "tests/test_board_i04_sovereignty.py::DoneOwesTwoLinesTest::test_detail_shows_outcome_before_process",
    "tests/test_board_i04_sovereignty.py::DoneOwesTwoLinesTest::test_done_without_summary_says_so_in_ui",
    "tests/test_board_i04_sovereignty.py::DoneOwesTwoLinesTest::test_pro_is_collapsed_for_human_reading",
    "tests/test_lane_contract.py::LaneWiring::test_board_refresh_repaints_lanes",
    "tests/test_q_round_contract.py::QRoundContractTest::test_frontend_per_session_and_precise_cursor",
    "tests/test_q_round_contract.py::QRoundContractTest::test_resume_path_does_not_duplicate_user_message",
    "tests/test_tool_contract.py::ExternalPatchTest::test_external_create_patch_writes_new_file",
    "tests/test_tool_contract.py::ExternalPatchTest::test_external_patch_applies_and_reverts",
    "tests/test_tools_deferred.py::McpDeferredDeclarationTest::test_mcp_keeps_parameters_for_config_view",
    "tests/test_tools_deferred.py::McpDeferredDeclarationTest::test_mcp_tools_declared_deferred",
    "tests/test_x_round_perf.py::TraceReadPrecisionTest::test_read_event_line_accepts_end_offset",
    "tests/test_x_round_perf.py::TraceReadPrecisionTest::test_trace_read_passes_next_offset",
}

SCORE_RE = re.compile(r"^(?:FAILED|ERROR) (\S+?)(?: - .*)?$", re.M)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("root", nargs="?", default=None, help="仓库根（含 tests/），缺省 = 本脚本上级")
    ap.add_argument("--python", dest="py", default=sys.executable)
    args = ap.parse_args()

    from pathlib import Path

    root = Path(args.root).resolve() if args.root else Path(__file__).resolve().parent.parent
    if not (root / "tests").is_dir():
        print(f"[gate] 找不到 tests/ 目录：{root}")
        return 2

    proc = subprocess.run(
        [args.py, "-m", "pytest", "tests", "-q", "--no-header", "-p", "no:cacheprovider"],
        cwd=str(root),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    out = proc.stdout + "\n" + proc.stderr
    failed = set(SCORE_RE.findall(out))
    summary = next((ln.strip() for ln in reversed(out.splitlines()) if "passed" in ln or "failed" in ln or "error" in ln), "")

    if proc.returncode >= 2 and not failed:
        print("[gate] pytest 未能正常运行（rc=%d）" % proc.returncode)
        print("\n".join(out.splitlines()[-20:]))
        return 1

    new = sorted(failed - BASELINE)
    fixed = sorted(BASELINE - failed)
    print(f"[gate] {summary}")
    if fixed:
        print("[gate] 基线里已变绿（可从 BASELINE 下账）：")
        for t in fixed:
            print("   +", t)
    if new:
        print("[gate] 基线之外的新增失败（必须修）：")
        for t in new:
            print("   !", t)
        return 1
    print(f"[gate] OK：失败 {len(failed)} 条全部在基线内，无新增回归")
    return 0


if __name__ == "__main__":
    sys.exit(main())
