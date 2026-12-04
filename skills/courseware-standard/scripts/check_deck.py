# -*- coding: utf-8 -*-
"""按 U8 标杆标准机检一份课件。纯 XML，秒级完成，可挂看板 cmd check。

用法：
    python check_deck.py --deck outputs/xx.pptx [--standard standards/u8-baseline.json]
                         [--json out.json] [--quiet]

退出码：0 = 无「未归因」的 ERROR；1 = 有。先打印采到的对象数，采到 0 直接 FATAL，
不许在空转时判 PASS。

设计纪律（三条，都是踩过坑才写下的）：
1. **标准必须能让标杆自己跑通。** 标杆上残留的 ERROR 只能来自 standards 里登记的
   known_defects（标杆自身的真实缺陷），多出一条就说明检查器误判，先修检查器。
2. **只数顶层形状。** 组合内子形状的 xfrm 是子坐标系，文字也会被组合重复聚合一次。
3. **规则只卡「设计上恒定」的量。** 标签宽 w 随文字长度伸缩（3.14~5.54 in 都有），
   卡它等于给正确的东西记错；能被卡住的是锚点位置、filter 集合、字号阶梯。
"""
from __future__ import annotations

import argparse
import collections
import json
import os
import re
import sys
import zipfile
import xml.etree.ElementTree as ET

P = 'http://schemas.openxmlformats.org/presentationml/2006/main'
A = 'http://schemas.openxmlformats.org/drawingml/2006/main'
R = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships'
EMU = 914400.0


def q(pfx, name):
    return '{%s}%s' % ({'p': P, 'a': A, 'r': R}[pfx], name)


DEFAULT_STD = {
    'slide_emu': [12192000, 6858000],
    'tag_anchor': {'x_max': 0.90, 'y_max': 0.26, 'h_range': [0.55, 1.10]},
    'tag_coverage_min': 0.80,
    'allowed_filters': ['wipe(left)', 'wipe(down)', 'wipe(up)', 'fade'],
    'entry_dur_ms': [400, 1200],
    'effect_coverage_min': 0.60,
    'allowed_sizes': [16, 20, 24, 28, 32, 36, 40, 48, 80],
    'min_body_size': 16,
    'max_text_chars_per_slide': 900,
    'offcanvas_text_only': True,
    'max_offcanvas_in': 0.30,
    'require_media_call': True,
    'known_defects': [],
}


def box_of(sp):
    xf = sp.find('./' + q('p', 'spPr') + '/' + q('a', 'xfrm'))
    if xf is None:
        xf = sp.find('./' + q('p', 'grpSpPr') + '/' + q('a', 'xfrm'))
    if xf is None:
        xf = sp.find('.//' + q('a', 'xfrm'))
    if xf is None:
        return None
    o = xf.find(q('a', 'off')); e = xf.find(q('a', 'ext'))
    if o is None or e is None:
        return None
    try:
        return [int(o.get('x')) / EMU, int(o.get('y')) / EMU,
                int(e.get('cx')) / EMU, int(e.get('cy')) / EMU]
    except (TypeError, ValueError):
        return None


def shapes_of(root):
    """页面上的**顶层**形状 [{name, kind, id, box, prst, text, is_video, is_audio}]。

    只取 spTree 的直接子元素，不展开 grpSp：
    1) grpSp 自身聚合了子孙的 a:t，展开会把 p16 的 607 字虚增到 1023 字；
    2) 组合子形状的 xfrm 是子坐标系，当画布坐标用会凭空产生几十条「越界」。
    """
    tree = root.find('.//' + q('p', 'spTree'))
    if tree is None:
        return []
    out = []
    for sp in list(tree):
        tg = sp.tag.split('}')[1]
        if tg not in ('sp', 'pic', 'grpSp', 'graphicFrame', 'cxnSp'):
            continue
        nv = None
        for pre in ('nvSpPr', 'nvPicPr', 'nvGrpSpPr', 'nvGraphicFramePr', 'nvCxnSpPr'):
            c = sp.find('./' + q('p', pre) + '/' + q('p', 'cNvPr'))
            if c is not None:
                nv = c
                break
        if nv is None:
            continue
        prst = sp.find('.//' + q('a', 'prstGeom'))
        out.append({
            'id': nv.get('id'),
            'name': nv.get('name') or '',
            'kind': tg,
            'prst': prst.get('prst') if prst is not None else None,
            'box': box_of(sp),
            'text': ''.join(t.text or '' for t in sp.iter(q('a', 't'))),
            'is_video': sp.find('.//' + q('a', 'videoFile')) is not None,
            'is_audio': sp.find('.//' + q('a', 'audioFile')) is not None,
        })
    return out


