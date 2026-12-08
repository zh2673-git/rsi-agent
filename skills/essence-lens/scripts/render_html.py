#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""md -> 单文件 HTML（essence-lens 交付层）

只做排版，不改写文本：正文句子集合必须是输入 md 的子集。
零外链、零 CDN、零第三方前端依赖。

用法:
    python scripts/render_html.py <input.md> [-o <output.html>] [--title T] [--subtitle S]

设计约束（见 references/04-画面形态与HTML交付.md）:
  - 视觉只三档强度: 正文 / 弱(--muted) / 强(单点高亮, 每屏最多一处)
  - 颜色只标状态(unverified / 已失效 / 关键一环), 不用来表达重要程度
  - ASCII 环图原样等宽保留, 不重排、不折行
"""
from __future__ import annotations

import argparse
import datetime as _dt
import html
import re
import sys
from pathlib import Path

try:
    import markdown
except ImportError:  # pragma: no cover
    sys.exit("需要 markdown 库: pip install markdown")

MD_EXTENSIONS = ["tables", "fenced_code", "sane_lists", "attr_list", "nl2br"]
STATUS_RE = re.compile(r"^状态[:：]\s*(.+)$", re.M)

CSS = r"""
:root{
  --bg:#f6f5f2; --fg:#1d1d1f; --muted:#6b6b70; --line:#e0ded8;
  --card:#fff; --accent:#8a5a2b; --warn:#a63d2f; --ok:#2f6b4f;
  --mono:"Cascadia Mono","JetBrains Mono",Consolas,"Courier New",monospace;
  --serif:"Songti SC","Source Han Serif SC",Georgia,"Times New Roman",serif;
  --sans:-apple-system,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif;
}
@media (prefers-color-scheme: dark){
  :root{ --bg:#15151a; --fg:#e6e6e6; --muted:#9a9aa2; --line:#2c2c34;
         --card:#1c1c22; --accent:#d69a5c; --warn:#e07b6c; --ok:#6fbf94; }
}
html[data-theme="dark"]{
  --bg:#15151a; --fg:#e6e6e6; --muted:#9a9aa2; --line:#2c2c34;
  --card:#1c1c22; --accent:#d69a5c; --warn:#e07b6c; --ok:#6fbf94;
}
html[data-theme="light"]{
  --bg:#f6f5f2; --fg:#1d1d1f; --muted:#6b6b70; --line:#e0ded8;
  --card:#fff; --accent:#8a5a2b; --warn:#a63d2f; --ok:#2f6b4f;
}
*{box-sizing:border-box}
body{
  margin:0; background:var(--bg); color:var(--fg);
  font-family:var(--serif); font-size:16.5px; line-height:1.78;
  -webkit-font-smoothing:antialiased;
}
.wrap{max-width:1180px; margin:0 auto; padding:0 24px 120px;}
/* ---------- 头 ---------- */
header.head{
  padding:56px 0 28px; border-bottom:1px solid var(--line); margin-bottom:36px;
}
header.head h1{
  font-size:31px; line-height:1.35; margin:0 0 12px; font-weight:600; letter-spacing:.01em;
}
.meta{font-family:var(--sans); font-size:12.5px; color:var(--muted); letter-spacing:.02em;}
.meta span+span::before{content:"·"; margin:0 8px; opacity:.55}
.badge{
  display:inline-block; font-family:var(--sans); font-size:11.5px; letter-spacing:.06em;
  padding:2px 9px; border-radius:999px; border:1px solid var(--warn); color:var(--warn);
  vertical-align:2px;
}
.tools{margin-left:auto; display:flex; gap:8px;}
.tools button{
  font-family:var(--sans); font-size:12px; color:var(--muted); background:transparent;
  border:1px solid var(--line); border-radius:6px; padding:5px 11px; cursor:pointer;
}
.tools button:hover{color:var(--fg); border-color:var(--muted);}
.headrow{display:flex; align-items:flex-start; gap:16px;}
/* ---------- 布局 ---------- */
.layout{display:grid; grid-template-columns:224px minmax(0,1fr); gap:52px; align-items:start;}
nav.toc{
  position:sticky; top:24px; font-family:var(--sans); font-size:12.5px; line-height:1.5;
  border-left:1px solid var(--line); padding-left:0; max-height:calc(100vh - 48px); overflow:auto;
}
nav.toc a{
  display:block; color:var(--muted); text-decoration:none; padding:4px 0 4px 13px;
  border-left:2px solid transparent; margin-left:-1px;
}
nav.toc a:hover{color:var(--fg);}
nav.toc a.lv3{padding-left:28px; font-size:12px; opacity:.82;}
nav.toc a.on{color:var(--fg); border-left-color:var(--accent); font-weight:600;}
/* ---------- 卡片 ---------- */
main{min-width:0;}
section.card{
  background:var(--card); border:1px solid var(--line); border-radius:10px;
  padding:30px 34px 26px; margin:0 0 22px;
}
section.card>h2{
  font-size:20px; margin:0 0 20px; font-weight:600; line-height:1.4;
  padding-bottom:11px; border-bottom:1px solid var(--line);
}
h3{font-size:16.5px; margin:30px 0 12px; font-weight:600; color:var(--fg);}
h3:first-of-type{margin-top:20px;}
h4{font-size:15px; margin:22px 0 10px; font-weight:600; color:var(--muted);}
p{margin:0 0 14px;}
strong{font-weight:600; color:var(--fg);}
/* 弱档: 引文/说明 */
blockquote{
  margin:18px 0; padding:13px 18px; border-left:3px solid var(--accent);
  background:color-mix(in srgb, var(--accent) 6%, transparent);
  color:var(--muted); font-size:15.5px; border-radius:0 6px 6px 0;
}
blockquote p:last-child{margin:0;}
/* 强档: 单点高亮, 每屏最多一处 */
mark{background:color-mix(in srgb, var(--accent) 20%, transparent); color:inherit;
     padding:1px 4px; border-radius:3px;}
/* ---------- 表格 ---------- */
table{border-collapse:collapse; width:100%; margin:16px 0 22px; font-size:14.5px;
      font-family:var(--sans); display:block; overflow-x:auto;}
thead th{background:transparent; color:var(--muted); font-weight:600; font-size:12.5px;
         letter-spacing:.04em; text-align:left;}
th,td{border:1px solid var(--line); padding:9px 12px; vertical-align:top; line-height:1.62;}
tbody tr:nth-child(even){background:color-mix(in srgb, var(--fg) 2.5%, transparent);}
/* ---------- 环图 / 代码 ---------- */
pre{
  background:color-mix(in srgb, var(--fg) 4%, transparent);
  border:1px solid var(--line); border-radius:8px;
  padding:18px 20px; overflow-x:auto; margin:18px 0 24px;
}
pre code{
  font-family:var(--mono); font-size:13px; line-height:1.62; white-space:pre;
  color:var(--fg); background:none; padding:0;
}
code{
  font-family:var(--mono); font-size:.88em; background:color-mix(in srgb, var(--fg) 7%, transparent);
  padding:1.5px 5px; border-radius:4px;
}
/* ---------- 列表 ---------- */
ul,ol{margin:0 0 16px; padding-left:22px;}
li{margin:0 0 8px;}
li::marker{color:var(--muted);}
hr{border:0; border-top:1px solid var(--line); margin:0;}
/* 首段（状态说明）不强加标题，弱化处理 */
section.card.plate{border-style:dashed; background:color-mix(in srgb, var(--fg) 2%, var(--card));}
section.card.plate p{font-family:var(--sans); font-size:14px; color:var(--muted); margin:0;}
section.card.plate p code{font-size:.9em;}
/* ---------- 页脚 ---------- */
footer.foot{
  margin-top:56px; padding-top:22px; border-top:1px solid var(--line);
  font-family:var(--sans); font-size:12px; color:var(--muted); line-height:1.9;
}
/* ---------- 打印 ---------- */
@media print{
  :root{--bg:#fff;--fg:#000;--card:#fff;--line:#bbb;--muted:#555;}
  body{font-size:10.5pt;}
  .wrap{max-width:none; padding:0;}
  nav.toc,.tools{display:none;}
  .layout{display:block;}
  section.card{border:0; border-radius:0; padding:0 0 12pt; margin:0 0 14pt;
               break-inside:auto; page-break-inside:auto;}
  section.card>h2{break-after:avoid;}
  pre,table{break-inside:avoid;}
  a{color:inherit; text-decoration:none;}
}
@media (max-width:900px){
  .layout{grid-template-columns:1fr; gap:0;}
  nav.toc{display:none;}
  section.card{padding:22px 18px;}
  header.head{padding-top:32px;}
}
"""

JS = r"""
(function(){
  var root=document.documentElement;
  var saved=null; try{saved=localStorage.getItem('el-theme');}catch(e){}
  if(saved) root.setAttribute('data-theme',saved);
  var btn=document.getElementById('themebtn');
  if(btn) btn.addEventListener('click',function(){
    var cur=root.getAttribute('data-theme');
    if(!cur) cur=window.matchMedia('(prefers-color-scheme: dark)').matches?'dark':'light';
    var nxt=cur==='dark'?'light':'dark';
    root.setAttribute('data-theme',nxt);
    try{localStorage.setItem('el-theme',nxt);}catch(e){}
    btn.textContent = nxt==='dark'?'☾ 暗':'☀ 亮';
  });
  // 目录高亮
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


def slug(text: str, used: set[str]) -> str:
    s = re.sub(r"<[^>]+>", "", text)
    s = re.sub(r"[^\w\u4e00-\u9fff-]+", "-", s.strip()).strip("-")
    s = s or "sec"
    base, i = s, 2
    while s in used:
        s = f"{base}-{i}"
        i += 1
    used.add(s)
    return s


def strip_frontmatter(md_text: str) -> tuple[str, dict]:
    """剥离 YAML frontmatter，返回 (正文, 元数据)。"""
    meta: dict = {}
    m = re.match(r"^---\s*\n(.*?)\n---\s*\n", md_text, re.S)
    if not m:
        return md_text, meta
    for line in m.group(1).splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            meta[k.strip()] = v.strip()
    return md_text[m.end():], meta


def build(md_text: str, title: str | None, subtitle: str | None, source: str) -> str:
    md_text, fm = strip_frontmatter(md_text)
    used: set[str] = set()
    heads: list[tuple[int, str, str]] = []

    def grab(m: re.Match) -> str:
        level, inner = int(m.group(1)), m.group(2)
        sid = slug(inner, used)
        heads.append((level, inner, sid))
        return f'<h{level} id="{sid}">{inner}</h{level}>'

    body_md = md_text
    # 首行大标题抽出，单独放 header
    m_title = re.match(r"^\s*#\s+(.+?)\s*$", body_md, re.M)
    doc_title = title
    if m_title and not title:
        doc_title = re.sub(r"\s+", " ", m_title.group(1)).strip()
    if m_title:
        body_md = body_md[: m_title.start()] + body_md[m_title.end():]

    body_md = re.sub(r"^##\s+(.+?)\s*$", lambda m: "## " + m.group(1), body_md, flags=re.M)
    body_html = markdown.markdown(body_md, extensions=MD_EXTENSIONS)
    body_html = re.sub(r"<h([23])>(.+?)</h\1>", grab, body_html, flags=re.S)

    # 按 h2 切卡片
    parts = re.split(r'(?=<h2 id=")', body_html)
    cards: list[str] = []
    for p in parts:
        if not p.strip():
            continue
        p = re.sub(r"<hr\s*/?>\s*$", "", p.rstrip())  # 分节线已由卡片边框表达
        if p.lstrip().startswith("<h2"):
            cards.append(f'<section class="card">{p}</section>')
        else:
            cards.append(f'<section class="card plate">{p}</section>')
    body_final = "\n".join(cards) if cards else body_html

    toc = "\n".join(
        f'<a class="lv{lvl}" href="#{sid}">{html.escape(re.sub(r"<[^>]+>", "", inner))}</a>'
        for lvl, inner, sid in heads if lvl in (2, 3)
    )

    status = STATUS_RE.search(md_text)
    badge = ""
    if status:
        raw = status.group(1).strip()
        m_code = re.match(r"`([^`]+)`", raw)      # 状态行通常以 `unverified` 打头
        tok = m_code.group(1) if m_code else raw
        tok = re.split(r"[。．.，,;；\s]", tok.strip("`. "))[0].strip()
        if tok and len(tok) <= 18:
            badge = f'<span class="badge">{html.escape(tok)}</span>'

    now = _dt.datetime.now().strftime("%Y-%m-%d %H:%M")
    t = html.escape(doc_title or "本质透镜")
    sub = f'<div class="meta"><span>{html.escape(subtitle)}</span></div>' if subtitle else ""

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{t}</title>
<style>{CSS}</style>
</head>
<body>
<div class="wrap">
<header class="head">
  <div class="headrow">
    <div style="flex:1;min-width:0">
      <h1>{t} {badge}</h1>
      {sub}
      <div class="meta"><span>essence-lens</span><span>源文件 {html.escape(source)}</span><span>渲染 {now}</span></div>
    </div>
    <div class="tools"><button id="themebtn" type="button">☾ 暗</button></div>
  </div>
</header>
<div class="layout">
<nav class="toc"><div style="padding:0 0 8px 13px;color:var(--muted);letter-spacing:.08em;font-size:11px">目录</div>{toc}</nav>
<main>
{body_final}
<footer class="foot">
  本页由 <code>scripts/render_html.py</code> 从 markdown 纯排版渲染——只换壳，不改写、不新增、不润色任何一条判断。<br>
  透镜自身的结论状态见文中标注；页面样式分档只用三档（正文／弱／强），强档每屏最多一处。
</footer>
</main>
</div>
</div>
<script>{JS}</script>
</body>
</html>
"""


def _sentences(html_text: str) -> set[str]:
    """粗糙但够用的句子集：去标签、按中日文句读切、去空白。"""
    txt = re.sub(r"<(script|style)[^>]*>.*?</\1>", " ", html_text, flags=re.S | re.I)
    txt = re.sub(r"<[^>]+>", "\n", txt)
    txt = html.unescape(txt)
    out: set[str] = set()
    for piece in re.split(r"[\n。！？!?；;]", txt):
        s = re.sub(r"\s+", "", piece).strip("-—·|`*")
        if len(s) >= 8:
            out.add(s)
    return out


def verify_subset(md_text: str, html_text: str, tol: float = 0.02) -> int:
    """机检『只换壳不生长』：<main> 正文句子集应几乎全落在 md 句子集里。

    页面 chrome（header / 目录 / 页脚 / 主题按钮）不参与比对——那是壳，本来就不在 md 里。
    """
    m = re.search(r"<main>(.*?)<footer", html_text, flags=re.S)
    body = m.group(1) if m else html_text
    md_set = _sentences(markdown.markdown(md_text, extensions=MD_EXTENSIONS))
    md_set |= _sentences(md_text)
    ht_set = _sentences(body)
    if not ht_set:
        print("VERIFY: 空页面")
        return 1
    extra = [s for s in ht_set if s not in md_set and not any(s in m or m in s for m in md_set)]
    ratio = len(extra) / len(ht_set)
    print(f"VERIFY: 正文句子 {len(ht_set)} / 溢出 {len(extra)} ({ratio:.2%})")
    for s in extra[:12]:
        print("  + ", s[:90])
    if ratio > tol:
        print(f"FAIL: 溢出超过 {tol:.0%}，渲染过程有新增内容")
        return 1
    print("OK: 只换壳")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="markdown → 单文件 HTML")
    ap.add_argument("input")
    ap.add_argument("-o", "--output")
    ap.add_argument("--title")
    ap.add_argument("--subtitle")
    ap.add_argument("--no-verify", action="store_true", help="跳过『只换壳』机检")
    ap.add_argument("--verify-only", action="store_true",
                    help="不重新渲染，只校验已有的 -o 文件是否只换壳（手改 HTML 就用这个查）")
    a = ap.parse_args()

    src = Path(a.input)
    if not src.is_file():
        sys.exit(f"找不到: {src}")
    md_text = src.read_text(encoding="utf-8")
    out = Path(a.output) if a.output else src.with_suffix(".html")
    if not a.verify_only:
        out.parent.mkdir(parents=True, exist_ok=True)
        page = build(md_text, a.title, a.subtitle, src.as_posix())
        out.write_text(page, encoding="utf-8")
        print(f"OK {out}  ({out.stat().st_size} bytes)")
    else:
        if not out.is_file():
            sys.exit(f"找不到待校验的 HTML: {out}")
        page = out.read_text(encoding="utf-8")
        print(f"VERIFY-ONLY {out}")
    if not a.no_verify:
        return verify_subset(md_text, page)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
