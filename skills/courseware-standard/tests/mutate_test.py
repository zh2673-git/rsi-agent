# -*- coding: utf-8 -*-
"""变异测试：证明 check_deck.py 不是空转。

做法：拿标杆复制一份，**只破坏一个点**，看对应规则是否从 PASS 变 FAIL。
一条规则如果在被破坏后仍然 PASS，它就是个摆设。

用法：
    python tests/mutate_test.py --deck "outputs/U8 第二课时课件 复制版.pptx"
退出码 0 = 每个变异都被抓到；1 = 有规则没抓到（检查器有漏洞）。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
CHECK = os.path.join(ROOT, 'scripts', 'check_deck.py')
STD = os.path.join(ROOT, 'standards', 'u8-baseline.json')

P = 'http://schemas.openxmlformats.org/presentationml/2006/main'
A = 'http://schemas.openxmlformats.org/drawingml/2006/main'
R = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships'
NS = {'p': P, 'a': A, 'r': R}
for k, v in NS.items():
    ET.register_namespace('' if k == 'p' else k, v)


def q(pfx, n):
    return '{%s}%s' % (NS[pfx], n)


def rewrite(src, dst, patch):
    """把 src 里每个部件过一遍 patch(name, bytes) -> bytes|None，重打包成 dst。"""
    zin = zipfile.ZipFile(src)
    with zipfile.ZipFile(dst, 'w', zipfile.ZIP_DEFLATED) as zout:
        for it in zin.infolist():
            data = zin.read(it.filename)
            new = patch(it.filename, data)
            zout.writestr(it, data if new is None else new)
    zin.close()


def slide_names(z):
    ns = [n for n in z.namelist() if re.match(r'ppt/slides/slide\d+\.xml$', n)]
    return sorted(ns, key=lambda n: int(re.search(r'(\d+)', os.path.basename(n)).group(1)))


# ---------------- 每个变异：被破坏后必须触发的规则 ----------------
def mut_kill_mediacall(fn, data):
    """删掉所有 mediacall 节点 → 期望 media-no-call。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    changed = False
    for par in list(root.iter(q('p', 'par'))):
        for cn in par.iter(q('p', 'cTn')):
            if cn.get('presetClass') == 'mediacall':
                par.remove(cn) if cn in list(par) else None
                changed = True
    # 更彻底：把 presetsClass=mediacall 的属性改掉，让检查器看不到 mediacall
    for cn in root.iter(q('p', 'cTn')):
        if cn.get('presetClass') == 'mediacall':
            cn.set('presetClass', 'xnone')
            changed = True
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) if changed else None


def mut_wipe_tags(fn, data):
    """把所有 homePlate 换成 rect → 期望 tag-coverage（以及 tag-missing 停用后仍有覆盖率门禁）。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    changed = False
    for g in root.iter(q('a', 'prstGeom')):
        if g.get('prst') == 'homePlate':
            g.set('prst', 'rect')
            changed = True
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) if changed else None


def mut_bad_filter(fn, data):
    """把 fade 改成 spiral(in) → 期望 effect-filter WARN。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    changed = False
    for ae in root.iter(q('p', 'animEffect')):
        if ae.get('filter') == 'fade':
            ae.set('filter', 'spiral(in)')
            changed = True
            break
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) if changed else None


