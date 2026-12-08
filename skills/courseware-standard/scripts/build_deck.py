# -*- coding: utf-8 -*-
"""按 U8 标杆标准生成教学课件 pptx。

设计原则：**版式不临时创作**。每个页型（page type）在这一个文件里只有一种排法，
spec 只提供内容（标签/问题/答案/媒体/图片）。这样「同等标准」才可复制、可机检。

用法：
    python build_deck.py --spec deck.spec.json --out outputs/xx.pptx

spec 结构见 templates/deck.spec.json 与 references/02-八种页型.md。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import sys
import zipfile

from pptx import Presentation
from pptx.dml.color import RGBColor
from pptx.enum.shapes import MSO_SHAPE
from pptx.enum.text import MSO_ANCHOR, PP_ALIGN
from pptx.util import Emu, Inches, Pt

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from anim import Timeline  # noqa: E402

EMU_IN = 914400

# ---- 标杆常量（改这里就等于改标准，references/01 有实测出处） ----
STD = {
    'slide_in': (13.333, 7.5),
    'font_head': 'Segoe UI Black',
    'font_body': 'Segoe UI Black',
    'c_tag': 'F2BA02',        # accent3，五边形标签底
    'c_ink': 'FF0000',        # 正文强调红（标杆 37 处）
    'c_dark': '000000',
    'c_white': 'FFFFFF',
    'c_bar': 'EE822F',        # 底部装饰条（accent2）
    'sz_tag': 28,
    'sz_question': 28,
    'sz_answer': 24,
    'sz_body': 24,
    'sz_caption': 20,
    'sz_big': 40,
    'dur': 500,
    # 标签形状位置（标杆 33 页的众数：0.55/0.04/4.85/0.79）
    'tag_box': (0.55, 0.04, 4.85, 0.79),
    'bar_box': (-0.03, 6.75, 13.36, 0.75),
    # 与标准对齐用的两个值（assert_std_consistent 会逐项核对）
    'slide_emu_int': (12192000, 6858000),   # 不用 13.333*914400=12191695，少 305 EMU 会过不了画布门
    'max_chars': 900,
}
ALLOWED_SZ = {16, 20, 24, 28, 32, 36, 40, 48, 80}
ALLOWED_FILTER = {'wipe(left)', 'wipe(down)', 'wipe(up)', 'fade'}
STD_JSON = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                        '..', 'standards', 'u8-baseline.json')


def assert_std_consistent(path=STD_JSON):
    """本文件里的常量必须与 standards/u8-baseline.json 逐项一致。

    为什么要有这一步：标准是唯一源，但生成器为了跑得快在本地也放了一份常量。
    两份一旦漂移，就会变成「生成器按 A 做、检查器按 B 判」——最坏的情况是
    检查器 PASS 而实际不合格，或者生成器永远过不了自己的检查。
    每次 build 前对一遍，漂了就当场报错，不给它悄悄分叉的机会。
    """
    if not os.path.exists(path):
        return None            # 允许脱离标准单独用（.scratch 里做实验时）
    std = json.load(open(path, encoding='utf-8'))
    bad = []
    want_filters = set(std.get('allowed_filters') or [])
    if want_filters and want_filters != ALLOWED_FILTER:
        bad.append('allowed_filters: 脚本=%s 标准=%s'
                   % (sorted(ALLOWED_FILTER), sorted(want_filters)))
    want_sz = set(std.get('allowed_sizes') or [])
    if want_sz and want_sz != ALLOWED_SZ:
        bad.append('allowed_sizes: 脚本=%s 标准=%s' % (sorted(ALLOWED_SZ), sorted(want_sz)))
    if std.get('min_body_size') and min(ALLOWED_SZ) != std['min_body_size']:
        bad.append('min_body_size: 脚本最小字号=%d 标准=%d'
                   % (min(ALLOWED_SZ), std['min_body_size']))
    if std.get('slide_emu') and list(STD['slide_emu_int']) != list(std['slide_emu']):
        bad.append('slide_emu: 脚本=%s 标准=%s' % (STD['slide_emu_int'], std['slide_emu']))
    if std.get('max_text_chars_per_slide') and \
            STD['max_chars'] != std['max_text_chars_per_slide']:
        bad.append('max_text_chars_per_slide: 脚本=%d 标准=%d'
                   % (STD['max_chars'], std['max_text_chars_per_slide']))
    if bad:
        raise SystemExit('生成器常量与标准脱钩，先对齐再生成：\n  ' + '\n  '.join(bad))
    return std


def inches(v):
    return Emu(int(round(v * EMU_IN)))


def rgb(h):
    return RGBColor.from_string(h)


def set_font(run, size=None, face=None, bold=True, color=None):
    f = run.font
    f.size = Pt(size or STD['sz_body'])
    f.name = face or STD['font_body']
    f.bold = bold
    if color:
        f.color.rgb = rgb(color)
    return run


def add_text(slide, box, text, size=None, color=None, align=PP_ALIGN.LEFT,
             anchor=MSO_ANCHOR.MIDDLE, face=None, bold=True, wrap=True):
    tb = slide.shapes.add_textbox(inches(box[0]), inches(box[1]), inches(box[2]), inches(box[3]))
    tf = tb.text_frame
    tf.word_wrap = wrap
    tf.vertical_anchor = anchor
    tf.margin_left = tf.margin_right = Emu(0)
    tf.margin_top = tf.margin_bottom = Emu(0)
    lines = str(text).split('\n')
    for k, line in enumerate(lines):
        p = tf.paragraphs[0] if k == 0 else tf.add_paragraph()
        p.alignment = align
        set_font(p.add_run(), size or STD['sz_body'], face, bold, color)
        p.runs[0].text = line
    return tb


def add_chip(slide, box, text, size=None, fill=None, txt_color=None, face=None):
    """圆角矩形答案块（标杆「圆角矩形 17」的等价物）。"""
    sh = slide.shapes.add_shape(MSO_SHAPE.ROUNDED_RECTANGLE,
                                inches(box[0]), inches(box[1]), inches(box[2]), inches(box[3]))
    sh.adjustments[0] = 0.18
    sh.fill.solid()
    sh.fill.fore_color.rgb = rgb(fill or STD['c_white'])
    sh.line.color.rgb = rgb(STD['c_bar'])
    sh.line.width = Pt(1.5)
    sh.shadow.inherit = False
    tf = sh.text_frame
    tf.word_wrap = True
    tf.vertical_anchor = MSO_ANCHOR.MIDDLE
    p = tf.paragraphs[0]
    p.alignment = PP_ALIGN.CENTER
    set_font(p.add_run(), size or STD['sz_answer'], face, True, txt_color or STD['c_ink'])
    p.runs[0].text = str(text)
    return sh


def add_tag(slide, text):
    """左上五边形章节标签（homePlate）。"""
    b = STD['tag_box']
    sh = slide.shapes.add_shape(MSO_SHAPE.PENTAGON, inches(b[0]), inches(b[1]),
                                inches(b[2]), inches(b[3]))
    sh.fill.solid()
    sh.fill.fore_color.rgb = rgb(STD['c_tag'])
    sh.line.color.rgb = rgb(STD['c_white'])
    sh.line.width = Pt(4.5)
    sh.shadow.inherit = False
    tf = sh.text_frame
    tf.vertical_anchor = MSO_ANCHOR.MIDDLE
    tf.margin_left = Inches(0.9)
    p = tf.paragraphs[0]
    p.alignment = PP_ALIGN.LEFT
    set_font(p.add_run(), STD['sz_tag'], STD['font_head'], True, STD['c_dark'])
    p.runs[0].text = str(text)
    return sh


def add_bar(slide, theme):
    b = STD['bar_box']
    sh = slide.shapes.add_shape(MSO_SHAPE.RECTANGLE, inches(b[0]), inches(b[1]),
                                inches(b[2]), inches(b[3]))
    sh.fill.solid()
    sh.fill.fore_color.rgb = rgb(theme.get('bar_color', STD['c_bar']))
    sh.line.fill.background()
    sh.shadow.inherit = False
    return sh


def add_bg(slide, path, slide_w, slide_h):
    """满屏背景图，略超出血（标杆 4 页用 0.0,-0.2,13.33,7.77）。"""
    pic = slide.shapes.add_picture(path, inches(-0.02), inches(-0.2),
                                   inches(slide_w + 0.04), inches(slide_h + 0.35))
    pic.shadow.inherit = False
    return pic


def add_video(slide, path, box, poster=None):
    return slide.shapes.add_movie(path, inches(box[0]), inches(box[1]),
                                  inches(box[2]), inches(box[3]),
                                  poster_frame_image=poster)


def add_pic(slide, ctx, spec):
    """插一张静态视觉（代码绘制的主视觉 / 横幅 / 图标都走这里）。"""
    return slide.shapes.add_picture(ctx.path(spec['src']), inches(spec['box'][0]),
                                    inches(spec['box'][1]), inches(spec['box'][2]),
                                    inches(spec['box'][3]))


def place_visual(slide, sp, tl, ctx):
    """页型共享的「视觉位」。

    为什么做成共享函数：视觉是版式的一部分，不是内容。八个页型若各画各的，
    同一种图在不同页就会落在不同高度，翻页时学生的眼睛要重新找位置。
    这里只认 spec 给的一个 box（位置由排版脚本按每页剩余空间算），
    页型自己不再管图放哪。
    """
    v = sp.get('visual')
    if not v:
        return None
    sh = add_pic(slide, ctx, v)
    mode = v.get('anim', 'click')
    flt = v.get('filter', 'wipe(left)')
    if mode == 'click':
        tl.click(sh.shape_id, flt)
    elif mode == 'after':
        tl.after(sh.shape_id, 'fade')
    elif mode == 'with':
        tl.with_(sh.shape_id, 'fade')
    return sh


# ---------------- 页型 ----------------
def page_cover(prs, s, sp, tl, ctx):
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    for t in sp.get('texts', []):
        add_text(slide, t['box'], t['text'], t.get('size', STD['sz_big']),
                 t.get('color', STD['c_white']), PP_ALIGN.CENTER,
                 MSO_ANCHOR.MIDDLE, t.get('face'), True)
    return slide


def page_section(prs, s, sp, tl, ctx):
    """标签 + 大问题 + 答案块。最常用的讲解页。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    q = sp.get('question')
    if q:
        add_text(slide, sp.get('qbox', [0.75, 1.15, 11.9, 0.85]), q,
                 sp.get('qsize', STD['sz_question']), STD['c_ink'], PP_ALIGN.CENTER)
    chips = []
    for a in sp.get('answers', []):
        chips.append(add_chip(slide, a['box'], a['text'], a.get('size')))
    add_bar(slide, ctx.theme)
    # 动效：问题先出，答案逐个点击擦入（标杆最常见配方）
    if q:
        tl.click(s.shapes[-1].shape_id if False else _qid(slide, q), 'wipe(down)')
    for c in chips:
        tl.click(c.shape_id, 'wipe(left)')
    place_visual(slide, sp, tl, ctx)
    return slide


