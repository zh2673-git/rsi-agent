# -*- coding: utf-8 -*-
"""标准动效引擎：给 python-pptx 生成的 deck 注入 <p:timing>。

python-pptx 不支持动效，所以只能按 OOXML 手写。本模块把「一次点击出现」这种
最常用的教学动效固化成模板——源课件 144 条效果里 102 条是 entr，filter 只用
wipe(left)/wipe(down)/wipe(up)/fade 四种，时长恒 500ms。模板照抄这个口径。

用法：
    from anim import Timeline
    tl = Timeline()
    tl.click(shape_id, 'wipe(left)')        # 点一下，擦入
    tl.after(shape_id, 'fade')              # 紧接着上一效果（自动播）
    tl.with_(shape_id, 'fade')              # 与上一效果同时
    tl.play_media(shape_id, dur_ms)         # 媒体 playFrom(0)
    tl.attach(slide_element)                # 写进 slide 的 p:sld
"""
from __future__ import annotations

from xml.sax.saxutils import escape

P_NS = 'http://schemas.openxmlformats.org/presentationml/2006/main'
A_NS = 'http://schemas.openxmlformats.org/drawingml/2006/main'

FILTERS = ('wipe(left)', 'wipe(down)', 'wipe(up)', 'fade', 'wipe(right)', 'circle')
DUR = 500