def mut_small_font(fn, data):
    """把某页正文字号压到 10pt → 期望 font-too-small。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    changed = False
    for rp in root.iter(q('a', 'rPr')):
        if rp.get('sz'):
            rp.set('sz', '1000')
            changed = True
            break
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) if changed else None


def mut_flood_text(fn, data):
    """往首页塞 1000 字 → 期望 text-overflow。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    trees = list(root.iter(q('p', 'spTree')))
    if not trees:
        return None
    # 找一个 txBody，往里面塞长文本
    tb = root.find('.//' + q('p', 'txBody'))
    if tb is None:
        return None
    p = ET.SubElement(tb, q('a', 'p'))
    r = ET.SubElement(p, q('a', 'r'))
    t = ET.SubElement(r, q('a', 't'))
    t.text = '测试超量文字' * 250          # 1500 字
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def mut_bad_size(fn, data):
    """把画布改成 4:3 → 期望 slide-size。"""
    if fn != 'ppt/presentation.xml':
        return None
    root = ET.fromstring(data)
    sz = root.find(q('p', 'sldSz'))
    if sz is None:
        return None
    sz.set('cx', '9144000')
    sz.set('cy', '6858000')
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def mut_dangling_rel(fn, data):
    """删掉 rels 里的一条关系，但保留 slide 里的 r:embed → 期望 dangling-rel。"""
    if not re.match(r'ppt/slides/_rels/slide\d+\.xml\.rels$', fn):
        return None
    root = ET.fromstring(data)
    rels = [e for e in root if e.get('Target', '').startswith('../media/')]
    if not rels:
        return None
    root.remove(rels[0])
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def mut_placeholder(fn, data):
    """塞一句占位批注 → 期望 placeholder-left。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    root = ET.fromstring(data)
    tb = root.find('.//' + q('p', 'txBody'))
    if tb is None:
        return None
    p = ET.SubElement(tb, q('a', 'p'))
    r = ET.SubElement(p, q('a', 'r'))
    t = ET.SubElement(r, q('a', 't'))
    t.text = '此处后期补'
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def mut_dup_anim_id(fn, data):
    """把 timing 里的 cTn id 改成两两重复 → 期望 anim-dup-id（PowerPoint 会丢整页动效）。"""
    if not re.match(r'ppt/slides/slide\d+\.xml$', fn):
        return None
    if b'<p:timing' not in data and b':timing' not in data:
        return None
    root = ET.fromstring(data)
    changed = False
    n = [0]
    for cn in root.iter(q('p', 'cTn')):
        if cn.get('id') and cn.get('nodeType') not in ('tmRoot', 'mainSeq'):
            n[0] += 1
            cn.set('id', str(100 + 2 * ((n[0] - 1) // 2)))
            changed = True
    return ET.tostring(root, encoding='utf-8', xml_declaration=True) if changed else None

CASES = [
    ('media-no-call',      mut_kill_mediacall, 'media-no-call'),
    ('tag-coverage',       mut_wipe_tags,      'tag-coverage'),
    ('effect-filter',      mut_bad_filter,     'effect-filter'),
    ('font-too-small',     mut_small_font,     'font-too-small'),
    ('text-overflow',      mut_flood_text,     'text-overflow'),
    ('slide-size',         mut_bad_size,       'slide-size'),
    ('dangling-rel',       mut_dangling_rel,   'dangling-rel'),
    ('placeholder-left',   mut_placeholder,    'placeholder-left'),
    ('anim-dup-id',        mut_dup_anim_id,    'anim-dup-id'),
]


def run_check(deck, json_out):
    cmd = [sys.executable, '-X', 'utf8', CHECK, '--deck', deck,
           '--standard', STD, '--json', json_out, '--quiet']
    r = subprocess.run(cmd, capture_output=True, text=True, encoding='utf-8', timeout=600)
    if not os.path.exists(json_out):
        raise SystemExit('[FATAL] 检查器没产出 json：\n%s\n%s' % (r.stdout[-2000:], r.stderr[-2000:]))
    return json.load(open(json_out, encoding='utf-8'))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--deck', required=True)
    a = ap.parse_args()
    deck = os.path.abspath(a.deck)
    if not os.path.exists(deck):
        raise SystemExit('[FATAL] 找不到标杆：%s' % deck)

    tmp = tempfile.mkdtemp(prefix='mut_')
    base_json = os.path.join(tmp, 'base.json')
    base = run_check(deck, base_json)
    print('== 基准（标杆原样）==')
    print('  verdict=%s  未归因ERROR=%d  已归因=%d'
          % (base['verdict'], base['unexplained_count'], base['known_count']))
    if base['verdict'] != 'PASS':
        print('[FATAL] 标杆自己都过不了，变异测试无意义。先修检查器/标准。')
        for e in base['unexplained'][:10]:
            print('   p%s %s %s' % (e['slide'], e['rule'], e['msg']))
        return 1

    ok_all = True
    print('\n== 变异（每项只破坏一个点）==')
    for name, fn, want_rule in CASES:
        dst = os.path.join(tmp, 'mut__%s.pptx' % name)
        try:
            rewrite(deck, dst, fn)
        except Exception as ex:                       # noqa: BLE001
            print('  [SKIP] %-16s 变异本身失败：%s' % (name, ex))
            ok_all = False
            continue
        res = run_check(dst, os.path.join(tmp, 'mut__%s.json' % name))
        rules = set(e['rule'] for e in res['unexplained'])
        rules |= set(w['rule'] for w in res['warnings'])
        hit = want_rule in rules
        ok_all &= hit
        print('  [%s] %-16s 期望<%-16s> verdict=%-4s 未归因=%d 命中=%s'
              % ('OK  ' if hit else 'MISS', name, want_rule, res['verdict'],
                 res['unexplained_count'], sorted(rules)[:6]))
        os.remove(dst)

    shutil.rmtree(tmp, ignore_errors=True)
    print('\n== 结论 ==')
    print('  %d/%d 条规则在被破坏后都抓到了 → %s'
          % (sum(1 for _ in CASES) if ok_all else -1, len(CASES),
             '检查器不空转' if ok_all else '有规则是摆设，必须修'))
    return 0 if ok_all else 1


if __name__ == '__main__':
    sys.exit(main())