def anim_tree_errors(root, shape_ids):
    """R0：动效树是否 PowerPoint 能真的解析。返回 [(code, msg)]。

    踩过的坑（2026-12-04）：anim.py 的 cTn id 步长 2、单效果占 4 个 id，
    每页 id 都撞号。PowerPoint 打开不报错、形状全在，但把整页动效静默丢弃
    （MainSequence.Count=0，放映像静态 PDF）；而旧的覆盖率检查照样数到 134 条、
    判 PASS。所以必须单独卡这棵树的合法性。
    """
    out = []
    timings = root.findall('.//' + q('p', 'timing'))
    if not timings:
        return out
    ids = [c.get('id') for c in root.iter(q('p', 'cTn')) if c.get('id')]
    dup = sorted({i for i in ids if ids.count(i) > 1})
    if dup:
        out.append(('anim-dup-id',
                    'cTn id 重复 %d 个（%s…）——PowerPoint 会静默丢弃整页动效'
                    % (len(dup), ','.join(dup[:5]))))
    dang = sorted({t.get('spid') for t in root.iter(q('p', 'spTgt'))
                   if t.get('spid') and t.get('spid') not in shape_ids})
    if dang:
        out.append(('anim-dangling',
                    'spTgt 指向不存在的形状 %s——该动效失效' % ','.join(dang[:5])))
    bld = {b.get('spid') for b in root.iter(q('p', 'bldP'))}
    need = set()
    for cn in root.iter(q('p', 'cTn')):
        if cn.get('presetClass') in ('mediacall',) or not cn.get('presetClass'):
            continue
        t = cn.find('.//' + q('p', 'spTgt'))
        if t is not None and t.get('spid'):
            need.add(t.get('spid'))
    miss = sorted(need - bld)
    if miss:
        out.append(('anim-no-bld', '形状 %s 有动画但未在 bldLst 登记'
                    % ','.join(miss[:5])))
    return out

