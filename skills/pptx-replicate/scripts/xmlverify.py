# -*- coding: utf-8 -*-
"""纯 XML 验收门（不依赖 WPS/COM，秒级）。退出码 0 = 全过。

用法：
    python scripts/xmlverify.py --deck "副本.pptx" --inv inv.json

每条断言先打印「采到多少对象」，采到 0 就判 FAIL —— 验收器自己也得先证明不空转。

四门：
  1 页数 == 源清单
  2 逐页动画条数（presetClass= 口径）== 源清单，差异页必须为空
  3 媒体引用数/分布 == 源清单；媒体 part 签名全正确；无悬空 rels
  4 背景装配：母版背景存在且为纯色（可指定颜色）；自有背景页集合与源一致
可选：
  --pix pix.json      读像素门的续跑结果，断言非零页 ⊆ --allow 给出的归因集合
  --own 3,4,5,38      源里自有图片背景的页
  --master-color FFFFFF
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import zipfile

fails = []


def chk(cond, label, detail=''):
    print('  [%s] %s %s' % ('PASS' if cond else 'FAIL', label, detail))
    if not cond:
        fails.append(label)


def slides_of(z):
    return sorted([n for n in z.namelist() if re.match(r'ppt/slides/slide\d+\.xml$', n)],
                  key=lambda s: int(re.search(r'(\d+)', s).group(1)))


def num(p):
    return int(re.search(r'(\d+)', p).group(1))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument('--deck', required=True)
    ap.add_argument('--inv', required=True, help='inv.py 产出的源清单')
    ap.add_argument('--own', default='', help='源里自有背景的页，逗号分隔')
    ap.add_argument('--master-color', default='FFFFFF')
    ap.add_argument('--pix', default='', help='像素门结果 json')
    ap.add_argument('--allow', default='', help='允许非零的页，逗号分隔')
    a = ap.parse_args()

    src = json.load(open(a.inv, encoding='utf8'))
    src_anims = [len(s.get('anims') or []) for s in src['slides']]
    src_pages = int(src.get('slides_count') or len(src['slides']))

    z = zipfile.ZipFile(a.deck)
    names = z.namelist()
    sl = slides_of(z)
    media_names = [n for n in names if n.startswith('ppt/media/') and not n.endswith('/')]

    print('== 0 采集量（证明非空转）==')
    print('  parts=%d  slides=%d  media parts=%d' % (len(names), len(sl), len(media_names)))
    if not sl or not media_names:
        chk(False, '采集非空', 'slides=%d media=%d' % (len(sl), len(media_names)))
        print('\n失败项 =', fails)
        return 1

    print('== 1 页数 ==')
    chk(len(sl) == src_pages, '页数 = 源', '源 %d / 实得 %d' % (src_pages, len(sl)))

    print('== 2 动画（presetClass= 口径）==')
    seq = [len(re.findall(r'presetClass=', z.read(n).decode('utf8'))) for n in sl]
    print('  逐页 =', seq)
    tot = sum(seq)
    print('  合计 =', tot, ' 源清单合计 =', sum(src_anims))
    dif = [i + 1 for i in range(min(len(src_anims), len(seq))) if src_anims[i] != seq[i]]
    chk(len(seq) == len(src_anims) and not dif, '逐页动画条数与源一致',
        '差异页 = %s' % dif if dif else '')
    chk(tot == sum(src_anims), '动画合计一致', '源 %d / 实得 %d' % (sum(src_anims), tot))

    print('== 3 媒体 ==')
    per = {}
    refs = 0
    for n in sl:
        x = z.read(n).decode('utf8')
        c = len(re.findall(r'<a:(?:videoFile|audioFile)', x))
        per[num(n)] = c
        refs += c
    print('  逐页引用 =', {k: v for k, v in sorted(per.items()) if v})
    # 源侧引用数：从 inv.json 的 media 记录推（video/audio 任一为真即算一条引用）
    src_refs = 0
    src_per = {}
    for s in src['slides']:
        c = sum(1 for sh in s['shapes']
                if (sh.get('media') or {}).get('has_video') or (sh.get('media') or {}).get('has_audio'))
        src_per[s['i']] = c
        src_refs += c
    print('  源逐页引用 =', {k: v for k, v in sorted(src_per.items()) if v})
    if src_refs:
        chk(refs == src_refs, '媒体引用总数 = 源', '源 %d / 实得 %d' % (src_refs, refs))
    else:
        print('  [WARN] inv.json 未采到媒体引用，跳过数量比对（只做签名校验）')
    chk(per == src_per if src_refs else True, '逐页媒体分布一致', '')

    mp4 = [n for n in names if n.lower().endswith('.mp4')]
    mp3 = [n for n in names if n.lower().endswith('.mp3')]
    print('  mp4=%d mp3=%d 其他媒体 part=%d' % (len(mp4), len(mp3), len(media_names) - len(mp4) - len(mp3)))
    bad = []
    for n in mp4:
        d = z.read(n)
        if not (b'ftyp' in d[:64] and b'moov' in d and b'mdat' in d):
            bad.append(n)
    for n in mp3:
        d = z.read(n)
        if not (d[:3] == b'ID3' or (len(d) > 1 and d[0] == 0xFF and (d[1] & 0xE0) == 0xE0)):
            bad.append(n)
    for n in media_names:
        if n in mp4 or n in mp3:
            continue
        d = z.read(n)[:16]
        if not (d[:8] == b'\x89PNG\r\n\x1a\n' or d[:2] == b'\xff\xd8'
                or d[:4] == b'GIF8' or d[:2] == b'BM' or d[:4] == b'RIFF'):
            bad.append(n)
    chk(not bad, '媒体签名全部正确', 'BAD=%s' % bad[:5] if bad else '')

    # 悬空 rels
    dangling = []
    for n in names:
        if not n.endswith('.rels'):
            continue
        base = n.replace('_rels/', '').replace('.rels', '')
        d = n.rsplit('/', 1)[0].replace('_rels', '')
        x = z.read(n).decode('utf8')
        for m in re.finditer(r'Target="([^"]+)"(?![^>]*TargetMode="External")', x):
            t = m.group(1)
            if t.startswith('http'):
                continue
            p = (d + '/' + t).replace('/./', '/')
            parts = []
            for seg in p.split('/'):
                if seg == '..':
                    if parts:
                        parts.pop()
                elif seg:
                    parts.append(seg)
            p = '/'.join(parts)
            if p and p not in names:
                dangling.append((n, t))
    chk(not dangling, '无悬空 rels', 'DANGLING=%d %s' % (len(dangling), dangling[:3]))

    print('== 4 背景装配 ==')
    try:
        mx = z.read('ppt/slideMasters/slideMaster1.xml').decode('utf8')
        mb = re.search(r'<p:bg>.*?</p:bg>', mx, re.S)
        ok = bool(mb) and (a.master_color.upper() in mb.group(0).upper())
        chk(ok, '母版背景 = %s' % a.master_color, (mb.group(0)[:70] if mb else '无 <p:bg>'))
    except KeyError:
        chk(False, '母版存在', 'ppt/slideMasters/slideMaster1.xml 缺失')
    own = [num(n) for n in sl if '<p:bg' in z.read(n).decode('utf8')]
    print('  自带背景的页 =', own)
    if a.own:
        want = [int(x) for x in a.own.split(',') if x.strip()]
        chk(own == want, '自有背景页集合与源一致', '源 %s / 实得 %s' % (want, own))

    if a.pix:
        print('== 5 像素（读续跑结果）==')
        pix = json.load(open(a.pix, encoding='utf8'))
        rows = {k: v for k, v in pix.items() if re.match(r'^s\d+$', k)}
        allow = {'s%02d' % int(x) for x in a.allow.split(',') if x.strip()}
        nz = {k: v for k, v in rows.items() if v[0] != 0}
        print('  已测 %d 页，非零 = %s' % (len(rows), nz))
        chk(len(rows) == len(sl), '全部页均已比对', '实得 %d / 页数 %d' % (len(rows), len(sl)))
        chk(set(nz) <= allow if allow else not nz, '非零页 ⊆ 已归因集合',
            '非零=%s 允许=%s' % (sorted(nz), sorted(allow)))

    z.close()
    print('\n== 结论 ==')
    print('  失败项 =', fails if fails else '无')
    return 1 if fails else 0


if __name__ == '__main__':
    raise SystemExit(main())
