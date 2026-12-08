# -*- coding: utf-8 -*-
"""搬运：把一个 pptx 的全部页一次性搬到新演示并另存（绕开 DRM 的唯一通道）。

用法：
    python scripts/clone.py --src "源.pptx" --out "outputs/源 复制版.pptx"

要点（改之前先读 references/02-搬运通道.md）：
  - 一次性区间插入 InsertFromFile(src, 0, 1, n)：38 页约 5 s；
  - 逐页循环会因 38×5 s 超时被杀，不要改回去；
  - SaveAs 第二参 24 才是 .pptx；
  - 搬完立刻核页数，不等就报错退出。
"""
from __future__ import annotations

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wppcom  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--src', required=True)
    ap.add_argument('--out', required=True)
    a = ap.parse_args()

    src = os.path.abspath(a.src)
    out = os.path.abspath(a.out)
    if not os.path.exists(src):
        print('[ERR] 源不存在 %s' % src)
        return 2
    if os.path.abspath(src) == os.path.abspath(out):
        print('[ERR] 输出不能覆盖源')
        return 2
    os.makedirs(os.path.dirname(out), exist_ok=True)

    wppcom.kill_stale()
    app = wppcom.fresh()

    s = app.Presentations.Open(src, ReadOnly=-1, Untitled=0, WithWindow=0)
    n = int(s.Slides.Count)
    w, h = float(s.PageSetup.SlideWidth), float(s.PageSetup.SlideHeight)
    print('源页数 = %d  尺寸 = %.1f x %.1f' % (n, w, h), flush=True)

    new = app.Presentations.Add()
    new.PageSetup.SlideWidth = w
    new.PageSetup.SlideHeight = h
    # 新演示自带 1 张空页，先删干净，再整段插入
    while int(new.Slides.Count) > 0:
        new.Slides(1).Delete()

    import time
    t0 = time.time()
    got = int(new.Slides.InsertFromFile(src, 0, 1, n))
    print('InsertFromFile -> %d 页，用时 %.1f s' % (got, time.time() - t0), flush=True)
    if got != n:
        print('[ERR] 页数不符（源 %d / 得 %d），不保存' % (n, got))
        return 3

    new.SaveAs(out, 24)
    print('已保存 %s  (%d B)' % (out, os.path.getsize(out)), flush=True)
    try:
        s.Close()
        new.Close()
    except Exception:
        pass
    print('下一步：跑 xmlverify.py 查母版背景是否被换（见 references/03）', flush=True)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