def _qid(slide, text):
    """找刚加的那个问题文本框的 id（add_text 未返回时用）。"""
    for sh in reversed(slide.shapes):
        if sh.has_text_frame and sh.text_frame.text.strip() == str(text).strip():
            return sh.shape_id
    raise RuntimeError('问题框没找到：%r' % text)


def page_media(prs, s, sp, tl, ctx):
    """媒体卡：视频/音频居中 + 标签 + 问题 + 答案。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    q = sp.get('question')
    if q:
        add_text(slide, sp.get('qbox', [0.75, 1.05, 11.9, 0.8]), q,
                 STD['sz_question'], STD['c_ink'], PP_ALIGN.CENTER)
        tl.click(_qid(slide, q), 'wipe(left)')
    box = sp.get('media_box', [1.13, 1.86, 8.19, 4.21])
    m = sp.get('media') or {}
    if m.get('video'):
        shp = add_video(slide, ctx.path(m['video']), box, ctx.poster(m['video']))
        tl.play_media(shp.shape_id, m.get('dur_ms', 60000))
    elif m.get('audio'):
        shp = ctx.add_audio(slide, m['audio'], box)
        tl.play_media(shp.shape_id, m.get('dur_ms', 30000))
    for a in sp.get('answers', []):
        c = add_chip(slide, a['box'], a['text'], a.get('size'))
        tl.click(c.shape_id, 'wipe(left)')
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    place_visual(slide, sp, tl, ctx)
    add_bar(slide, ctx.theme)
    return slide


def page_fill(prs, s, sp, tl, ctx):
    """读/听填空：问题 + 带下划线的句子 + 答案块擦入。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    q = sp.get('question')
    if q:
        add_text(slide, sp.get('qbox', [0.75, 1.15, 11.9, 0.8]), q,
                 STD['sz_question'], STD['c_ink'], PP_ALIGN.CENTER)
        tl.click(_qid(slide, q), 'wipe(down)')
    # 顺序要紧：先把带下划线的句子放上去，再把答案块叠在上面——
    # 反过来的话，句子里那些「______」会画在答案文字之上，答案就看不清了。
    for line in sp.get('lines', []):
        add_text(slide, line['box'], line['text'], line.get('size', STD['sz_body']),
                 line.get('color', STD['c_dark']), line.get('align', PP_ALIGN.LEFT))
    for a in sp.get('answers', []):
        c = add_chip(slide, a['box'], a['text'], a.get('size'))
        tl.click(c.shape_id, 'wipe(left)')
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    if sp.get('media', {}).get('video'):
        shp = add_video(slide, ctx.path(sp['media']['video']),
                        sp.get('media_box', [8.2, 3.2, 4.4, 2.9]))
        tl.play_media(shp.shape_id, sp['media'].get('dur_ms', 30000))
    elif sp.get('media', {}).get('audio'):
        shp = ctx.add_audio(slide, sp['media']['audio'],
                            sp.get('media_box', [8.2, 3.2, 4.4, 2.9]))
        tl.play_media(shp.shape_id, sp['media'].get('dur_ms', 30000))
    place_visual(slide, sp, tl, ctx)
    add_bar(slide, ctx.theme)
    return slide