def effects_of(root):
    """效果条：带 presetClass 的 cTn。抽出目标 spid / filter / dur / 调用命令。"""
    out = []
    for cn in root.iter(q('p', 'cTn')):
        if not cn.get('presetClass'):
            continue
        rec = {'cls': cn.get('presetClass'), 'preset': cn.get('presetID'),
               'node': cn.get('nodeType'), 'dur': None, 'filter': None,
               'spid': None, 'cmd': None}
        ae = cn.find('.//' + q('p', 'animEffect'))
        if ae is not None:
            rec['filter'] = ae.get('filter')
            c = ae.find(q('p', 'cBhvr'))
            if c is not None:
                tn = c.find(q('p', 'cTn'))
                if tn is not None and tn.get('dur'):
                    rec['dur'] = int(tn.get('dur'))
        tgt = cn.find('.//' + q('p', 'spTgt'))
        if tgt is not None:
            rec['spid'] = tgt.get('spid')
        cmd = cn.find('.//' + q('p', 'cmd'))
        if cmd is not None:
            rec['cmd'] = cmd.get('cmd')
            c = cmd.find(q('p', 'cBhvr'))
            if c is not None:
                tn = c.find(q('p', 'cTn'))
                if tn is not None and tn.get('dur'):
                    rec['dur'] = int(tn.get('dur'))
        out.append(rec)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--deck', required=True)
    ap.add_argument('--standard', default=os.path.join(
        os.path.dirname(os.path.abspath(__file__)), '..', 'standards', 'u8-baseline.json'))
    ap.add_argument('--json', default=None)
    ap.add_argument('--quiet', action='store_true')
    a = ap.parse_args()

    std = dict(DEFAULT_STD)
    vocab, known = None, []
    if os.path.exists(a.standard):
        loaded = json.load(open(a.standard, encoding='utf-8'))
        vocab = loaded.pop('tag_vocab', None)
        known = loaded.pop('known_defects', []) or []
        loaded = {k: v for k, v in loaded.items() if not k.startswith('_')}
        std.update(loaded)

    deck = os.path.abspath(a.deck)
    if not os.path.exists(deck):
        print('[FATAL] 文件不存在：%s' % deck)
        return 1
    z = zipfile.ZipFile(deck)
    names = z.namelist()
    slide_names = sorted((n for n in names if re.match(r'ppt/slides/slide\d+\.xml$', n)),
                         key=lambda s: int(re.search(r'(\d+)', os.path.basename(s)).group(1)))

    errors, warns = [], []

    def err(sid, rule, msg):
        errors.append({'slide': sid, 'rule': rule, 'msg': msg})

    def warn(sid, rule, msg):
        warns.append({'slide': sid, 'rule': rule, 'msg': msg})

    n_slides = len(slide_names)
    if n_slides == 0:
        print('[FATAL] 一个 slide 部件都没读到——不许判 PASS')
        return 1

    seen = {'slides': n_slides, 'shapes': 0, 'effects': 0, 'videos': 0, 'audios': 0,
            'text_chars': 0, 'tags': 0, 'tagged_slides': 0, 'eff_slides': 0,
            'content_slides': 0, 'media_call': 0}

    pres = ET.fromstring(z.read('ppt/presentation.xml'))
    sz = pres.find(q('p', 'sldSz'))
    got = [int(sz.get('cx')), int(sz.get('cy'))]
    want = std['slide_emu']
    if abs(got[0] - want[0]) > 2000 or abs(got[1] - want[1]) > 2000:
        err(0, 'slide-size', '画布 %s EMU 不是标准 %s（16:9 会变 4:3 或留边）' % (got, want))
    W, H = got[0] / EMU, got[1] / EMU

    per_slide = []
    media_shapes_total = 0
    anc = std['tag_anchor']

    for sn in slide_names:
        sid = int(re.search(r'slide(\d+)\.xml', sn).group(1))
        root = ET.fromstring(z.read(sn))
        shs = shapes_of(root)
        effs = effects_of(root)
        seen['shapes'] += len(shs)
        seen['effects'] += len(effs)
        txt = ''.join(s['text'] for s in shs)
        seen['text_chars'] += len(txt)

        vids = [s for s in shs if s['is_video']]
        auds = [s for s in shs if s['is_audio']]
        seen['videos'] += len(vids)
        seen['audios'] += len(auds)
        media_shapes_total += len(vids) + len(auds)

        tags = [s for s in shs if s['prst'] == 'homePlate']
        seen['tags'] += len(tags)
        if tags:
            seen['tagged_slides'] += 1
        if effs:
            seen['eff_slides'] += 1
        is_edge = sid == 1 or sid == n_slides
        if not is_edge:
            seen['content_slides'] += 1

        # --- R1 标签位置：只卡锚点，不卡宽度（宽随文字伸缩，标杆 3.14~5.54 都有）---
        lo_h, hi_h = anc['h_range']
        for t in tags:
            b = t['box']
            if not b:
                continue
            if b[2] < 0.05 or b[3] < 0.05:
                warn(sid, 'tag-degenerate', '标签尺寸 %.2f x %.2f in——形状被压扁了，放映看不见'
                     % (b[2], b[3]))
                continue
            if b[0] > anc['x_max'] or b[1] > anc['y_max'] or not (lo_h <= b[3] <= hi_h):
                err(sid, 'tag-position',
                    '标签锚点 %s 不在标准区（x≤%.2f, y≤%.2f, h∈[%.2f, %.2f]）'
                    % ([round(x, 2) for x in b], anc['x_max'], anc['y_max'], lo_h, hi_h))
            if vocab and t['text'].strip() and t['text'].strip() not in vocab:
                warn(sid, 'tag-vocab', '标签「%s」不在教学动作语汇表内（%d 种）'
                     % (t['text'].strip()[:24], len(vocab)))

        # --- R2 动效：filter 白名单 + 时长区间（覆盖率在篇级判）---
        lo, hi = std['entry_dur_ms']
        for e in effs:
            if e['cls'] in ('entr', 'exit') and e['filter']:
                if e['filter'] not in std['allowed_filters']:
                    warn(sid, 'effect-filter', '动效 filter=%s 不在标准集合 %s 内'
                         % (e['filter'], std['allowed_filters']))
                if e['dur'] is not None and not (lo <= e['dur'] <= hi):
                    warn(sid, 'effect-dur', '动效时长 %dms 不在 %d~%d 区间' % (e['dur'], lo, hi))

        # --- R0 动效树合法性（PowerPoint 能否真的解析）---
        for code, msg in anim_tree_errors(root, set(s['id'] for s in shs)):
            err(sid, code, msg)

        # --- R3 媒体必须能被点出来（mediacall）---
        called = set(e['spid'] for e in effs if e['cls'] == 'mediacall')
        seen['media_call'] += len(called & set(m['id'] for m in vids + auds))
        if std['require_media_call']:
            for m in vids + auds:
                if m['id'] not in called:
                    err(sid, 'media-no-call', '媒体「%s」没有 mediacall 动效——课堂上点不出来'
                        % m['name'][:30])

        # --- R4 字号 ---
        for rp in root.iter(q('a', 'rPr')):
            if rp.get('sz'):
                v = int(rp.get('sz')) // 100
                if v < std['min_body_size']:
                    err(sid, 'font-too-small', '字号 %dpt < 最小 %dpt（后排看不见）'
                        % (v, std['min_body_size']))
                elif v not in std['allowed_sizes']:
                    warn(sid, 'font-size-off-grid', '字号 %dpt 不在标准阶梯 %s'
                         % (v, std['allowed_sizes']))

        # --- R5 文字量上限 ---
        if len(txt) > std['max_text_chars_per_slide']:
            err(sid, 'text-overflow', '本页文字 %d 字 > 上限 %d——课件变讲稿'
                % (len(txt), std['max_text_chars_per_slide']))

        # --- R6 越界：**只作提示，不作门禁** ---
        # 标杆有 45 处图形越界（满屏出血背景、伸到画布外的鞭炮/装饰、比画布略宽的文本框），
        # 全是正常设计手法；而组合 grpSp 的 off/ext 是带子坐标系(chOff/chExt)的外框，
        # 外框越界 ≠ 可见内容被切。从 XML 无法可靠区分「故意出血」与「事故切字」，
        # 所以这条规则如实在标准里登记为「不可机检，仅提示」，不参与 verdict。
        lim = std['max_offcanvas_in']
        for s in shs:
            b = s['box']
            if not b or b[2] < 0.05 or b[3] < 0.05 or s['kind'] == 'grpSp':
                continue
            over = max(-b[0], -b[1], b[0] + b[2] - W, b[1] + b[3] - H)
            if over > lim:
                warn(sid, 'off-canvas', '「%s」超出画布 %.2f in（出血设计可忽略；若是文字，检查是否被切）'
                     % (s['name'][:20], over))

        # --- R7 残留批注占位 ---
        for bad in ('此处后期', '待补', 'TODO', 'xxx'):
            if bad in txt:
                err(sid, 'placeholder-left', '页面残留占位文字「%s」' % bad)

        per_slide.append({'slide': sid, 'edge': is_edge, 'shapes': len(shs),
                          'effects': len(effs), 'videos': len(vids), 'audios': len(auds),
                          'chars': len(txt), 'tags': len(tags),
                          'tag': tags[0]['text'].strip() if tags else None})

    # --- R8 篇级覆盖率：标签 / 动效 ---
    # 分母必须是**内容页**（去掉首页/末页）：标杆 38 页里封面 p1 和封底 p38 本来就没有标签，
    # 若拿全篇当分母，短课件在数学上就不可能达标（8 页课件里封面+封底就占掉 25%）。
    n_content = max(1, seen['content_slides'])
    tagged_content = sum(1 for r in per_slide if r['tags'] and not r['edge'])
    eff_content = sum(1 for r in per_slide if r['effects'] and not r['edge'])
    tag_cov = tagged_content / float(n_content)
    eff_cov = eff_content / float(n_content)
    if tag_cov < std['tag_coverage_min']:
        err(0, 'tag-coverage',
            '内容页只有 %d/%d 页有章节标签（%.0f%% < %.0f%%）——学生在课上找不到环节'
            % (tagged_content, n_content, tag_cov * 100, std['tag_coverage_min'] * 100))
    if eff_cov < std['effect_coverage_min']:
        err(0, 'effect-coverage',
            '内容页只有 %d/%d 页有动效（%.0f%% < %.0f%%）——放映像静态 PDF'
            % (eff_content, n_content, eff_cov * 100, std['effect_coverage_min'] * 100))

    # --- R9 关系完整性：r:link / r:embed 都能在 rels 里找到 ---
    for sn in slide_names:
        rel = 'ppt/slides/_rels/%s.rels' % os.path.basename(sn)
        ids = set()
        if rel in names:
            try:
                rr = ET.fromstring(z.read(rel))
                ids = set(e.get('Id') for e in rr)
            except ET.ParseError:
                err(int(re.search(r'slide(\d+)', sn).group(1)), 'bad-rels', 'rels 解析失败')
                continue
        root = ET.fromstring(z.read(sn))
        for el in root.iter():
            for attr in ('{%s}link' % R, '{%s}embed' % R):
                v = el.get(attr)
                if v and v not in ids:
                    err(int(re.search(r'slide(\d+)', sn).group(1)), 'dangling-rel',
                        '%s 指向不存在的 %s' % (el.tag.split('}')[1], v))

    # --- 自证：什么都没扫到就不许 PASS ---
    if seen['shapes'] == 0 or seen['effects'] == 0:
        print('[FATAL] 采到 shapes=%d effects=%d——验收器空转，不许判 PASS'
              % (seen['shapes'], seen['effects']))
        return 1

    # --- 归因：命中 known_defects 的 ERROR 是「标杆自带的缺陷」，不算本课件的问题 ---
    def matched(e):
        for k in known:
            if str(k.get('slide')) != str(e['slide']):
                continue
            if k.get('rule') and k['rule'] != e['rule']:
                continue
            return k
        return None

    unexplained, attributable = [], collections.OrderedDict()
    for e in errors:
        k = matched(e)
        if k is None:
            unexplained.append(e)
        else:
            attributable.setdefault('%s@p%s' % (e['rule'], e['slide']), (e, k))

    ok = not unexplained
    result = {'deck': os.path.basename(deck), 'standard': os.path.basename(a.standard),
              'verdict': 'PASS' if ok else 'FAIL',
              'scanned': seen, 'coverage': {'tag': round(tag_cov, 3), 'effect': round(eff_cov, 3)},
              'error_count': len(errors), 'unexplained_count': len(unexplained),
              'known_count': len(attributable), 'warn_count': len(warns),
              'errors': errors, 'unexplained': unexplained,
              'attributable': [{'slide': e['slide'], 'rule': e['rule'],
                                'why': k.get('msg', '')} for e, k in attributable.values()],
              'warnings': warns, 'slides': per_slide}

    if not a.quiet:
        print('== 采集量（自证不空转）==')
        print('  slides=%d shapes=%d effects=%d videos=%d audios=%d tags=%d 文字=%d字'
              % (n_slides, seen['shapes'], seen['effects'], seen['videos'],
                 seen['audios'], seen['tags'], seen['text_chars']))
        print('  有标签的页 %d  有动效的页 %d  媒体形状 %d  有 mediacall 的 %d'
              % (seen['tagged_slides'], seen['eff_slides'], media_shapes_total,
                 seen['media_call']))
        print('== 覆盖率 == 标签 %.0f%%  动效 %.0f%%'
              % (tag_cov * 100, eff_cov * 100))
        print('== 判定 ==')
        print('  verdict = %s   未归因 ERROR=%d  已归因(=标杆自带)=%d  WARN=%d'
              % (result['verdict'], len(unexplained), len(attributable), len(warns)))
        for e in unexplained[:40]:
            print('  [ERROR] p%-3d %-18s %s' % (e['slide'], e['rule'], e['msg']))
        for e, k in attributable.values():
            print('  [KNOWN] p%-3d %-18s %s' % (e['slide'], e['rule'], k.get('msg', '')[:60]))
        by_rule = collections.Counter(w['rule'] for w in warns)
        if warns:
            print('  WARN 分布：%s' % dict(by_rule))
        for w in warns[:8]:
            print('  [WARN ] p%-3d %-18s %s' % (w['slide'], w['rule'], w['msg']))

    if a.json:
        json.dump(result, open(a.json, 'w', encoding='utf-8'), ensure_ascii=False, indent=1)
        if not a.quiet:
            print('  json -> %s' % a.json)
    return 0 if ok else 1


if __name__ == '__main__':
    sys.exit(main())