class Timeline:
    def __init__(self):
        self.effects = []   # (kind, target_id, filter_or_dur)
        self._id = 100

    def _next(self):
        # 每个效果最多占用 base..base+3 四个 cTn id，块之间还要留出 group id，
        # 所以步长必须 >= 8：OOXML 要求整棵 timing 树的 cTn/@id 唯一，
        # 一旦重复 PowerPoint 会静默丢弃整页动效（XML 仍在，但 MainSequence.Count=0）。
        self._id += 8
        return self._id

    def click(self, spid, flt='wipe(left)', dur=DUR):
        assert flt in FILTERS, 'filter %r 不在标准集合 %s 内' % (flt, FILTERS)
        self.effects.append(('entr-click', int(spid), flt, dur))
        return self

    def after(self, spid, flt='fade', dur=DUR):
        assert flt in FILTERS
        self.effects.append(('entr-after', int(spid), flt, dur))
        return self

    def with_(self, spid, flt='fade', dur=DUR):
        assert flt in FILTERS
        self.effects.append(('entr-with', int(spid), flt, dur))
        return self

    def exit_(self, spid, flt='fade', dur=DUR):
        self.effects.append(('exit-click', int(spid), flt, dur))
        return self

    def play_media(self, spid, dur_ms=3000):
        self.effects.append(('mediacall', int(spid), None, int(dur_ms)))
        return self

    def __len__(self):
        return len(self.effects)

    # ---------- XML ----------
    def _effect_xml(self, idx, kind, spid, flt, dur):
        base = self._next()
        if kind == 'mediacall':
            return (
                '<p:par><p:cTn id="%d" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst>'
                '<p:childTnLst><p:par><p:cTn id="%d" presetID="1" presetClass="mediacall" presetSubtype="0"'
                ' fill="hold" nodeType="clickEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst>'
                '<p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr additive="base">'
                '<p:cTn id="%d" dur="%d" fill="hold"/><p:tgtEl><p:spTgt spid="%d"/></p:tgtEl>'
                '</p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par>'
                % (base, base + 1, base + 2, dur, spid)
            )
        preset, cls, subtype, node = {
            'entr-click': (22, 'entr', 4, 'clickEffect'),
            'entr-after': (22, 'entr', 8, 'afterEffect'),
            'entr-with': (22, 'entr', 8, 'withEffect'),
            'exit-click': (1, 'exit', 0, 'clickEffect'),
        }[kind]
        return (
            '<p:par><p:cTn id="%d" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst>'
            '<p:childTnLst><p:par><p:cTn id="%d" presetID="%d" presetClass="%s" presetSubtype="%d"'
            ' fill="hold" grpId="0" nodeType="%s"><p:stCondLst><p:cond delay="0"/></p:stCondLst>'
            '<p:childTnLst>'
            '<p:set><p:cBhvr><p:cTn id="%d" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/>'
            '</p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="%d"/></p:tgtEl><p:attrNameLst>'
            '<p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr>'
            '<p:to><p:strVal val="%s"/></p:to></p:set>'
            '<p:animEffect transition="%s" filter="%s"><p:cBhvr><p:cTn id="%d" dur="%d"/>'
            '<p:tgtEl><p:spTgt spid="%d"/></p:tgtEl></p:cBhvr></p:animEffect>'
            '</p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par>'
            % (base, base + 1, preset, cls, subtype, node, base + 2,
               spid, 'hidden' if cls == 'exit' else 'visible',
               'out' if cls == 'exit' else 'in', flt, base + 3, dur, spid)
        )

    def xml(self):
        if not self.effects:
            return ''
        groups = []          # 每个「点击」包一层 delay=indefinite
        cur = []
        for e in self.effects:
            if e[0] in ('entr-click', 'exit-click', 'mediacall'):
                if cur:
                    groups.append(cur)
                cur = [e]
            else:
                cur.append(e)
        if cur:
            groups.append(cur)

        seq = []
        for g in groups:
            inner = ''.join(self._effect_xml(k, e[0], e[1], e[2], e[3]) for k, e in enumerate(g))
            seq.append(
                '<p:par><p:cTn id="%d" fill="hold"><p:stCondLst><p:cond delay="indefinite"/>'
                '</p:stCondLst><p:childTnLst>%s</p:childTnLst></p:cTn></p:par>'
                % (self._next(), inner)
            )
        # bldLst：PowerPoint 自己写出的 timing 结尾必有；缺它时部分版本会把整页动效当脏数据。
        # 只给非媒体目标建 bldP（媒体播放由 mediacall 驱动，不需要占位符构建）。
        bld = ''.join('<p:bldP spid="%d" grpId="0"/>' % e[1]
                      for e in self.effects if e[0] != 'mediacall')
        bld_xml = '<p:bldLst>%s</p:bldLst>' % bld if bld else ''
        return (
            '<p:timing xmlns:p="%s" xmlns:a="%s"><p:tnLst><p:par><p:cTn id="1" dur="indefinite"'
            ' restart="never" nodeType="tmRoot"><p:childTnLst><p:seq concurrent="1" nextAc="seek">'
            '<p:cTn id="2" dur="indefinite" nodeType="mainSeq"><p:childTnLst>%s</p:childTnLst>'
            '</p:cTn><p:prevCondLst><p:cond evt="onPrev" delay="0"><p:tgtEl><p:sldTgt/>'
            '</p:tgtEl></p:cond></p:prevCondLst><p:nextCondLst><p:cond evt="onNext" delay="0">'
            '<p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:nextCondLst></p:seq></p:childTnLst>'
            '</p:cTn></p:par></p:tnLst>%s</p:timing>'
            % (P_NS, A_NS, ''.join(seq), bld_xml)
        )

    def attach(self, sld_element):
        """把生成的 timing 插到 p:sld 末尾（必须在 p:clrMapOvr 之后）。"""
        from lxml import etree
        if not self.effects:
            return False
        before = len(sld_element)
        frag = etree.fromstring(self.xml())
        old = sld_element.find('{%s}timing' % P_NS)
        if old is not None:
            sld_element.remove(old)
        sld_element.append(frag)
        return len(sld_element) != before or True


def _self_test():
    tl = Timeline()
    tl.click(5, 'wipe(left)').click(7, 'fade').play_media(9, 120000)
    x = tl.xml()
    import xml.etree.ElementTree as ET
    ET.fromstring(x)          # 必须能解析
    assert x.count('presetClass="entr"') == 2, x.count('presetClass="entr"')
    assert 'playFrom(0.0)' in x
    print('anim self-test OK  effects=%d  bytes=%d' % (len(tl), len(x)))
    return 0


if __name__ == '__main__':
    raise SystemExit(_self_test())