def page_read(prs, s, sp, tl, ctx):
    """读后完成任务：左课文段落 + 右问题/空 + 答案块。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    pas = sp.get('passage')
    if pas:
        sh = add_text(slide, pas.get('box', [0.76, 0.95, 5.7, 5.6]), pas['text'],
                      pas.get('size', 20), STD['c_dark'], PP_ALIGN.LEFT, MSO_ANCHOR.TOP)
        tl.click(sh.shape_id, 'wipe(left)') if pas.get('anim', True) else None
    q = sp.get('question')
    if q:
        add_text(slide, sp.get('qbox', [6.9, 1.05, 5.9, 0.9]), q,
                 STD['sz_question'], STD['c_ink'], PP_ALIGN.LEFT)
        tl.click(_qid(slide, q), 'wipe(down)')
    for a in sp.get('answers', []):
        c = add_chip(slide, a['box'], a['text'], a.get('size'))
        tl.click(c.shape_id, 'wipe(left)')
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    place_visual(slide, sp, tl, ctx)
    add_bar(slide, ctx.theme)
    return slide


def page_choose(prs, s, sp, tl, ctx):
    """读后选择：题干 + 选项排列 + 答案擦入（可选视频）。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    q = sp.get('question')
    if q:
        add_text(slide, sp.get('qbox', [0.75, 1.1, 11.9, 0.8]), q,
                 STD['sz_question'], STD['c_ink'], PP_ALIGN.CENTER)
        tl.click(_qid(slide, q), 'wipe(down)')
    for o in sp.get('options', []):
        sh = add_text(slide, o['box'], o['text'], o.get('size', STD['sz_body']),
                      STD['c_dark'], PP_ALIGN.LEFT)
        tl.click(sh.shape_id, 'wipe(left)')
    # 答案必须在选项全部出完之后才出现——预先标红就失去了「让学生先选」的意义。
    # 用 after 触发：老师点完最后一个选项，答案自己跟出来，不用多点一下。
    for a in sp.get('answers', []):
        c = add_chip(slide, a['box'], a['text'], a.get('size'))
        tl.after(c.shape_id, 'fade')
    for p in sp.get('pics', []):
        add_pic(slide, ctx, p)
    m = sp.get('media') or {}
    if m.get('video'):
        shp = add_video(slide, ctx.path(m['video']), sp.get('media_box', [1.6, 3.5, 6.4, 3.2]))
        tl.play_media(shp.shape_id, m.get('dur_ms', 60000))
    place_visual(slide, sp, tl, ctx)
    add_bar(slide, ctx.theme)
    return slide


