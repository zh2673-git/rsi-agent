# -*- coding: utf-8 -*-
"""把一份 pptx 钉成基线清单 inv.json（后续所有验收门的唯一对照物）。

用法：
    python scripts/inv.py --deck "源.pptx" --out inv.json [--readonly]

产出结构：
    {"slides":[{"i":1,"shapes":[{"j","name","type","left","top","w","h","media"}],
                "anims":[...],"notes":""}]}

三条口径（别改，改了就和 xmlverify 对不上）：
  - 形状要递归 GroupItems（HasTextFrame 只看顶层会漏掉组合 6 里的文字）；
  - anims 记的是每页 MainSequence 的**效果条**，不是 p:anim 节点；
  - media.has_video / has_audio 认的是 a:videoFile / a:audioFile 引用。
"""
from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wppcom  # noqa: E402

MEDIA_PATHS = {
    # MsoShapeType 里 name 含这些词时，用 MediaFormat 探视频/音频
    'MEDIA': 16,
}


def _mtype(s):
    try:
        return int(s.Type)
    except Exception:
        return -1


def walk(shapes, out):
    """递归收集形状（组合内的也算），返回文本块数。"""
    n = len(shapes)
    texts = 0
    for j in range(1, n + 1):
        try:
            sh = shapes(j)
        except Exception:
            continue
        rec = {
            'j': j,
            'name': str(getattr(sh, 'Name', '') or ''),
            'type': _mtype(sh),
            'left': round(float(sh.Left), 1),
            'top': round(float(sh.Top), 1),
            'w': round(float(sh.Width), 1),
            'h': round(float(sh.Height), 1),
            'media': {'has_video': None, 'has_audio': None, 'duration': None, 'path': None},
        }
        # 媒体：先看类型，再看 MediaFormat（视频/音频都可能在 PICTURE 类型里）
        try:
            if int(sh.Type) in (16, 13) or 'Media' in str(getattr(sh, 'Name', '')):
                mf = sh.MediaFormat
                try:
                    rec['media']['has_video'] = bool(mf.IsVideo)
                except Exception:
                    pass
                try:
                    rec['media']['has_audio'] = bool(mf.IsAudio)
                except Exception:
                    pass
                try:
                    rec['media']['duration'] = float(mf.Length)
                except Exception:
                    pass
                try:
                    rec['media']['path'] = str(mf.Filename)
                except Exception:
                    pass
        except Exception:
            pass
        out['shapes'].append(rec)
        # 文本块
        try:
            if sh.HasTextFrame and sh.TextFrame.HasText:
                texts += 1
        except Exception:
            pass
        # 组合递归
        try:
            if int(sh.Type) == 6:  # msoGroup
                texts += walk(sh.GroupItems, out)
        except Exception:
            pass
    return texts


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--deck', required=True)
    ap.add_argument('--out', default='inv.json')
    ap.add_argument('--keep-open', action='store_true', help='不杀残留 wpp.exe')
    a = ap.parse_args()

    src = os.path.abspath(a.deck)
    if not os.path.exists(src):
        print('[ERR] 找不到 %s' % src)
        return 2

    with open(src, 'rb') as f:
        head = f.read(8)
    kind = 'ole' if head[:4] == b'\xd0\xcf\x11\xe0' else ('zip' if head[:4] == b'PK\x03\x04' else '?')
    print('容器形态 = %s  大小 = %d B' % (kind, os.path.getsize(src)), flush=True)

    if not a.keep_open:
        wppcom.kill_stale()
    app = wppcom.fresh()
    p = app.Presentations.Open(src, ReadOnly=-1, Untitled=0, WithWindow=0)
    n = int(p.Slides.Count)
    print('页数 = %d  幻灯片大小 = %.1f x %.1f' %
          (n, float(p.PageSetup.SlideWidth), float(p.PageSetup.SlideHeight)), flush=True)

    slides = []
    tot_anim = 0
    for i in range(1, n + 1):
        s = p.Slides(i)
        rec = {'i': i, 'shapes': [], 'anims': [], 'notes': ''}
        texts = walk(s.Shapes, rec)
        rec['text_blocks'] = texts
        try:
            seq = s.TimeLine.MainSequence
            rec['anims'] = [str(seq(k).EffectType) for k in range(1, int(seq.Count) + 1)]
        except Exception:
            rec['anims'] = []
        tot_anim += len(rec['anims'])
        try:
            rec['notes'] = str(s.NotesPage.Shapes(2).TextFrame.TextRange.Text or '').strip()
        except Exception:
            rec['notes'] = ''
        slides.append(rec)
        print('  s%02d shapes=%-4d texts=%-3d anims=%-3d' %
              (i, len(rec['shapes']), texts, len(rec['anims'])), flush=True)

    data = {
        'deck': os.path.basename(src),
        'bytes': os.path.getsize(src),
        'container': kind,
        'slides_count': n,
        'slide_w': float(p.PageSetup.SlideWidth),
        'slide_h': float(p.PageSetup.SlideHeight),
        'anims_total': tot_anim,
        'slides': slides,
    }
    try:
        p.Close()
    except Exception:
        pass
    json.dump(data, open(a.out, 'w', encoding='utf8'), ensure_ascii=False)
    print('总计 shapes=%d  anims=%d  -> %s' %
          (sum(len(s['shapes']) for s in slides), tot_anim, a.out), flush=True)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
