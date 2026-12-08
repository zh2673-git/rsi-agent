#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""md -> 单文件 HTML（spoken-lens 交付层）

只做排版，不改写：正文句子集合必须是输入 md 的子集。零依赖、零外链、零 CDN。

用法:
    python scripts/render_html.py <input.md> [-o <out.html>] [--title T] [--subtitle S]

针对口播产物的三处特化（别的 skill 的通用渲染器没有）:
  1. `【原】/【接】/【★】` 三个来源标记 → 行内徽标，一眼看出哪句不是他的话
  2. `## 提词卡` 一节 → 录音时用的大字版（打印也会单独起页）
  3. `论点 / 论据 / 支撑` 三种行首标记 → 议论文骨架的分层样式
"""

from __future__ import annotations

import argparse
import datetime as _dt
import html as _html
import re
import sys
from pathlib import Path

# ---------------- 行内 ----------------

def inline(t: str) -> str:
    t = _html.escape(t, quote=False)
    t = re.sub(r"`([^`]+)`", r"<code>\1</code>", t)
    t = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", t)
    t = re.sub(r"(?<![\w*])\*([^*\n]+)\*(?![\w*])", r"<em>\1</em>", t)
    t = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", r'<a href="\2">\1</a>', t)
    t = re.sub(r"&lt;(https?://[^&]+?)&gt;", r'<a href="\1">\1</a>', t)
    # 来源标记 → 徽标
    for tag, cls in (("【原】", "src src-orig"), ("【接】", "src src-link"), ("【★】", "src src-mine")):
        t = t.replace(tag, '<span class="%s">%s</span>' % (cls, tag))
    return t


def _slug(s: str, used: set) -> str:
    base = re.sub(r"[^\w\u4e00-\u9fff]+", "-", s).strip("-") or "sec"
    sid, i = base, 2
    while sid in used:
        sid = "%s-%d" % (base, i)
        i += 1
    used.add(sid)
    return sid


def _cells(line: str) -> list:
    line = line.strip()
    if line.startswith("|"):
        line = line[1:]
    if line.endswith("|"):
        line = line[:-1]
    return [c.strip() for c in re.split(r"(?<!\\)\|", line)]


SEP_RE = re.compile(r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$")
HEAD_RE = re.compile(r"^(#{1,6})\s+(.*)$")
UL_RE = re.compile(r"^(\s*)[-*+]\s+(.*)$")
OL_RE = re.compile(r"^(\s*)\d+[.)]\s+(.*)$")


def render_md(md: str, used: set) -> tuple:
    """返回 (body_html, toc[(level, id, text)])"""
    out, toc = [], []
    lines = md.replace("\r\n", "\n").split("\n")
    i, n = 0, len(lines)
    in_prompter = False

    while i < n:
        ln = lines[i]
        s = ln.strip()

        if not s:
            i += 1
            continue

        # 分隔线
        if re.match(r"^-{3,}$|^\*{3,}$|^_{3,}$", s):
            out.append("<hr>")
            i += 1
            continue

        # 围栏代码
        if s.startswith("```"):
            j = i + 1
            buf = []
            while j < n and not lines[j].strip().startswith("```"):
                buf.append(lines[j])
                j += 1
            out.append("<pre><code>%s</code></pre>" % _html.escape("\n".join(buf)))
            i = j + 1
            continue

        # 标题
        m = HEAD_RE.match(s)
        if m:
            lvl = len(m.group(1))
            text = m.group(2).strip()
            sid = _slug(text, used)
            if lvl == 1:
                out.append('<h1 class="doc-h1">%s</h1>' % inline(text))
            else:
                if lvl <= 3:
                    toc.append((lvl, sid, text))
                in_prompter = text.replace(" ", "") in ("提词卡", "提词")
                out.append('<h%d id="%s">%s</h%d>' % (lvl, sid, inline(text), lvl))
            i += 1
            continue

        # 表格
        if s.startswith("|") and i + 1 < n and SEP_RE.match(lines[i + 1]):
            head = _cells(s)
            j = i + 2
            rows = []
            while j < n and lines[j].strip().startswith("|"):
                rows.append(_cells(lines[j]))
                j += 1
            th = "".join("<th>%s</th>" % inline(c) for c in head)
            tb = "".join(
                "<tr>%s</tr>" % "".join("<td>%s</td>" % inline(c) for c in r) for r in rows
            )
            out.append("<table><thead><tr>%s</tr></thead><tbody>%s</tbody></table>" % (th, tb))
            i = j
            continue

        # 引用块
        if s.startswith(">"):
            buf = []
            while i < n and lines[i].strip().startswith(">"):
                buf.append(re.sub(r"^\s*>\s?", "", lines[i]))
                i += 1
            inner = render_md("\n".join(buf), set())[0]
            out.append("<blockquote>%s</blockquote>" % inner)
            continue

        # 列表
        if UL_RE.match(ln) or OL_RE.match(ln):
            ordered = bool(OL_RE.match(ln) and not UL_RE.match(ln))
            items = []
            while i < n and (UL_RE.match(lines[i]) or OL_RE.match(lines[i])):
                mm = UL_RE.match(lines[i]) or OL_RE.match(lines[i])
                items.append(inline(mm.group(2).strip()))
                i += 1
            tag = "ol" if ordered else "ul"
            out.append("<%s>%s</%s>" % (tag, "".join("<li>%s</li>" % x for x in items), tag))
            continue

        # 段落（连续非空行）
        buf = []
        while i < n and lines[i].strip() and not HEAD_RE.match(lines[i].strip()) \
                and not lines[i].strip().startswith(("|", ">", "```")) \
                and not UL_RE.match(lines[i]) and not OL_RE.match(lines[i]) \
                and not re.match(r"^-{3,}$", lines[i].strip()):
            buf.append(lines[i].strip())
            i += 1
        para = "<br>".join(inline(x) for x in buf)
        if in_prompter:
            out.append('<p class="prompter">%s</p>' % para)
        elif para.startswith("<strong>论点"):
            out.append('<p class="claim">%s</p>' % para)
        else:
            out.append("<p>%s</p>" % para)

    return "\n".join(out), toc


# ---------------- 壳 ----------------

CSS = r"""
:root{
  --bg:#f6f5f2; --fg:#1d1d1f; --muted:#6b6b70; --line:#e0ded8;
  --card:#fff; --accent:#8a5a2b; --warn:#a63d2f; --ok:#2f6b4f; --mine:#6a4b8a;
  --mono:"Cascadia Mono","JetBrains Mono",Consolas,"Courier New",monospace;
  --serif:"Songti SC","Source Han Serif SC",Georgia,"Times New Roman",serif;
  --sans:-apple-system,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif;
}
@media (prefers-color-scheme: dark){
  :root{ --bg:#15151a; --fg:#e6e6e6; --muted:#9a9aa2; --line:#2c2c34;
         --card:#1c1c22; --accent:#d69a5c; --warn:#e07b6c; --ok:#6fbf94; --mine:#b096d6; }
}
html[data-theme="dark"]{ --bg:#15151a; --fg:#e6e6e6; --muted:#9a9aa2; --line:#2c2c34;
  --card:#1c1c22; --accent:#d69a5c; --warn:#e07b6c; --ok:#6fbf94; --mine:#b096d6; }
html[data-theme="light"]{ --bg:#f6f5f2; --fg:#1d1d1f; --muted:#6b6b70; --line:#e0ded8;
  --card:#fff; --accent:#8a5a2b; --warn:#a63d2f; --ok:#2f6b4f; --mine:#6a4b8a; }
*{box-sizing:border-box}
body{margin:0; background:var(--bg); color:var(--fg);
  font-family:var(--serif); font-size:16.5px; line-height:1.8;
  -webkit-font-smoothing:antialiased;}
.wrap{max-width:1180px; margin:0 auto; padding:0 24px 120px;}
header.head{padding:52px 0 26px; border-bottom:1px solid var(--line); margin-bottom:34px;}
header.head h1{font-size:30px; line-height:1.35; margin:0 0 12px; font-weight:600;}
.meta{font-family:var(--sans); font-size:12.5px; color:var(--muted); letter-spacing:.02em;}
.meta span+span::before{content:"·"; margin:0 8px; opacity:.55}
.headrow{display:flex; align-items:flex-start; gap:16px;}
.tools{margin-left:auto; display:flex; gap:8px;}
.tools button{font-family:var(--sans); font-size:12px; color:var(--muted); background:transparent;
  border:1px solid var(--line); border-radius:6px; padding:5px 11px; cursor:pointer;}
.tools button:hover{color:var(--fg); border-color:var(--muted);}
.layout{display:grid; grid-template-columns:210px minmax(0,1fr); gap:48px; align-items:start;}
nav.toc{position:sticky; top:24px; font-family:var(--sans); font-size:12.5px; line-height:1.5;
  border-left:1px solid var(--line); max-height:calc(100vh - 48px); overflow:auto;}
nav.toc a{display:block; color:var(--muted); text-decoration:none; padding:4px 0 4px 13px;
  border-left:2px solid transparent; margin-left:-1px;}
nav.toc a:hover{color:var(--fg);}
nav.toc a.lv3{padding-left:26px; font-size:12px; opacity:.82;}
nav.toc a.on{color:var(--fg); border-left-color:var(--accent); font-weight:600;}
main{min-width:0;}
section.card{background:var(--card); border:1px solid var(--line); border-radius:10px;
  padding:28px 32px 22px; margin:0 0 20px;}
section.card>h2{font-size:19px; margin:0 0 16px; font-weight:600; line-height:1.45;
  padding-bottom:10px; border-bottom:1px solid var(--line);}
h3{font-size:16.5px; margin:26px 0 10px; font-weight:600;}
h4{font-size:14.5px; margin:18px 0 8px; font-weight:600; color:var(--muted);}
p{margin:0 0 13px;}
strong{font-weight:600;}
em{font-style:normal; border-bottom:1px dashed var(--muted);}
h1.doc-h1{display:none;}
blockquote{margin:16px 0; padding:12px 17px; border-left:3px solid var(--accent);
  background:color-mix(in srgb, var(--accent) 6%, transparent);
  color:var(--muted); font-size:15.5px; border-radius:0 6px 6px 0;}
blockquote p:last-child{margin:0;}
blockquote strong{color:var(--fg);}
p.claim{border-left:3px solid var(--warn); padding:2px 0 2px 14px; font-size:17px;
  margin:14px 0 16px;}
table{border-collapse:collapse; width:100%; margin:14px 0 20px; font-size:14.5px;
  font-family:var(--sans); display:block; overflow-x:auto;}
thead th{color:var(--muted); font-weight:600; font-size:12.5px; letter-spacing:.04em; text-align:left;}
th,td{border:1px solid var(--line); padding:9px 12px; vertical-align:top; line-height:1.65;}
tbody tr:nth-child(even){background:color-mix(in srgb, var(--fg) 2.5%, transparent);}
pre{background:color-mix(in srgb, var(--fg) 4%, transparent); border:1px solid var(--line);
  border-radius:8px; padding:16px 18px; overflow-x:auto; margin:16px 0 22px;}
pre code{font-family:var(--mono); font-size:13px; line-height:1.62; white-space:pre; background:none; padding:0;}
code{font-family:var(--mono); font-size:.88em;
  background:color-mix(in srgb, var(--fg) 7%, transparent); padding:1.5px 5px; border-radius:4px;}
ul,ol{margin:0 0 15px; padding-left:22px;}
li{margin:0 0 7px;}
li::marker{color:var(--muted);}
hr{border:0; border-top:1px solid var(--line); margin:4px 0 18px;}
/* 来源徽标：这三个是整个交付物的证据层 */
.src{font-family:var(--sans); font-size:11px; letter-spacing:.04em; padding:1px 5px;
  border-radius:4px; vertical-align:1.5px; border:1px solid currentColor; opacity:.85;}
.src-orig{color:var(--ok);}
.src-link{color:var(--accent);}
.src-mine{color:var(--mine); border-style:dashed;}
/* 提词卡：录音时离屏幕远，字要大、行距要松 */
p.prompter{font-size:21px; line-height:2.05; margin:0 0 18px;}
/* 打印：提词卡单独起页，其余去掉卡片壳 */
@media print{
  :root{--bg:#fff;--fg:#000;--card:#fff;--line:#bbb;--muted:#555;}
  body{font-size:10.5pt;}
  .wrap{max-width:none; padding:0;}
  nav.toc,.tools{display:none;}
  .layout{display:block;}
  section.card{border:0; border-radius:0; padding:0 0 10pt; margin:0 0 12pt;}
  section.card>h2{break-after:avoid;}
  p.prompter{font-size:15pt; line-height:1.9; break-inside:avoid;}
  pre,table,blockquote{break-inside:avoid;}
  a{color:inherit; text-decoration:none;}
}
@media (max-width:900px){
  .layout{grid-template-columns:1fr; gap:0;}
  nav.toc{display:none;}
  section.card{padding:20px 16px;}
  header.head{padding-top:30px;}
}
"""

JS = r"""
(function(){
  var root=document.documentElement;
  var saved=null; try{saved=localStorage.getItem('sl-theme');}catch(e){}
  if(saved) root.setAttribute('data-theme',saved);
  var btn=document.getElementById('themebtn');
  if(btn) btn.addEventListener('click',function(){
    var cur=root.getAttribute('data-theme');
    if(!cur) cur=window.matchMedia('(prefers-color-scheme: dark)').matches?'dark':'light';
    var nxt=cur==='dark'?'light':'dark';
    root.setAttribute('data-theme',nxt);
    try{localStorage.setItem('sl-theme',nxt);}catch(e){}
    btn.textContent = nxt==='dark'?'☾ 暗':'☀ 亮';
  });
  var links=[].slice.call(document.querySelectorAll('nav.toc a'));
  var targets=links.map(function(a){return document.getElementById(decodeURIComponent(a.hash.slice(1)));});
  if(!('IntersectionObserver' in window)) return;
  var io=new IntersectionObserver(function(es){
    es.forEach(function(e){
      if(!e.isIntersecting) return;
      var i=targets.indexOf(e.target);
      links.forEach(function(l){l.classList.remove('on');});
      if(i>=0) links[i].classList.add('on');
    });
  },{rootMargin:'-10% 0px -80% 0px'});
  targets.forEach(function(t){ if(t) io.observe(t); });
})();
"""


def build(md_text: str, title: str, subtitle: str, src_name: str) -> str:
    used = set()
    body, toc = render_md(md_text, used)
    # 一级分区：按 h2 切 <section class="card">
    parts = re.split(r'(?=<h2 id=")', body)
    chunks = []
    for p in parts:
        if p.startswith('<h2 id="'):
            chunks.append('<section class="card">%s</section>' % p)
        elif p.strip():
            chunks.append('<section class="card plate">%s</section>' % p)
    main_html = "\n".join(chunks)
    tochtml = "".join(
        '<a class="lv%d" href="#%s">%s</a>' % (lvl, sid, _html.escape(txt))
        for lvl, sid, txt in toc if lvl == 2
    )
    meta = '<div class="meta"><span>spoken-lens</span><span>%s</span><span>渲染 %s</span></div>' % (
        _html.escape(src_name), _dt.datetime.now().strftime("%Y-%m-%d %H:%M"))
    sub = '<div class="meta"><span>%s</span></div>' % _html.escape(subtitle) if subtitle else ""
    return (
        '<!DOCTYPE html>\n<html lang="zh-CN">\n<head>\n<meta charset="utf-8">\n'
        '<meta name="viewport" content="width=device-width, initial-scale=1">\n'
        "<title>%s</title>\n<style>%s</style>\n</head>\n<body>\n<div class=\"wrap\">\n"
        '<header class="head">\n  <div class="headrow">\n    <div style="flex:1;min-width:0">\n'
        "      <h1>%s</h1>\n      %s\n      %s\n    </div>\n"
        '    <div class="tools"><button id="themebtn" type="button">☾ 暗</button></div>\n'
        "  </div>\n</header>\n<div class=\"layout\">\n"
        '<nav class="toc"><div style="padding:0 0 8px 13px;color:var(--muted);'
        'letter-spacing:.08em;font-size:11px">目录</div>%s</nav>\n'
        "<main>\n%s\n<footer style=\"margin-top:48px;padding-top:20px;"
        'border-top:1px solid var(--line);font-family:var(--sans);font-size:12px;'
        'color:var(--muted);line-height:1.9">本页由 <code>scripts/render_html.py</code> '
        "从 markdown 纯排版渲染——只换壳，不改写、不新增、不润色任何一条判断。<br>"
        "来源徽标：<span class=\"src src-orig\">【原】</span> 原话一字未改 · "
        "<span class=\"src src-link\">【接】</span> AI 接的过渡或解释 · "
        "<span class=\"src src-mine\">【★】</span> 原话里没有、后补的（换不掉就删）。</footer>\n"
        "</main>\n</div>\n</div>\n<script>%s</script>\n</body>\n</html>\n"
    ) % (_html.escape(title), CSS, _html.escape(title), sub, meta, tochtml, main_html, JS)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("src")
    ap.add_argument("-o", "--out")
    ap.add_argument("--title")
    ap.add_argument("--subtitle", default="")
    a = ap.parse_args()
    p = Path(a.src)
    text = p.read_text(encoding="utf-8")
    title = a.title
    if not title:
        m = re.search(r"^#\s+(.*)$", text, re.M)
        title = m.group(1).strip() if m else p.stem
    out = Path(a.out) if a.out else p.with_suffix(".html")
    out.write_text(build(text, title, a.subtitle, p.name), encoding="utf-8")
    print("%s -> %s (%d B)" % (p.name, out.name, out.stat().st_size))
    return 0


if __name__ == "__main__":
    sys.exit(main())