def page_venn(prs, s, sp, tl, ctx):
    """对比图：左右两圆 + 交集 + 三组文字（标杆 p30 的等价物）。"""
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    if sp.get('tag'):
        add_tag(slide, sp['tag'])
    q = sp.get('question')
    if q:
        add_text(slide, [0.75, 1.05, 11.9, 0.8], q, STD['sz_question'],
                 STD['c_ink'], PP_ALIGN.CENTER)
        tl.click(_qid(slide, q), 'wipe(down)')
    for c in sp.get('circles', []):
        sh = slide.shapes.add_shape(MSO_SHAPE.OVAL, inches(c['box'][0]), inches(c['box'][1]),
                                    inches(c['box'][2]), inches(c['box'][3]))
        sh.fill.solid()
        sh.fill.fore_color.rgb = rgb(c.get('fill', 'FFFFFF'))
        sh.fill.transparency = 0.35
        sh.line.color.rgb = rgb(c.get('line', STD['c_bar']))
        sh.line.width = Pt(2.5)
        sh.shadow.inherit = False
    for c in sp.get('labels', []):
        sh = add_text(slide, c['box'], c['text'], c.get('size', STD['sz_body']),
                      c.get('color', STD['c_dark']), PP_ALIGN.CENTER, MSO_ANCHOR.TOP)
        tl.click(sh.shape_id, 'fade')
    for p in sp.get('pics', []):
        add_pic(slide, ctx, p)
    place_visual(slide, sp, tl, ctx)
    add_bar(slide, ctx.theme)
    return slide


