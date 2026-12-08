# -*- coding: utf-8 -*-
"""像素门：同一 COM 会话里把源和副本逐页导出 PNG 再比，结果写 pix.json 可续跑。

用法（必须带 --resume 才安全，脚本本身就是续跑的）：
    python scripts/pixcmp.py --src "源.pptx" --out "副本.pptx" --res pix.json
    python scripts/pixcmp.py ... --resume            # 跳过已有结果的页
    python scripts/pixcmp.py ... --budget-secs 90    # 每轮限额，超了停下，下次继续

为什么必须同一会话：跨会话渲染同一份文件可差 2370 px（字体缓存/渲染顺序），
那是抖动不是缺陷。所以本脚本在**一个** Application 里先导源再导新。

输出：
    {"s01":[diff_px, mae], ...}   非零页的归因写进 pix.json 的 "_note" 字段
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wppcom  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--src', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--res', default='pix.json')
    ap.add_argument('--pngdir', default='.scratch/png')
    ap.add_argument('--w', type=int, default=960)
    ap.add_argument('--h', type=int, default=540)
    ap.add_argument('--thresh', type=int, default=32)
    ap.add_argument('--budget-secs', type=int, default=90)
    ap.add_argument('--resume', action='store_true')
    a = ap.parse_args()

    from PIL import Image, ImageChops
    import numpy as np

    res = {}
    if a.resume and os.path.exists(a.res):
        res = json.load(open(a.res, encoding='utf8'))
    os.makedirs(a.pngdir, exist_ok=True)
    SRC = os.path.abspath(a.src)
    NEW = os.path.abspath(a.out)

    def score(p1, p2):
        A = Image.open(p1).convert('RGB')
        B = Image.open(p2).convert('RGB')
        if A.size != B.size:
            B = B.resize(A.size, Image.LANCZOS)
        d = np.asarray(ImageChops.difference(A, B).convert('L')).astype(np.int32)
        return int((d > a.thresh).sum()), round(float(d.mean()), 3)

    wppcom.kill_stale()
    app = wppcom.fresh()
    psrc = app.Presentations.Open(SRC, ReadOnly=-1, Untitled=0, WithWindow=0)
    n = int(psrc.Slides.Count)
    pnew = app.Presentations.Open(NEW, ReadOnly=-1, Untitled=0, WithWindow=0)
    print('src=%d new=%d' % (n, int(pnew.Slides.Count)), flush=True)

    t0 = time.time()
    for i in range(1, n + 1):
        k = 's%02d' % i
        if k in res:
            continue
        if time.time() - t0 > a.budget_secs:
            print('预算到，停在 %s（下次 --resume 继续）' % k, flush=True)
            break
        q1 = os.path.abspath(os.path.join(a.pngdir, 'src%02d.png' % i))
        q2 = os.path.abspath(os.path.join(a.pngdir, 'new%02d.png' % i))
        psrc.Slides(i).Export(q1, 'PNG', a.w, a.h)
        pnew.Slides(i).Export(q2, 'PNG', a.w, a.h)
        b, m = score(q1, q2)
        res[k] = [b, m]
        json.dump(res, open(a.res, 'w', encoding='utf8'), ensure_ascii=False)
        print('%-4s big=%-7d mae=%-8.3f' % (k, b, m), flush=True)

    try:
        psrc.Close()
        pnew.Close()
    except Exception:
        pass

    rows = {k: v for k, v in res.items() if k.startswith('s')}
    nz = {k: v for k, v in rows.items() if v[0] != 0}
    print('\n已测 %d 页 / 共 %d 页' % (len(rows), n))
    print('0 差异页数 =', sum(1 for v in rows.values() if v[0] == 0))
    print('非零页 =', nz)
    return 0 if len(rows) == n else 3


if __name__ == '__main__':
    raise SystemExit(main())
