# -*- coding: utf-8 -*-
"""采一份课件里 homePlate 章节标签的真实分布 —— standards/u8-baseline.json 里
tag_anchor 与 tag_vocab 的可复现出处。

用法：
    python profile_tags.py "outputs/U8 第二课时课件 复制版.pptx"

输出：标签总数 / 语汇频次 / 逐页 box / x,y,w,h 的 min-max-众数 / 哪些页没有标签。
标准里的那些数字（x_max=0.90 y_max=0.26 h∈[0.55,1.10]、语汇 18 种）都能在这里重算出来。

关键口径：几何在 p:spPr 下，不在 p:nvPr 下——用 .//a:prstGeom 一次找齐，
写 sp.find('./p:nvSpPr/p:nvPr/a:prstGeom') 永远返回 None（p:nvPr 里只有 cNvPr，没有几何）。
"""
import collections
import json
import re
import sys
import zipfile
import xml.etree.ElementTree as ET

NS = {'a': 'http://schemas.openxmlformats.org/drawingml/2006/main',
      'p': 'http://schemas.openxmlformats.org/presentationml/2006/main',
      'r': 'http://schemas.openxmlformats.org/officeDocument/2006/relationships'}
def q(p, t):
    return '{%s}%s' % (NS[p], t)

deck = sys.argv[1] if len(sys.argv) > 1 else 'outputs/U8 第二课时课件 复制版.pptx'
z = zipfile.ZipFile(deck)
names = [n for n in z.namelist() if re.match(r'ppt/slides/slide\d+\.xml$', n)]
names.sort(key=lambda n: int(re.search(r'(\d+)', n.split('/')[-1]).group(1)))

vocab = collections.Counter()
rows = []
for n in names:
    sid = int(re.search(r'(\d+)', n.split('/')[-1]).group(1))
    root = ET.fromstring(z.read(n))
    for sp in root.iter(q('p', 'sp')):
        nv = sp.find('./' + q('p', 'nvSpPr') + '/' + q('p', 'nvPr'))
        g = sp.find('.//' + q('a', 'prstGeom'))
        if g is None or g.get('prst') != 'homePlate':
            continue
        xf = sp.find('./' + q('p', 'spPr') + '/' + q('a', 'xfrm'))
        if xf is None:
            continue
        off, ext = xf.find(q('a', 'off')), xf.find(q('a', 'ext'))
        if off is None or ext is None:
            continue
        b = tuple(round(int(off.get(k)) / 914400.0, 2) for k in ('x', 'y')) + \
            tuple(round(int(ext.get(k)) / 914400.0, 2) for k in ('cx', 'cy'))
        txt = ''.join(t.text or '' for t in sp.iter(q('a', 't'))).strip()
        vocab[txt] += 1
        rows.append((sid, txt, b))

print('== homePlate 共 %d 个，语汇 %d 种 ==' % (len(rows), len(vocab)))
for t, c in vocab.most_common():
    print('  %3d  %s' % (c, t))

print('\n== 每页标签 box ==')
for sid, t, b in rows:
    print('  p%-3d %-24s %s' % (sid, t[:24], b))

def stats(idx, name):
    v = sorted(r[2][idx] for r in rows)
    mode = collections.Counter(v).most_common(3)
    print('  %s: min=%.2f max=%.2f mode=%s' % (name, v[0], v[-1], mode))

print('\n== 分布 ==')
for i, nm in enumerate(('x', 'y', 'w', 'h')):
    stats(i, nm)

print('\n== 无标签的页 ==')
tagged = set(r[0] for r in rows)
print('  ', [s for s in range(1, len(names) + 1) if s not in tagged])