def page_end(prs, s, sp, tl, ctx):
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    W, H = STD['slide_in']
    if sp.get('bg'):
        add_bg(slide, ctx.path(sp['bg']), W, H)
    for p in sp.get('pics', []):
        slide.shapes.add_picture(ctx.path(p['src']), inches(p['box'][0]), inches(p['box'][1]),
                                 inches(p['box'][2]), inches(p['box'][3]))
    for t in sp.get('texts', []):
        sh = add_text(slide, t['box'], t['text'], t.get('size', STD['sz_big']),
                      t.get('color', STD['c_white']), PP_ALIGN.CENTER, MSO_ANCHOR.MIDDLE)
        if t.get('anim'):
            tl.click(sh.shape_id, 'fade')
    return slide


TYPES = {
    'cover': page_cover,
    'section': page_section,
    'media': page_media,
    'fill': page_fill,
    'read': page_read,
    'choose': page_choose,
    'venn': page_venn,
    'end': page_end,
}


class Ctx:
    def __init__(self, spec, base):
        self.spec = spec
        self.base = base
        self.theme = spec.get('theme', {})
        self._audio_n = 0
        self.audio_parts = []      # (shape_id, media_part_rel) 供后处理改 audioFile

    def path(self, p):
        if os.path.isabs(p):
            return p
        for root in (self.base, os.getcwd()):
            cand = os.path.join(root, p)
            if os.path.exists(cand):
                return cand
        raise FileNotFoundError('找不到媒体：%s（相对 %s）' % (p, self.base))

    def poster(self, video_path):
        """视频封面帧：spec 可给 assets/poster/<同名>.png，没有就返回 None。"""
        stem = os.path.splitext(os.path.basename(video_path))[0]
        cand = os.path.join(self.base, 'assets', 'poster', stem + '.png')
        return cand if os.path.exists(cand) else None

    def add_audio(self, slide, path, box):
        """python-pptx 没有 add_audio：先用 add_movie 落盘，保存后把 videoFile 改成 audioFile。"""
        shp = slide.shapes.add_movie(path, inches(box[0]), inches(box[1]),
                                     inches(box[2]), inches(box[3]),
                                     mime_type='audio/mpeg')
        self._audio_n += 1
        # 记 (所属 slide 部件, shape id) 二元组。shape id 只在**页内**唯一，
        # 只记裸 id 会让音频页与视频页的 id 撞车，把视频误改成 audioFile。
        part = str(slide.part.partname).lstrip('/')
        self.audio_parts.append((part, shp.shape_id))
        return shp


def patch_audio(pptx_path, audio_shape_ids):
    """把音频形状的 <a:videoFile> 换成 <a:audioFile>，并把对应关系类型改成 audio。

    注意两件事：
      1. 不能全局替换——视频形状也是 videoFile，一刀切会把视频变成音频；
      2. 光改节点不够，slideN.xml.rels 里那条关系的 Type 还是 .../video，
         PowerPoint 会当成坏链接。必须同步改成 .../audio。
    """
    # 允许两种入参：[(slide 部件名, shape id)] （正确）或 [shape id]（旧式，仅单页安全）
    per_part, legacy = {}, set()
    for item in audio_shape_ids:
        if isinstance(item, (tuple, list)) and len(item) == 2:
            per_part.setdefault(str(item[0]), set()).add(str(item[1]))
        else:
            legacy.add(str(item))
    if not per_part and not legacy:
        return 0
    zin = zipfile.ZipFile(pptx_path)
    names = zin.namelist()
    data_map = {n: zin.read(n) for n in names}
    zin.close()

    changed = 0
    audio_rids = {}      # slide xml name -> set(rId)
    for name in names:
        if not re.match(r'ppt/slides/slide\d+\.xml$', name):
            continue
        ids = per_part.get(name, set()) | legacy
        if not ids:
            continue
        s = data_map[name].decode('utf-8')
        if '<a:videoFile' not in s:
            continue
        out, pos, rids = [], 0, set()
        for m in re.finditer(r'<p:pic>.*?</p:pic>', s, re.S):
            blk = m.group(0)
            cid = re.search(r'<p:cNvPr id="(\d+)"', blk)
            if not (cid and cid.group(1) in ids and '<a:videoFile' in blk):
                continue
            link = re.search(r'<a:videoFile r:link="(rId\d+)"', blk)
            if link:
                rids.add(link.group(1))
            new = re.sub(r'<a:videoFile r:link="(rId\d+)"\s*/>', r'<a:audioFile r:link="\1"/>', blk)
            out.append(s[pos:m.start()]); out.append(new)
            pos = m.end(); changed += 1
        out.append(s[pos:])
        data_map[name] = ''.join(out).encode('utf-8')
        audio_rids[name] = rids

    for name, rids in audio_rids.items():
        rel = 'ppt/slides/_rels/%s.rels' % os.path.basename(name)
        if rel not in data_map or not rids:
            continue
        s = data_map[rel].decode('utf-8')
        for rid in rids:
            s = re.sub(r'(<Relationship Id="%s"[^>]*Type=")[^"]*(")' % rid,
                       r'\1http://schemas.openxmlformats.org/officeDocument/2006/relationships/audio\2', s)
        data_map[rel] = s.encode('utf-8')

    tmp = pptx_path + '.tmp'
    with zipfile.ZipFile(tmp, 'w', zipfile.ZIP_DEFLATED) as zout:
        for item in zipfile.ZipFile(pptx_path).infolist():
            zout.writestr(item, data_map[item.filename])
    shutil.move(tmp, pptx_path)
    return changed


def white_master(pptx_path):
    """确保母版背景是纯白（标杆的装配坑：母版被换成图片会让整本变暗）。"""
    tmp = pptx_path + '.tmp2'
    zin = zipfile.ZipFile(pptx_path)
    zout = zipfile.ZipFile(tmp, 'w', zipfile.ZIP_DEFLATED)
    n = 0
    for item in zin.infolist():
        data = zin.read(item.filename)
        if re.match(r'ppt/slideMasters/slideMaster\d+\.xml$', item.filename):
            s = data.decode('utf-8')
            if '<p:bg>' in s:
                s = re.sub(r'<p:bg>.*?</p:bg>',
                           '<p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>'
                           '<a:effectLst/></p:bgPr></p:bg>', s, count=1, flags=re.S)
            else:
                s = s.replace('<p:spTree>',
                              '<p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>'
                              '<a:effectLst/></p:bgPr></p:bg><p:spTree>', 1)
            data = s.encode('utf-8'); n += 1
        zout.writestr(item, data)
    zin.close(); zout.close()
    shutil.move(tmp, pptx_path)
    return n


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--spec', required=True)
    ap.add_argument('--out', required=True)
    a = ap.parse_args()

    spec = json.load(open(a.spec, encoding='utf-8'))
    assert_std_consistent()          # 常量与标准漂移就当场停，不生成半成品
    base = os.path.dirname(os.path.abspath(a.spec))
    prs = Presentation()
    # 16:9 标准尺寸用整数 EMU，避免 13.333 in 四舍五入掉 305 EMU（会让机检对不上）
    prs.slide_width = Emu(int(spec.get('size_emu', [12192000, 6858000])[0]))
    prs.slide_height = Emu(int(spec.get('size_emu', [12192000, 6858000])[1]))
    ctx = Ctx(spec, base)

    total_eff = 0
    report = []
    for k, sp in enumerate(spec['slides'], 1):
        t = sp['type']
        if t not in TYPES:
            raise SystemExit('第 %d 页：未知页型 %r，可用 %s' % (k, t, sorted(TYPES)))
        s = prs.slides[k - 1] if k <= len(prs.slides) else None
        tl = Timeline()
        slide = TYPES[t](prs, None, sp, tl, ctx)
        tl.attach(slide._element)
        report.append((k, t, len(tl)))
        total_eff += len(tl)

    os.makedirs(os.path.dirname(os.path.abspath(a.out)) or '.', exist_ok=True)
    prs.save(a.out)
    na = patch_audio(a.out, ctx.audio_parts)
    nm = white_master(a.out)
    print('生成 %d 页 / %d 条效果 -> %s' % (len(report), total_eff, a.out), flush=True)
    for k, t, n in report:
        print('  %2d %-9s eff=%d' % (k, t, n), flush=True)
    print('audio patches=%d  master white patched=%d' % (na, nm), flush=True)
    return 0


if __name__ == '__main__':
    sys.exit(main())