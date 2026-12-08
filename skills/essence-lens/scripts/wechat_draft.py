#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""公众号发布件生成器：Markdown 成稿 → 图片 + 内联样式 HTML → 草稿箱。

## 这个脚本存在的理由

`scripts/publish.py` 的 `WeChatAdapter` 能调 `draft/add`，但它是**通用分发引擎**，
不知道公众号的三个硬约束。直接用它会静默降级成"能进后台但排版是裸的"：

1. `content` 里的图片 URL **必须**来自 `cgi-bin/media/uploadimg`。
   外部 URL / 本地路径会被后台过滤 —— 图直接消失，接口不报错。
2. `article_type=news` 时 `thumb_media_id` **必填**，且必须是**永久** MediaID
   （走 `material/add_material`）。缺它 `draft/add` 必失败。
3. 封面会被裁成 `2.35:1` 和 `1:1` 两种比例，**同一张图**裁两次。
   所以字必须落在中央正方形里，否则 1:1 封面把头两个字切掉。

本脚本把这三件事做实，并把"缺凭证"变成一个明确的、可执行的前置动作，
而不是一个 catch 之后打印 `error` 的 except。

## 两条路线，一条安全边界

- `build`（缺省，不需要任何凭证）：渲染封面 + 正文卡片 → 生成 `preview.html`
  与 `payload.json`。这一步的全部目的是**让人先看见成品长什么样**。
- `send --apply`：取 token → 逐图 `uploadimg` → 封面换永久 MediaID → `draft/add`。
  只进草稿箱，**不调 `freepublish/submit`**（发布不可撤回，必须人点）。

凭证从 `config/publish.json` 读，只读不写；日志里只有 `secret_set: true`，
任何异常信息都过一遍 `_redact()`。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent                      # 技能工作区根
# rsi-agent 根：<rsi>/skills/<skill>/scripts/x.py → parents[3]
RSI_ROOT = HERE.parents[2] if len(HERE.parents) >= 3 else ROOT

# 平台契约层在仓库根 scripts/wechat_api.py —— 归属 content-publish（它负责连接平台）。
# 本文件只管"把一篇稿子变成公众号能收的东西"：版式、图片、自检、校验。
sys.path.insert(0, str(RSI_ROOT / "scripts"))
try:
    import wechat_api as wxapi
except ImportError as _e:      # pragma: no cover
    raise SystemExit(
        f"找不到平台契约层 scripts/wechat_api.py：{_e}\n"
        "→ 它是 content-publish 的可执行部分，与 scripts/publish.py 同级；"
        "确认仓库完整后再跑")

OUT = ROOT / "outputs" / "wechat"     # 历史产物位置；新产物按稿件分目录，见 out_dir()
API = wxapi.API


def out_dir(md: Path) -> Path:
    """每篇稿子一个产物目录。

    为什么必须分开：`img/card-*.png` 的文件名是固定的（card-loop.png …），
    两篇稿子共用一个目录时，第二篇只跑 `send` 忘了先 `build`，
    就会把第一篇的卡片图配到第二篇正文里 —— 页面完全正常，只有作者本人能发现图不对。
    这种错没有任何自动检查能补救，只能靠"目录即归属"从物理上排除。
    """
    return OUT / md.stem

FONT = '"Microsoft YaHei", "PingFang SC", "Hiragino Sans GB", sans-serif'
SERIF = '"Source Han Serif SC", "Songti SC", "SimSun", serif'

# 平台硬限（2026-11 从官方 draft/add 文档核到，见 outputs/wechat/api-constraints.md）
# 硬限的唯一真相在 wechat_api（平台契约层）；这里只做别名，
# 避免两处各写一份常量、然后慢慢漂移成两个不同的数。
LIM_TITLE = wxapi.LIM_TITLE
LIM_AUTHOR = wxapi.LIM_AUTHOR
LIM_DIGEST = wxapi.LIM_DIGEST
LIM_CONTENT_CHARS = wxapi.LIM_CONTENT_CHARS
LIM_CONTENT_BYTES = wxapi.LIM_CONTENT_BYTES
LIM_UPLOADIMG_BYTES = wxapi.LIM_UPLOADIMG_BYTES
LIM_THUMB_BYTES = wxapi.LIM_THUMB_BYTES


# ── 脱敏 ─────────────────────────────────────────────────────────────────────

_SECRET_KEYS = ("secret", "token", "appsecret", "app_secret", "password", "cookie")


# 脱敏与配置的实现在 scripts/wechat_api.py（与 publish.py 共用同一份）。

_redact = wxapi.redact


def config_candidates() -> list[Path]:
    return wxapi.config_candidates(RSI_ROOT, ROOT)


def load_wechat_cfg() -> tuple[dict, Path | None]:
    return wxapi.load_wechat_cfg(RSI_ROOT, ROOT)


# ── 卡片版式 ─────────────────────────────────────────────────────────────────
# 每张卡片是一个独立 HTML 片段。为什么不用文生图：图里全是必须读准的中文判断句，
# 文生图会糊字错字 —— 那等于把论点交给一个会写错字的工具。

_CSS = f"""
* {{ margin:0; padding:0; box-sizing:border-box; }}
body {{ font-family:{FONT}; background:#FAF8F5; color:#1A1A1A; -webkit-font-smoothing:antialiased; }}
.card {{ width:1080px; padding:72px 80px 64px; background:#FAF8F5; position:relative; }}
.kicker {{ font-size:22px; letter-spacing:.32em; color:#B4472F; font-weight:600; margin-bottom:30px; }}
.h1 {{ font-size:46px; font-weight:700; line-height:1.34; letter-spacing:.01em; }}
.sub {{ font-size:24px; color:#6B635A; line-height:1.7; margin-top:18px; }}
.rule {{ height:2px; background:#1A1A1A; opacity:.14; margin:38px 0; }}
.chain {{ display:flex; flex-direction:column; }}
.node {{ display:flex; align-items:baseline; gap:22px; padding:16px 0; }}
.idx {{ font-family:{SERIF}; font-size:20px; color:#B4472F; min-width:44px; font-weight:600; }}
.nm {{ font-size:36px; font-weight:600; }}
.desc {{ font-size:23px; color:#6B635A; margin-left:auto; text-align:right; max-width:520px; line-height:1.5; }}
.arrow {{ font-size:20px; color:#B8B0A6; padding-left:44px; line-height:1; }}
.hl .nm {{ color:#B4472F; }}
.hl {{ background:#F2EDE4; border-radius:10px; padding:16px 18px; margin:2px 0; }}
.cols {{ display:flex; gap:26px; margin-top:8px; }}
.col {{ flex:1; background:#FFFFFF; border:1px solid #E4DDD2; border-radius:14px; padding:30px 28px; }}
.col h4 {{ font-size:27px; font-weight:700; margin-bottom:6px; }}
.col .tag {{ font-size:19px; letter-spacing:.16em; color:#8A8076; margin-bottom:20px; }}
.col ul {{ list-style:none; }}
.col li {{ font-size:24px; line-height:1.85; color:#2B2B2B; }}
.col.good {{ border-color:#B4472F; }}
.col.good h4 {{ color:#B4472F; }}
.split {{ text-align:center; font-size:22px; color:#8A8076; letter-spacing:.2em; margin:26px 0 4px; }}
.foot {{ margin-top:40px; font-size:23px; color:#6B635A; line-height:1.7; border-left:3px solid #B4472F; padding-left:20px; }}
.big {{ font-size:44px; font-weight:700; line-height:1.4; }}
.vs {{ display:flex; gap:26px; }}
.vs .col {{ padding:34px 30px; }}
.vs .lab {{ font-size:40px; font-weight:700; margin-bottom:8px; }}
.chainline {{ font-size:24px; color:#6B635A; line-height:1.9; }}
"""


def card_loop() -> str:
    rows = [
        ("01", "身体受约束", "会疼、会缺、会死", False),
        ("02", "评价（感性）", "来不及解释，先落在身体上", False),
        ("03", "延迟", "把反应往后压", False),
        ("04", "外化", "搬到一个不随你变的地方", True),
        ("05", "规范", "外化物攒成可对照的公共物", False),
        ("06", "重编程", "回头改写第 02 步的评价", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">顺序是锁死的</div>
  <div class="h1">第一个出现的，不可能是理性</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">抽掉第 04 步，第 03 步就没有地方存放，回路当场断掉 —— 所以外化的第一功能不是表达，是<b>存放</b>。</div>
</div>"""


def card_two_steps() -> str:
    return f"""<div class="card">
  <div class="kicker">外化之后的第二件事</div>
  <div class="h1">说出来了，只完成一半</div>
  <div class="rule"></div>
  <div class="chainline">第一步 · 脱钩　载体一旦存在，就独立于你此刻的状态。你说完就变了，纸上的没变。<br>
  第二步 · 对照　别人拿你写的东西，去和另一个人写的东西，放在一起看。</div>
  <div class="split">同 一 个 外 化 ， 两 种 长 法</div>
  <div class="cols">
    <div class="col">
      <h4>只走第一步</h4>
      <div class="tag">能传得很广</div>
      <ul><li>教条</li><li>传说</li><li>祖师语录</li></ul>
      <div class="tag" style="margin-top:18px;margin-bottom:0">不能被纠正</div>
    </div>
    <div class="col good">
      <h4>走完两步</h4>
      <div class="tag">能被现实打脸</div>
      <ul><li>科学</li><li>法律</li><li>复式记账</li></ul>
      <div class="tag" style="margin-top:18px;margin-bottom:0">于是才累积</div>
    </div>
  </div>
</div>"""


def card_idle() -> str:
    return f"""<div class="card">
  <div class="kicker">两种空转</div>
  <div class="h1">不是两种病，是同一条回路断在不同位置</div>
  <div class="rule"></div>
  <div class="cols">
    <div class="col">
      <h4>理性空转</h4>
      <div class="tag">断在「对照」</div>
      <ul><li>论证严密、层层递进</li><li>身体里一点反应都没有</li><li>形式自洽，没有验收</li></ul>
    </div>
    <div class="col">
      <h4>感性空转</h4>
      <div class="tag">断在「延迟」</div>
      <ul><li>强度极高、完全说不出</li><li>因此从不被修正</li><li>不是更真，只是更闭</li></ul>
    </div>
  </div>
  <div class="foot">所以你不是理性太多、或者感性太多。你是某一环断了，另一环在替它转。</div>
</div>"""


def card_shame() -> str:
    return f"""<div class="card">
  <div class="kicker">一个当场就能验的</div>
  <div class="h1">羞和罪，看上去是一对</div>
  <div class="sub">其实是两件不同的事 —— 断点不同，身体里的方向也相反。</div>
  <div class="rule"></div>
  <div class="vs">
    <div class="col">
      <div class="lab">羞</div>
      <div class="tag">他者回认失败</div>
      <ul><li>怕被看见，想消失</li><li>你说出去的自己，没人接</li><li>被<b>人</b>看穿</li></ul>
    </div>
    <div class="col">
      <div class="lab">罪</div>
      <div class="tag">内部对账失败</div>
      <ul><li>觉得欠了什么，想补</li><li>你自己和自己对不上</li><li>被<b>自己</b>看见</li></ul>
    </div>
  </div>
  <div class="foot">当众被人指出你错了，先出来的是羞；深夜独自想起你做过的事，先出来的是罪。</div>
</div>"""


def card_self_two() -> str:
    return f"""<div class="card">
  <div class="kicker">抽掉测试</div>
  <div class="h1">自我只需要两件东西</div>
  <div class="sub">抽掉任何一件，它就退化成另一个东西 —— 而且这两件都不是「内容」。</div>
  <div class="rule"></div>
  <div class="vs">
    <div class="col">
      <div class="lab">一</div>
      <div class="tag">跨时认同</div>
      <ul><li>昨天的你和今天的你，得是同一个</li><li>抽掉：每天醒来都是新人</li><li>没有「我」能承接任何承诺</li></ul>
    </div>
    <div class="col">
      <div class="lab">二</div>
      <div class="tag">内外划界</div>
      <ul><li>有些是你做的，有些是发生在你身上的</li><li>抽掉：分不清哪些账该记在自己头上</li><li>不是自我弱，是自我糊了</li></ul>
    </div>
  </div>
  <div class="foot">两个动作：一个把时间接起来，一个把内外分开。<br>所以自我不是一个名词，是两个动词叠在一起。</div>
</div>"""


def card_self_loop() -> str:
    rows = [
        ("01", "身体给界限", "疼在里面，桌子在外面", False),
        ("02", "归属判定", "这是我做的，还是发生在我身上的", False),
        ("03", "痕迹对账", "昨天说的「我是这样的人」，今天还对得上吗", False),
        ("04", "外化", "说出来、写下来、许成承诺、被人记录", False),
        ("05", "他者回认", "别人拿你说的「我」，去对你的话和事", True),
        ("06", "重新划界", "回头改写第 02 步的判定", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">回路断在哪</div>
  <div class="h1">最容易被漏掉的，是最后一步</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">断在第 05 步，回路不会停 —— 它继续转，只是转的东西换了：<br>从「我是谁」换成「我希望我是谁」。这就是自欺。</div>
</div>"""


def card_self_break() -> str:
    return f"""<div class="card">
  <div class="kicker">两种坏法</div>
  <div class="h1">看上去相反，其实同源</div>
  <div class="rule"></div>
  <div class="cols">
    <div class="col">
      <h4>断在对账</h4>
      <div class="tag">连续性没了</div>
      <ul><li>昨天的事接不上</li><li>每次都得重新建立一个「我」</li><li>指称还在，内容每次重来</li></ul>
    </div>
    <div class="col">
      <h4>断在核对</h4>
      <div class="tag">坚固到无法动摇</div>
      <ul><li>没人能拿你的说法去对任何东西</li><li>任何事实都进不来</li><li>这种坚固不叫自我强</li></ul>
    </div>
  </div>
  <div class="foot">都是某一环没接上，于是另一环在替它转 —— 病态不是新分支，是同一条回路断在不同位置。</div>
</div>"""


def card_self_test() -> str:
    return f"""<div class="card">
  <div class="kicker">唯一能被现实判死的一条</div>
  <div class="h1">被夸成另一个人，比被否定更失重</div>
  <div class="rule"></div>
  <div class="chainline">被否定时，你的归属判定还在工作 —— 你知道自己不是那样，有一个东西可以拿来顶。<br><br>
  被夸成另一个人时，回认在热烈地工作，你手里却没有对应的判定可以接。两边对不上，而且没人相信你对不上 —— 因为在他们看来那是夸奖。</div>
  <div class="foot">若实测「被否定永远更痛」，则关键一环不是核对，<br>这一整篇的着力点就得挪。</div>
</div>"""


def card_sys_four() -> str:
    rows = [
        ("01", "耦合", "抽掉：一堆彼此无关的零件 → 退化成一个集合（沙堆）", False),
        ("02", "闭合", "抽掉：从头走到尾，走完就停 → 退化成一个流程", True),
        ("03", "运转", "抽掉：图纸、架构图、说明书 → 退化成一个结构", False),
        ("04", "边界", "抽掉：没有内外之分 → 根本不成立", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">抽掉测试</div>
  <div class="h1">四件东西，抽掉哪一件它就不再是系统</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">前三件断了你都看得见：零件散在地上、机器不响、连吵架的对象都找不到。<br>只有闭合断了是<b>安静</b>的 —— 不报错，只是每转一圈都要人递一次话。</div>
</div>"""


def card_sys_loop() -> str:
    rows = [
        ("01", "内部耦合", "每个部件的输出，正好是另一个的输入", False),
        ("02", "闭合", "转一圈回到自己，中间不需要外面递东西", True),
        ("03", "自由度压缩", "能变的东西变少了，必须服从整体", False),
        ("04", "边界变窄", "大部分变化内部消化，只剩少量接口", False),
        ("05", "外部省注意力", "只看几个口子，不用盯每一个部件", False),
        ("06", "范围变大", "新的复杂度又出来，要求更强的闭合", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">它靠什么转起来</div>
  <div class="h1">边界是闭合的结果，不是画圈的起点</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">冰箱温控、市场价格、细胞，都是这一条 —— 部件完全不同，但都闭合到不需要外部补位。<br>沙子不是：沙粒之间没有耦合，抽掉一粒不影响另一粒，所以它永远是集合。</div>
</div>"""


def card_sys_break() -> str:
    return f"""<div class="card">
  <div class="kicker">两种坏法</div>
  <div class="h1">断点相反，其实是同一个东西的两端</div>
  <div class="rule"></div>
  <div class="cols">
    <div class="col">
      <h4>不闭合</h4>
      <div class="tag">每圈都要人补位</div>
      <ul><li>看起来还在运转</li><li>其实是人扛着它在转</li><li>指标全正常，只有补位的人越来越累</li></ul>
    </div>
    <div class="col">
      <h4>过闭合</h4>
      <div class="tag">外面递不进任何东西</div>
      <ul><li>确实自己转</li><li>只在原来的范围里转</li><li>非常稳定，稳定到改不动</li></ul>
    </div>
  </div>
  <div class="foot">一个是回路没接上，一个是接上了但边界太窄。<br>系统的腐化不写在日志里，它写在操作手册里 —— 手册越来越长，说明要人补的地方越来越多。</div>
</div>"""


def card_sys_test() -> str:
    return f"""<div class="card">
  <div class="kicker">唯一能被现实判死的一条</div>
  <div class="h1">功能翻倍，你不会觉得变好</div>
  <div class="rule"></div>
  <div class="chainline">加了功能、但没让你多记任何东西 —— 在你这里不是变好。<br>
  功能一个没加、但你少记了两件事 —— 你会说它顺手。<br><br>
  评价的标尺是<b>补位次数</b>，不是功能列表。加功能如果同时增加了你要记住的东西，那是净损失 —— 只是这个损失，从来没出现在任何一张功能对比表上。</div>
  <div class="foot">若实测你对功能增加高度敏感、对少补位毫无感觉，<br>则关键一环不是闭合，这一整篇的着力点就得挪。</div>
</div>"""


def card_rule_four() -> str:
    rows = [
        ("01", "条文", "抽掉：习俗、默契、口头约定，照样是规则", False),
        ("02", "惩罚", "抽掉：没人罚的「靠右行驶」仍然是规则", True),
        ("03", "可共同预期", "抽掉：退化成私人习惯、心里发的誓", False),
        ("04", "可被指认", "抽掉：退化成氛围、口号、倡导", True),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">抽掉测试</div>
  <div class="h1">构成只有两件：可共同预期 + 可被指认</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">判据一句话：能不能指到<b>具体的人、具体的那一下</b>。<br>指不到，就只是气氛。</div>
</div>"""


def card_rule_cache() -> str:
    rows = [
        ("01", "有人做了意外的事", "不预测，就得当场协商", False),
        ("02", "协商烧注意力", "每次都要重谈谁负责哪一段", False),
        ("03", "结果存下来", "规则＝那次协商的缓存", True),
        ("04", "出事能指认", "指着说「这一下是谁不对」", True),
        ("05", "代价落到具体人", "他改了行为，或被排除", False),
        ("06", "旁人预测变准", "不必再谈，不确定度降一档", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">它靠什么转起来</div>
  <div class="h1">规则是协商结果的缓存，不是秩序的来源</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">省下的不是纸面功夫，是<b>重复协商</b>。<br>副产品：它让吃亏的人说得出口 —— 没规则时只有「不舒服」，指不出哪里不对。</div>
</div>"""


def card_rule_break() -> str:
    return f"""<div class="card">
  <div class="kicker">两种坏法</div>
  <div class="h1">声音相反，药也相反</div>
  <div class="rule"></div>
  <div class="cols">
    <div class="col">
      <h4>静默失效</h4>
      <div class="tag">断在可指认</div>
      <ul><li>条文还在，会照开</li><li>没人吵，各自绕开</li><li>指标全正常，只有人在偷偷补位</li></ul>
    </div>
    <div class="col">
      <h4>高频空转</h4>
      <div class="tag">断在代价落地</div>
      <ul><li>天天吵同一件事</li><li>吵完什么都没变</li><li>以为问题已被提出，其实一直停在提出</li></ul>
    </div>
  </div>
  <div class="foot">两种都被叫成「执行力不行」，方向完全相反。<br>规则越多越没规则，不是因为规矩多了，是因为指谁都得罪人，于是没人指。</div>
</div>"""


def card_rule_test() -> str:
    rows = [
        ("01", "单人场", "指认被压成自我指认，强度不够 —— 是那一环缺人，不是意志力弱", False),
        ("02", "指认成本过高", "组织大到指谁都得罪人，集体不指认，所有规则同时静默失效", True),
        ("03", "权力不对称", "指认本身自带惩罚，两者分不开 —— 抽掉惩罚还剩规则这条不成立", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">失效边界</div>
  <div class="h1">同一个回路，在这里变形</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">合租、行业标准、连语法都成立 —— 词全换掉还成立。<br>但上面三处不成立，第三处最脆：全篇第二节都压在它上面。</div>
</div>"""


def card_work_loop() -> str:
    rows = [
        ("01", "目的先落", "先从外面来：别人要的、自己要活的", False),
        ("02", "动作被挑出", "可重复、可交接的那一段被选中", False),
        ("03", "偏离被记下", "做成东西、记在账上、或被人数落", False),
        ("04", "他者取用", "目的被改，动作被重挑", True),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">四步，顺序不能倒</div>
  <div class="h1">第一个出现的，不是动作</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">断在第 04 步，回路不会停 —— 它继续转，只是转的东西换了：<br>从「改目的」换成「重复动作」。这就是「忙完没人拿去改」。</div>
</div>"""


def card_flow_loop() -> str:
    rows = [
        ("01", "视觉认出", "从满屏背景里切出「这不一样」", False),
        ("02", "固定成记忆", "给那一眼一个能脱开现场的形状", False),
        ("03", "携带", "从这张嘴传到那只手机，从此刻带到明天", False),
        ("04", "被折算", "变成多少双眼睛、多久——有了单位", True),
        ("05", "对比", "单位之间才可多可少", False),
        ("06", "切分", "再切一刀，让某一格比昨天大一点", False),
        ("07", "展示位", "标题、封面、前3秒、第一排", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">七步，闭环</div>
  <div class="h1">第一个出现的，不是人</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">断在第 04 步，回路会停在记忆里 —— 能被记住、能被说起，<br>但不能被数、不能被押注。那就不叫流量，叫口碑。</div>
</div>"""


def card_att_loop() -> str:
    rows = [
        ("01", "被切出", "从一片背景里跳出「这个跟我有关」", False),
        ("02", "摆向", "眼、头、心朝它摆过去", False),
        ("03", "单向占住", "摆过去就守不住别的——稀缺在这", True),
        ("04", "停留被喂养", "新东西给得越勤，占得越久", False),
        ("05", "痕迹改下轮", "念头/转述/一次搜索，改变下一个跳出的", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">五步，闭环</div>
  <div class="h1">注意力不是分配，是一次只能给一个</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">断在第 03 步，占住而未被喂养 —— 环退成单次反应：<br>发生过，但什么都没攒下。那就不叫注意力，叫鹭的定住。</div>
</div>"""


def card_mem_loop() -> str:
    rows = [
        ("01", "事件经过", "一件事在眼前走完", False),
        ("02", "当下筛过", "只有被此刻在意的部分才够格留痕", False),
        ("03", "留痕", "痕留下：一道槽、一卷档、一片河床", False),
        ("04", "提取重建", "被想起时按当下重新搭一遍", True),
        ("05", "写回改写", "重建版顶替原版，下次从新版本想起", False),
    ]
    parts = []
    for i, (idx, nm, desc, hl) in enumerate(rows):
        cls = "node hl" if hl else "node"
        parts.append(f'<div class="{cls}"><span class="idx">{idx}</span>'
                     f'<span class="nm">{nm}</span><span class="desc">{desc}</span></div>')
        if i < len(rows) - 1:
            parts.append('<div class="arrow">↓</div>')
    return f"""<div class="card">
  <div class="kicker">五步，闭环</div>
  <div class="h1">记忆不是存储，是提取即改写</div>
  <div class="rule"></div>
  <div class="chain">{''.join(parts)}</div>
  <div class="foot">断在第 04 步，环退成档案馆 —— 越用越准、越存越真。<br>可「越回忆越走样」偏偏在发生：走样不是故障，是轮子还在转的证据。</div>
</div>"""


# ── 卡片注册表 ─────────────────────────────────────────────────────────────────
#
# 三元组：(说明, 渲染函数, 绑定词)
#
# 为什么 key 必须带主题前缀：
#   通用词当全局注册名，等于任何两篇稿子都能引用同一张图。
#   实测事故：工作稿写 card:loop，渲染器按全局注册表取到「理性与感性」的回路图，
#   两篇产出的 card-loop.png **字节完全相同**（sha256 f9cb846d51d80fcc, 193105B）。
#   而 build 的归属校验只核对稿件标题 —— 标题对、manifest 对、图片文件也在，
#   唯一错的是图的内容属于另一篇稿。全程零报错，图就进了草稿箱。
#
# 为什么每张卡必须登记绑定词：
#   绑定词是「这张图上真的有、别的图上没有」的字。拿它当图注和卡片之间的契约：
#     · 图注必须命中绑定词 → 才能证明这张图确实是这篇稿要的那张；
#     · 绑定词必须出现在这张卡的渲染内容里 → 注册表和图片漂移时立刻暴露；
#     · 绑定词不得出现在别的卡里 → 闸门才有分辨力，否则拿别人的图也能蒙混过关。
#   校验落在 md_to_html（唯一的正文渲染入口），硬失败，不降级成警告。
CARDS = {
    "rx-loop": (
        "回路的顺序是锁死的",
        card_loop,
        ("顺序是锁死的",),
    ),
    "rx-two-steps": (
        "外化之后的第二件事",
        card_two_steps,
        ("外化之后的第二件事", "就独立于你此刻的状态"),
    ),
    "rx-idle": (
        "两种空转",
        card_idle,
        ("两种空转",),
    ),
    "rx-shame": (
        "羞与罪",
        card_shame,
        ("身体里的方向",),
    ),
    "self-two": (
        "自我的两件构成",
        card_self_two,
        ("两个动作", "不是一个"),
    ),
    "self-loop": (
        "自我回路",
        card_self_loop,
        ("最后一步",),
    ),
    "self-break": (
        "自我的两种坏法",
        card_self_break,
        ("人能拿你的说法去对任何东西",),
    ),
    "self-test": (
        "可打脸的断言",
        card_self_test,
        ("被夸成另一个人",),
    ),
    "sys-four": (
        "系统的四件构成",
        card_sys_four,
        ("四件东西", "抽掉哪一件"),
    ),
    "sys-loop": (
        "系统回路",
        card_sys_loop,
        ("闭合到不需要外部补位",),
    ),
    "sys-break": (
        "系统的两种坏法",
        card_sys_break,
        ("一个是回路没接上", "接上了但边界太窄"),
    ),
    "sys-test": (
        "可打脸的断言",
        card_sys_test,
        ("功能翻倍", "你不会觉得"),
    ),
    "rule-four": (
        "规则的构成",
        card_rule_four,
        ("构成只有两件",),
    ),
    "rule-cache": (
        "规则回路",
        card_rule_cache,
        ("规则是协商结果的缓存",),
    ),
    "rule-break": (
        "规则的两种坏法",
        card_rule_break,
        ("声音相反", "药也相反"),
    ),
    "rule-test": (
        "规则的失效边界",
        card_rule_test,
        ("所有规则同时静默失效",),
    ),
    "work-loop": (
        "工作的四步回路",
        card_work_loop,
        ("不是动作", "他者取用"),
    ),
    "flow-loop": (
        "流量的七步回路",
        card_flow_loop,
        ("被折算", "展示位"),
    ),
    "att-loop": (
        "注意力的五步回路",
        card_att_loop,
        ("单向占住", "痕迹改下轮"),
    ),
    "mem-loop": (
        "记忆的五步回路",
        card_mem_loop,
        ("提取即改写", "越回忆越走样"),
    ),
}


# ── 卡片语义闸 ───────────────────────────────────────────────────────────────

_TAG_RE = re.compile(r"<[^>]+>")


def _plain_text(html: str) -> str:
    """HTML → 纯文本（去标签、解实体、压空白）。"""
    t = _TAG_RE.sub(" ", html)
    for a, b in (("&nbsp;", " "), ("&amp;", "&"), ("&lt;", "<"),
                 ("&gt;", ">"), ("&quot;", '"')):
        t = t.replace(a, b)
    return re.sub(r"\s+", "", t)


_CARD_TEXT: dict[str, str] = {}


def card_text(key: str) -> str:
    """某张卡的渲染文本（惰性缓存）。"""
    if key not in _CARD_TEXT:
        _CARD_TEXT[key] = _plain_text(CARDS[key][1]())
    return _CARD_TEXT[key]


def card_bindings(key: str) -> tuple[str, ...]:
    return CARDS[key][2]


def source_fingerprint(body: str, used: list[str]) -> str:
    """稿件正文 + 所用卡片渲染文本 的指纹。

    为什么要有这个：标题对得上，不代表内容对得上。改了稿子的某一段、
    或者改了卡片文案，产物目录里的 PNG 还是旧的那批 —— 而正文是新写的，
    两边对不上，而页面看上去完全正常。

    build 时记下指纹，send 时重算一次，对不上就拒绝发。
    这比"只比标题"强：标题能改，正文能改，卡片文案也能改。
    """
    h = hashlib.sha256()
    h.update(body.encode("utf-8"))
    for key in used:
        h.update(b"\x00")
        h.update(key.encode("utf-8"))
        h.update(b"\x00")
        h.update(CARDS[key][1]().encode("utf-8"))
    return h.hexdigest()


def _validate_card_registry() -> None:
    """注册表自检：绑定词必须真的在这张卡上，且全局唯一。

    为什么要有这一步：
      绑定词是闸门的分辨力来源。如果某个绑定词其实不在卡上（改了卡片函数忘了改注册表），
      或者两个卡共用同一个词（抄了同一个标题），闸门就只剩形式 —— 拿 A 的图配 B 的稿
      也能蒙混过关。这里直接炸，因为它永远是编程错误，不是内容问题。
    """
    owner: dict[str, str] = {}
    for key, (desc, fn, binds) in CARDS.items():
        if not binds:
            raise SystemExit(
                f"卡片 {key} 没登记绑定词。\n"
                "→ 每张卡至少要一个「这张图上真的有、别的图上没有」的字，"
                "图注必须命中它，否则没法证明这张图属于这篇稿。")
        text = card_text(key)
        for b in binds:
            if b not in text:
                raise SystemExit(
                    f"卡片 {key} 登记的绑定词 {b!r} 不在它的渲染内容里。\n"
                    f"→ 注册表和图片漂移了：要么改回卡片文案，要么把绑定词改成卡上真有的字。\n"
                    f"   卡片现有文字：{text[:120]}")
            if b in owner:
                raise SystemExit(
                    f"绑定词 {b!r} 同时被 {owner[b]} 和 {key} 使用。\n"
                    "→ 绑定词必须全局唯一，否则闸门没有分辨力：拿别人的图也能命中。")
            owner[b] = key


_validate_card_registry()


def check_card_binding(key: str, caption: str, prose: str = "") -> tuple[str | None, str]:
    """图注 ↔ 卡片 ↔ 正文 的语义校验。返回 (命中的绑定词, 失败原因)。

    为什么必须在渲染入口做，而不是在 build 里做：
      `send` 不经过 `build`。校验写在 build 里，直接跑 send 就绕过去了，
      草稿箱里会出现一张配错的图，平台照收不误。

    为什么是**三重**而不是只查图注：
      只查图注，闸门有个洞 —— 如果作者把另一篇稿的图注和 key 一起抄过来，
      图注↔卡片照样自洽（因为图注本来就是照着那张卡写的），但文章配的仍是别人的图。
      所以还要看正文：绑定词必须出现在**这篇稿自己的散文里**（图注本身不算，
      否则图注自己就能满足自己，闸门会校验空气）。
      三重一起，才能证成「这张图确实在讲这篇稿的事」。
    """
    binds = card_bindings(key)
    for b in binds:
        if b in caption:
            if prose and b not in prose:
                return None, (f"绑定词 {b!r} 出现在图注里，但不在这篇稿的正文里 —— "
                              f"图注和图是一回事，正文却在讲别的事")
            return b, ""
    return None, (f"图注里没有命中 {key} 登记的绑定词 {list(binds)}")


COVER_W, COVER_H = 1880, 800          # 2.35:1
COVER_SQ = COVER_H                    # 居中 1:1 裁切窗口边长 = 画布高
COVER_SQ_X1 = (COVER_W - COVER_SQ) // 2   # 540
COVER_SQ_X2 = COVER_SQ_X1 + COVER_SQ      # 1340


def _crop_list() -> list[dict]:
    """`draft/add` 的 `cover_info.crop_percent_list`，按当前画布算出来。

    为什么必须算、不能写死：这两个值直接决定微信从封面里裁哪一块。
    画布从 1400×596 改成 1880×800 时，写死的 `0.2129~0.7857`
    （= (298/1400, 1098/1400)，旧画布的方形窗口）会让 1:1 裁切实际取到
    1077×800 的**长方形** —— 后台不报错，只是列表页缩略图被拉变形。
    坐标是 0~1 的比例、左上 (0,0) 右下 (1,1)。
    """
    return [
        {"ratio": "2.35_1", "x1": "0", "y1": "0", "x2": "1", "y2": "1"},
        {"ratio": "1_1",
         "x1": f"{COVER_SQ_X1 / COVER_W:.4f}",
         "y1": "0",
         "x2": f"{COVER_SQ_X2 / COVER_W:.4f}",
         "y2": "1"},
    ]


def cover_html(kicker: str, line1: str, line2: str) -> str:
    """封面：画布 2.35:1，但**所有文字必须落在中央正方形里**。

    为什么这是硬约束而不是审美偏好：同一张封面会被微信裁两次 ——
    2.35:1（正文页头图）和 1:1（订阅号消息列表里的缩略图）。
    1:1 是居中裁 `min(宽,高)` 的正方形，本画布即 x∈[540,1340]。
    字只要出这个窗口，列表页上就是"标题被拦腰切掉" ——
    而列表页缩略图恰恰是决定点不点的那张图。

    所以两侧只放可牺牲的装饰，字全部压在窗口内（窗口 800px，留 64px 内边距 → 文字宽 672px）。
    """
    pad = 64
    # 字号自适应：92px 下每行最多容纳 7 个汉字（7×94=658 ≤ 672），8 字必被裁。
    # 文案是作者定的，不动文字，改字号：按较长行算出能落进窗口的尺寸，两行统一保持版式。
    text_w = COVER_SQ - pad * 2
    n = max(len(line1), len(line2))
    size = 92 if n * 94 <= text_w else max(int((text_w - 24) / (n * 1.01)), 56)
    return f"""<div class="cover" style="width:{COVER_W}px;height:{COVER_H}px;background:#14110F;position:relative;overflow:hidden;">
  <div style="position:absolute;left:0;top:0;width:{COVER_W}px;height:{COVER_H}px;
       background:radial-gradient(120% 90% at 50% 50%, #1E1A17 0%, #14110F 62%, #0E0C0A 100%);"></div>
  <div style="position:absolute;left:{COVER_SQ_X1 + pad}px;top:0;width:{COVER_SQ - pad*2}px;height:{COVER_H}px;
       display:flex;flex-direction:column;justify-content:center;">
    <div style="font-size:22px;letter-spacing:.36em;color:#C4643F;font-weight:600;margin-bottom:30px;">{kicker}</div>
    <div style="font-size:{size}px;font-weight:700;color:#F5F1EA;line-height:1.22;letter-spacing:.01em;white-space:nowrap;">{line1}</div>
    <div style="font-size:{size}px;font-weight:700;color:#F5F1EA;line-height:1.22;letter-spacing:.01em;white-space:nowrap;">{line2}</div>
    <div style="margin-top:38px;width:104px;height:3px;background:#C4643F;"></div>
  </div>
</div>"""


# ── 渲染 ─────────────────────────────────────────────────────────────────────

_AUDIT_JS = """
() => {
  const card = document.querySelector('.card') || document.querySelector('.cover');
  const r = card.getBoundingClientRect();
  const probs = [];
  // 1) 任何元素越出卡片右/下边界 —— 这是最典型的"字被切掉"
  document.querySelectorAll('.card *, .cover *').forEach(el => {
    const b = el.getBoundingClientRect();
    if (b.width === 0 && b.height === 0) return;
    if (b.right > r.right + 1.5) probs.push({why:'right-overflow', tag:el.className||el.tagName,
      over:+(b.right-r.right).toFixed(1), text:(el.textContent||'').slice(0,18)});
    if (b.bottom > r.bottom + 1.5) probs.push({why:'bottom-overflow', tag:el.className||el.tagName,
      over:+(b.bottom-r.bottom).toFixed(1), text:(el.textContent||'').slice(0,18)});
    if (b.left < r.left - 1.5) probs.push({why:'left-overflow', tag:el.className||el.tagName,
      over:+(r.left-b.left).toFixed(1), text:(el.textContent||'').slice(0,18)});
  });
  // 2) 文本被容器裁掉（scrollWidth 明显大于 clientWidth）
  document.querySelectorAll('.card *, .cover *').forEach(el => {
    if (el.children.length) return;
    if (el.scrollWidth > el.clientWidth + 2 && el.clientWidth > 0) {
      probs.push({why:'text-clipped', tag:el.className||el.tagName,
        scroll:el.scrollWidth, client:el.clientWidth, text:(el.textContent||'').slice(0,18)});
    }
  });
  // 3) 字体是否真的生效（回退到 serif 会让版式气质全变）
  const fam = getComputedStyle(card).fontFamily;
  const probe = document.createElement('span');
  probe.style.cssText = 'position:absolute;visibility:hidden;font-size:100px;white-space:nowrap;';
  probe.textContent = '理性感性';
  document.body.appendChild(probe);
  const w = probe.getBoundingClientRect().width;
  probe.remove();

  // 4) 封面专用：文字必须全部落在"居中 1:1 裁切窗口"内。
  //    窗口 = x∈[sqX1, sqX2]。任何带文字的元素越出窗口，列表页缩略图就会切字。
  let square = null;
  if (card.classList.contains('cover')) {
    const sqX1 = r.left + (r.width - r.height) / 2;
    const sqX2 = sqX1 + r.height;
    const bad = [];
    document.querySelectorAll('.cover *').forEach(el => {
      if (!el.textContent || !el.textContent.trim()) return;
      if (el.children.length) return;
      const b = el.getBoundingClientRect();
      if (b.width === 0) return;
      if (b.left < sqX1 - 1.5 || b.right > sqX2 + 1.5) {
        bad.push({why:'outside-square-crop', text:el.textContent.slice(0,20),
          left:+b.left.toFixed(1), right:+b.right.toFixed(1)});
      }
    });
    square = {x1:+sqX1.toFixed(1), x2:+sqX2.toFixed(1), violations:bad, ok:bad.length===0};
  }

  return {w:Math.round(r.width), h:Math.round(r.height), probs, square,
          fontFamily:fam, cjk100pxWidth:+w.toFixed(1),
          cjkPerChar:+(w/4).toFixed(1)};
}
"""


def _audit(page, key: str) -> dict:
    """渲染完立刻在同一个 DOM 上量一遍：越界、裁切、字体是否生效。

    为什么必须量而不是看：`1080px` 固定宽度 + flex 布局 + 中文长句，
    最容易出的错不是"画崩了"，是某一列被挤出去 3px、某行被切掉半个字 ——
    这种错肉眼要放大才看得见，但读者一眼就觉得"这排版不干净"。
    """
    a = page.evaluate(_AUDIT_JS)
    # 中文字符在 100px 字号下应约等于 100px/字（CJK 全宽）。
    # 明显小于这个值 = 字体回退到了西文字体，中文会变成方框或半宽。
    a["font_ok"] = a["cjkPerChar"] >= 92
    a["key"] = key
    return a


def pixel_margins(img_dir: Path, min_margin: int = 8) -> list[dict]:
    """逐张量"着墨范围"，检查四边留白是否够 —— 像素级的"字有没有被切"。

    为什么 DOM 自检不够：`_audit()` 量的是元素盒子。当 `overflow:hidden` 把半个字
    裁掉时，盒子宽度仍是完整的，DOM 报告一片绿，而图上那行字已经少了半边。
    只有直接数像素才能发现。

    背景色取四角众数，而不是假设"亮的是字"：封面底色 #14110F 是暗的，
    卡片底色 #FAF8F5 是亮的，写死任何一个都会把整张图判成墨迹。
    """
    from PIL import Image

    problems = []
    for f in sorted(img_dir.glob("*.png")):
        im = Image.open(f).convert("RGB")
        w, h = im.size
        px = im.load()
        corners = [px[0, 0], px[w - 1, 0], px[0, h - 1], px[w - 1, h - 1]]
        bg = max(set(corners), key=corners.count)
        xs, ys = [], []
        for y in range(h):
            for x in range(w):
                r, g, b = px[x, y]
                if abs(r - bg[0]) + abs(g - bg[1]) + abs(b - bg[2]) > 40:
                    xs.append(x)
                    ys.append(y)
        if not xs:
            problems.append({"image": f.name, "why": "blank", "detail": "整张图只有背景色"})
            continue
        m = {"left": min(xs), "right": w - 1 - max(xs),
             "top": min(ys), "bottom": h - 1 - max(ys)}
        tight = {k: v for k, v in m.items() if v < min_margin}
        if tight:
            problems.append({"image": f.name, "why": "ink-at-edge",
                             "margins": m, "tight": tight})
    return problems


def _downscale_to_css(path: Path, w: int, h: int) -> None:
    """把 2x 截图降回 CSS 尺寸（视觉无损：2x 采样的细节在 1x 上仍然保留）。

    为什么值得单独一个函数：`device_scale_factor=2` 是为了让 1x 尺寸下的文字边缘
    有抗锯齿余量，但留下 2 倍图会让 uploadimg 的 1MB 上限变成随时会踩的雷，
    而且 JSON 里报 `1880x800`、磁盘上是 `3760x1600` —— 报告和产物对不上，
    后续按报告写校验的人会被坑。
    """
    from PIL import Image

    im = Image.open(path)
    if im.size == (w, h):
        return
    im.resize((w, h), Image.LANCZOS).save(path, "PNG", optimize=True)


def render(fragments: list[tuple[str, str]], out_dir: Path, scale: float = 2.0) -> list[dict]:
    """把若干 HTML 片段渲染成 PNG。返回 [{key, path, w, h, bytes, audit}]。"""
    from playwright.sync_api import sync_playwright

    out_dir.mkdir(parents=True, exist_ok=True)
    results: list[dict] = []
    with sync_playwright() as p:
        browser = p.chromium.launch(args=["--force-color-profile=srgb", "--font-render-hinting=none"])
        page = browser.new_page(viewport={"width": 1400, "height": 900}, device_scale_factor=scale)
        for key, frag in fragments:
            html = f"<!doctype html><html><head><meta charset='utf-8'><style>{_CSS}</style></head><body>{frag}</body></html>"
            page.set_content(html, wait_until="load")
            page.wait_for_timeout(120)
            el = page.query_selector(".card") or page.query_selector(".cover")
            path = out_dir / f"{key}.png"
            el.screenshot(path=str(path))
            box = el.bounding_box()
            # 关键：device_scale_factor=2 拍出来是 CSS 尺寸的 2 倍（1880×800 的封面 → 3760×1600）。
            # 那既是"报告里的尺寸"和"磁盘上的像素"不一致的根源，也让封面 PNG 顶到 867KB
            # （uploadimg 硬限 1MB，只剩 190KB 余量，随便加两行字就爆）。
            # 公众号正文图显示宽度约 677px，封面 1880 宽 = 2.8 倍，早就够了，2 倍纯属浪费。
            # 所以拍完按 CSS 尺寸降采样一次：尺寸表变成真话，文件大小腰斩，视觉无损。
            _downscale_to_css(path, int(box["width"]), int(box["height"]))
            size = path.stat().st_size
            results.append({
                "key": key, "path": str(path), "bytes": size,
                "w": int(box["width"]), "h": int(box["height"]),
                "audit": _audit(page, key),
            })
            # uploadimg 硬限 1MB。PNG 版式通常只有几十 KB，超了就在这里炸，
            # 不要等到 uploadimg 返回 40009 再猜。
            if size > LIM_UPLOADIMG_BYTES:
                raise SystemExit(f"{path.name} 超过 uploadimg 1MB 上限（{size} 字节）——调低 scale 或减少内容")
        browser.close()
    return results


def make_thumb_jpg(cover_png: Path) -> Path:
    """封面另出一张 JPG，压到 64KB 以内。

    为什么两张：`add_material?type=thumb` 的文档限制是「64KB，JPG」，
    而 `type=image` 允许 10MB —— 两条路都留着，真发时先试 image，失败回退 thumb。
    只有提前把 thumb 备好，回退才是瞬间的事，而不是当场发现没图可传。
    """
    from PIL import Image

    out = cover_png.with_name(cover_png.stem + "-thumb.jpg")
    im = Image.open(cover_png).convert("RGB")
    for q in (92, 86, 80, 74, 68, 62, 56, 50, 44, 38):
        im.save(out, "JPEG", quality=q, optimize=True, progressive=True)
        if out.stat().st_size <= LIM_THUMB_BYTES:
            return out
    im = im.resize((im.width * 3 // 4, im.height * 3 // 4), Image.LANCZOS)
    im.save(out, "JPEG", quality=52, optimize=True, progressive=True)
    return out


def square_crop_preview(cover_png: Path) -> Path:
    """按微信 1:1 裁法裁一张，给人在本地就能看见"方形封面会不会掉字"。"""
    from PIL import Image

    im = Image.open(cover_png)
    w, h = im.size
    side = min(w, h)
    left = (w - side) // 2
    out = cover_png.with_name(cover_png.stem + "-1x1-preview.png")
    im.crop((left, 0, left + side, side)).save(out)
    return out


# ── Markdown → 公众号内联样式 HTML ───────────────────────────────────────────

_IMG_RE = re.compile(r"!\[(?P<alt>[^\]]*)\]\(card:(?P<key>[a-z0-9\-]+)\)")
_UL_RE = re.compile(r"^\s*[-*+]\s+(.+)$")
_OL_RE = re.compile(r"^\s*\d+[.)]\s+(.+)$")


def _esc(s: str) -> str:
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


_CODE_STYLE = ("background:#F2EDE4;border-radius:4px;padding:1px 5px;"
               "font-family:Consolas,Menlo,monospace;font-size:15px;color:#8C3A26;")
_A_STYLE = "color:#B4472F;text-decoration:none;border-bottom:1px solid #E0C4B8;"


def _inline(s: str) -> str:
    """转义 + 行内标记：**加粗**、`代码`、[文字](链接)。

    为什么这三样必须有：它们是最自然的写法，而以前的实现只认加粗 ——
    `- 第一点` 会粘成一行，`[文字](url)` 会带着方括号原样发出去，**全都不报错**。
    公众号会丢弃 <style>，所以样式只能内联；反过来，markdown 标记必须在这里
    就被翻译干净，发出去的内容里不能残留任何 markdown 语法。
    """
    s = _esc(s)
    # 行内代码先做：它内部的内容不该再被当成加粗或链接
    s = re.sub(r"`([^`]+)`", lambda m: f"<code style='{_CODE_STYLE}'>{m.group(1)}</code>", s)
    s = re.sub(r"\*\*(.+?)\*\*", r"<strong style='color:#B4472F;font-weight:700;'>\1</strong>", s)
    s = re.sub(r"\[([^\]]+)\]\((https?://[^)\s]+)\)",
               lambda m: f"<a href='{m.group(2)}' style='{_A_STYLE}'>{m.group(1)}</a>", s)
    return s


P_STYLE = ("font-size:16px;line-height:1.95;letter-spacing:.4px;color:#2B2B2B;"
           "margin:0 0 24px 0;text-align:justify;")
H2_STYLE = ("font-size:19px;font-weight:700;line-height:1.5;color:#1A1A1A;"
            "margin:46px 0 22px 0;padding-left:14px;border-left:4px solid #B4472F;")
BQ_STYLE = ("font-size:16px;line-height:1.9;letter-spacing:.3px;color:#1A1A1A;"
            "background:#F7F4EF;border-left:3px solid #B4472F;padding:18px 20px;"
            "margin:0 0 24px 0;border-radius:0 6px 6px 0;")
LIST_STYLE = ("font-size:16px;line-height:1.95;letter-spacing:.4px;color:#2B2B2B;"
              "margin:0 0 24px 0;padding-left:24px;")
LI_STYLE = "margin:0 0 8px 0;"


def md_to_html(body: str, img_src: dict[str, str]) -> tuple[str, list[str]]:
    """正文 → 内联样式 HTML。返回 (html, 用到的卡片 key 列表)。

    为什么所有样式都写成 inline：公众号会丢弃 `<style>` 块与外链 CSS，
    只认元素上的 style 属性。这也是为什么不能直接套一个漂亮的网页模板。

    为什么"未定义的卡片 key"在这里直接炸，而不是在 build 里查：
    `send` 不经过 `build`。校验原本只写在 build 里，于是直接跑 send 时，
    一个拼错或新增的 key 会渲染成 `<img src=''>` —— 草稿箱里一张空白图，
    全程零报错，平台照收。校验必须放在**唯一的渲染入口**上，
    而不是某一个调用方里，否则下一个新增的调用方就会绕过它。

    为什么"图注必须命中这张卡的绑定词"也在这里：
    同理 —— 而且这一条拦的是**已经发生过**的事故：
    `card:loop` 曾是全局 key，工作稿引用它就渲染出理性与感性的回路图，
    两个产物字节完全相同，而稿件标题、manifest、图片文件全部正常。
    错配的图是静默的，所以闸门也必须是静默失败的反面：硬炸，不降级。
    """
    out: list[str] = []
    used: list[str] = []
    buf: list[str] = []
    quote: list[str] = []
    lst: list[str] = []
    lst_tag = "ul"

    # 预扫一遍散文正文（剥掉图片行与图注）：绑定词必须出现在正文里，
    # 否则「图注↔卡片自洽、但文章讲的是别的事」这种错配能溜过去。
    prose = _plain_text("\n".join(
        ln for ln in body.splitlines() if not _IMG_RE.search(ln)))

    def flush_p():
        if buf:
            out.append(f"<p style='{P_STYLE}'>{_inline(''.join(buf))}</p>")
            buf.clear()

    def flush_q():
        if quote:
            out.append(f"<section style='{BQ_STYLE}'>{_inline(''.join(quote))}</section>")
            quote.clear()

    def flush_list():
        if lst:
            items = "".join(f"<li style='{LI_STYLE}'>{_inline(x)}</li>" for x in lst)
            out.append(f"<{lst_tag} style='{LIST_STYLE}'>{items}</{lst_tag}>")
            lst.clear()

    def flush_all():
        flush_p()
        flush_q()
        flush_list()

    for raw in body.splitlines():
        line = raw.rstrip()
        if not line.strip():
            flush_all()
            continue
        m = _IMG_RE.search(line)
        if m:
            flush_all()
            key = m.group("key")
            if key not in img_src:
                raise SystemExit(
                    f"正文引用了未定义的卡片：{key}（可用：{sorted(img_src)}）\n"
                    "→ 加新卡片要做两件事：在 CARDS 里登记 key，并写一个返回 HTML 的 card_*() 函数。\n"
                    "→ 只写 card:xxx 不登记，会渲染成空白图，而平台照收不误 —— 所以在这里直接拦。")
            alt = m.group("alt")
            # 语义闸：图注必须命中这张卡登记的绑定词。
            # 错配的图在旧实现里是**静默**的：card:loop 是全局 key，工作稿引用它，
            # 渲染器就画出理性与感性的回路图，产物字节完全相同，而 build 的标题校验照样过。
            # 这里把「图注 ↔ 卡片」变成硬契约：命中不了就是配错图，直接炸，不降级成警告。
            hit, why = check_card_binding(key, alt, prose)
            if hit is None:
                raise SystemExit(
                    f"图注与卡片对不上：正文引用的卡片是 {key}，图注是「{alt}」。\n"
                    f"→ {why}。\n"
                    f"→ {key} 登记的绑定词：{list(card_bindings(key))}。\n"
                    "→ 这说明图注和图不是同一件事（历史上真发生过：工作稿配上了理性与感性的回路图）。\n"
                    "→ 修法：要么把图注改成能命中绑定词的写法，要么换用真正对应的那张卡 key。\n"
                    "→ 绑定词的取法：卡上真有的字，且别的卡上没有（card_text() 可以查卡上的字）。")
            used.append(key)
            src = img_src[key]
            out.append(
                f"<section style='margin:32px 0 12px 0;'>"
                f"<img src='{src}' style='width:100%;display:block;border-radius:8px;' />"
                f"</section>"
                f"<p style='font-size:13px;line-height:1.7;color:#8A8076;text-align:center;"
                f"letter-spacing:.5px;margin:0 0 30px 0;'>{_inline(alt)}</p>"
            )
            continue
        if line.startswith("> "):
            flush_p()
            flush_list()
            quote.append(line[2:])
            continue
        ml = _UL_RE.match(line)
        mo = _OL_RE.match(line)
        if ml or mo:
            flush_p()
            flush_q()
            tag = "ul" if ml else "ol"
            if lst and tag != lst_tag:
                flush_list()
            lst_tag = tag
            lst.append((ml or mo).group(1))
            continue
        if line.startswith("## ") or line.startswith("# "):
            flush_all()
            text = line[3:] if line.startswith("## ") else line[2:]
            out.append(f"<h2 style='{H2_STYLE}'>{_inline(text)}</h2>")
            continue
        flush_q()
        flush_list()
        buf.append(line)
    flush_all()
    return "\n".join(out), used


# ── 稿件 ─────────────────────────────────────────────────────────────────────

@dataclass
class Piece:
    title: str
    digest: str
    author: str
    body: str
    cover_kicker: str = ""
    cover_line1: str = ""
    cover_line2: str = ""
    meta: dict = field(default_factory=dict)


def load_piece(path: Path) -> Piece:
    text = path.read_text(encoding="utf-8")
    meta: dict[str, str] = {}
    body = text
    if text.startswith("---"):
        parts = text.split("---", 2)
        if len(parts) >= 3:
            for line in parts[1].splitlines():
                if ":" in line:
                    k, v = line.split(":", 1)
                    meta[k.strip()] = v.strip()
            body = parts[2]
    return Piece(
        title=meta.get("title", "").strip(),
        digest=meta.get("digest", "").strip(),
        author=meta.get("author", "").strip(),
        body=body.strip(),
        cover_kicker=meta.get("cover_kicker", "").strip(),
        cover_line1=meta.get("cover_line1", "").strip(),
        cover_line2=meta.get("cover_line2", "").strip(),
        meta=meta,
    )


def validate(piece: Piece, html: str) -> list[dict]:
    """把平台硬限做成一张表，逐项给 值/上限/结论。

    为什么不用 assert 直接炸：用户要看到「还差多少」，而不是「失败了」。
    唯一直接拦下的是硬失败项（标题为空、正文超限、缺封面）。
    """
    rows = [
        ("标题字数", len(piece.title), LIM_TITLE),
        ("作者字数", len(piece.author), LIM_AUTHOR),
        ("摘要字数", len(piece.digest), LIM_DIGEST),
        ("正文字符数", len(html), LIM_CONTENT_CHARS),
        ("正文字节数", len(html.encode("utf-8")), LIM_CONTENT_BYTES),
    ]
    out = []
    for name, val, lim in rows:
        out.append({"item": name, "value": val, "limit": lim, "ok": val <= lim})
    return out


# ── 主流程 ───────────────────────────────────────────────────────────────────

def cmd_build(args) -> int:
    md = Path(args.md)
    if not md.is_absolute():
        md = ROOT / md
    if not md.is_file():
        raise SystemExit(f"找不到稿件：{md}")
    piece = load_piece(md)
    if not piece.title:
        raise SystemExit("稿件缺 title（front matter 第一段）")

    out = out_dir(md)
    out.mkdir(parents=True, exist_ok=True)
    img_dir = out / "img"

    # 先算出这篇稿子真正引用了哪几张卡片，再按需渲染 —— 没人用的图不该占用渲染时间，
    # 更不该在 uploadimg 时白传一遍。未定义的 key 会在这里直接炸。
    _, used = md_to_html(piece.body, {k: "" for k in CARDS})

    frags = [("cover-2.35x1", cover_html(piece.cover_kicker, piece.cover_line1, piece.cover_line2))]
    for key in used:
        frags.append((f"card-{key}", CARDS[key][1]()))
    rendered = render(frags, img_dir)
    by_key = {r["key"]: r for r in rendered}

    # 版式自检：越界 / 裁字 / 字体回退，任何一项都算"图没做好"。
    # 这是"清单齐 ≠ 对"的那道闸 —— 图片文件都在，但字被切掉半行，照样是废件。
    layout = []
    for r in rendered:
        a = r["audit"]
        sq = a.get("square")
        layout.append({
            "image": r["key"],
            "size": f"{r['w']}x{r['h']}",
            "font": a["fontFamily"].split(",")[0].strip('"'),
            "cjk_px_per_char": a["cjkPerChar"],
            "font_ok": a["font_ok"],
            "problems": a["probs"],
            # 封面额外一条硬约束：文字全在居中 1:1 窗口内（列表页缩略图就是这张方形图）
            "square_crop": None if sq is None else {
                "window": f"x {sq['x1']}~{sq['x2']}",
                "violations": sq["violations"],
                "ok": sq["ok"],
            },
            "ok": a["font_ok"] and not a["probs"] and (sq is None or sq["ok"]),
        })

    cover = Path(by_key["cover-2.35x1"]["path"])
    thumb = make_thumb_jpg(cover)
    square = square_crop_preview(cover)

    # 清理上一版遗留的卡片图：key 改名后旧 PNG 会留在目录里，
    # 看着像产物、其实没人引用 —— 留着只会让人误以为配的是那张图。
    stale = [p for p in img_dir.glob("card-*.png")
             if p.stem.removeprefix("card-") not in used]
    for p in stale:
        p.unlink()
    if stale:
        print(f"[build] 清掉 {len(stale)} 张上一版遗留的卡片图：{[p.name for p in stale]}",
              file=sys.stderr)

    # 像素级复核：DOM 报告说"没越界"不等于像素上没被切。
    # overflow:hidden 裁掉半个字时，元素的盒子宽度依然是完整的 —— DOM 会骗人，像素不会。
    # 所以在这里独立量一遍着墨范围，任一张图有笔画贴边（<8px）就算图没做好。
    px_problems = pixel_margins(img_dir)

    # 干跑时图片 src 用本地相对路径，preview.html 直接能看；
    # 真发时这些位置会被换成 uploadimg 返回的 mmbiz URL。
    img_src = {k: f"img/card-{k}.png" for k in used}
    html, _ = md_to_html(piece.body, img_src)
    checks = validate(piece, html)

    # payload：真发时把 card 的本地路径换成占位 token，防止"忘了换就发出去"
    payload_html = md_to_html(piece.body, {k: f"__UPLOADIMG_{k}__" for k in used})[0]
    payload = wxapi.build_article(
        title=piece.title, author=piece.author, digest=piece.digest,
        content=payload_html,
        thumb_media_id="__PERMANENT_MEDIA_ID_OF_COVER__",
        crop_percent_list=_crop_list(),
    )

    # preview.html：模拟公众号正文宽度（677px），让人在浏览器里就看见成品
    preview_body = md_to_html(piece.body, img_src)[0]
    preview = f"""<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<title>预览 · {piece.title}</title>
<style>
 body {{ margin:0; background:#EDEDED; font-family:{FONT}; }}
 .wrap {{ max-width:720px; margin:0 auto; background:#fff; }}
 .phone {{ max-width:677px; margin:0 auto; padding:28px 20px 60px; }}
 .cover {{ width:100%; display:block; }}
 .meta {{ max-width:677px; margin:0 auto; padding:22px 20px 6px; }}
 .meta h1 {{ font-size:22px; line-height:1.4; margin:0 0 10px; }}
 .meta .d {{ font-size:14px; color:#8A8076; line-height:1.7; }}
 .bar {{ background:#FFF8E1; border:1px solid #E8D9A8; border-radius:8px; padding:14px 16px;
        font-size:13px; line-height:1.8; color:#5C4B1F; margin:18px 0 0; }}
 .bar b {{ color:#B4472F; }}
</style></head><body><div class="wrap">
 <img class="cover" src="img/cover-2.35x1.png" />
 <div class="meta">
  <h1>{_esc(piece.title)}</h1>
  <div class="d">{_esc(piece.author or '（未填作者）')} · 摘要：{_esc(piece.digest)}</div>
  <div class="bar">
   这是<b>本地预览</b>，正文宽度按公众号 677px 还原，样式全部内联。<br>
   真发时三处会被替换：正文图片 → uploadimg 返回的 mmbiz URL；
   封面 → 永久 MediaID；<code>__UPLOADIMG_*__</code> 占位符必须全部被替换，缺一个后台就会吞图。
  </div>
 </div>
 <div class="phone">{preview_body}</div>
</div></body></html>"""
    (out / "preview.html").write_text(preview, encoding="utf-8")
    (out / "payload.json").write_text(json.dumps(payload, ensure_ascii=False, indent=1), encoding="utf-8")

    # manifest：send 靠它确认"这个目录里的产物属于这篇稿子"，
    # 否则改了稿子却忘了重跑 build，发出去的是旧图配新正文。
    (out / "manifest.json").write_text(json.dumps({
        "md": str(md),
        "title": piece.title,
        "cards": used,
        "fingerprint": source_fingerprint(piece.body, used),
        "built_at": time.strftime("%Y-%m-%d %H:%M:%S"),
    }, ensure_ascii=False, indent=1), encoding="utf-8")

    print(json.dumps({
        "ok": all(c["ok"] for c in checks) and all(l["ok"] for l in layout) and not px_problems,
        "stage": "build",
        "out_dir": str(out),
        "piece": {"title": piece.title, "digest": piece.digest},
        "images": rendered + [
            {"key": "cover-thumb(64KB)", "path": str(thumb), "bytes": thumb.stat().st_size},
            {"key": "cover-1x1-preview", "path": str(square)},
        ],
        "layout_audit": layout,
        "pixel_audit": px_problems,
        "checks": checks,
        "cards_used": used,
        "artifacts": {
            "preview": str(out / "preview.html"),
            "payload": str(out / "payload.json"),
            "manifest": str(out / "manifest.json"),
        },
        "note": "未发任何请求。真发：send --apply（需 config/publish.json 里的 wechat.appid/app_secret）",
    }, ensure_ascii=False, indent=1))
    all_ok = (all(c["ok"] for c in checks) and all(l["ok"] for l in layout)
              and not px_problems)
    return 0 if all_ok else 1


# HTTP 底座与 token 的实现在 scripts/wechat_api.py（与 publish.py 共用同一份）。
_http_post_json = wxapi.http_post_json
_http_get_json = wxapi.http_get_json
_http_post_file = wxapi.http_post_file
get_token = wxapi.get_token


def cmd_send(args) -> int:
    cfg, cfg_path = load_wechat_cfg()
    appid = (cfg.get("appid") or "").strip()
    secret = (cfg.get("app_secret") or "").strip()
    author = (cfg.get("author") or "").strip()

    if not appid or not secret:
        where = cfg_path or (RSI_ROOT / "config" / "publish.json")
        print(json.dumps({
            "ok": False, "stage": "preflight", "blocked": True,
            "reason": "缺 AppID / AppSecret",
            "how_to_fix": [
                f"1. 打开 host 界面 →「设置 → 内容分发 → 微信公众号」，填入 AppID 与 AppSecret（配置文件：{where}）",
                "2. AppSecret 在 公众平台 → 设置与开发 → 基本配置 里生成（只显示一次，存好）",
                "3. 同一页确认「IP 白名单」：开了白名单就必须把本机出口 IP 加进去，否则取 token 会报 40164",
                "4. 接口权限：草稿箱/发布能力需要已认证的公众号（订阅号或服务号）",
                "5. 填完回来重跑本命令；在此之前 build 的成品（preview.html / payload.json）已经可以看",
            ],
            "config_searched": [str(p) for p in config_candidates()],
        }, ensure_ascii=False, indent=1))
        return 2

    md = Path(args.md)
    if not md.is_absolute():
        md = ROOT / md
    piece = load_piece(md)
    if author and not piece.author:
        piece.author = author

    out = out_dir(md)
    img_dir = out / "img"
    mf = out / "manifest.json"
    if not mf.is_file() or not (img_dir / "cover-2.35x1.png").is_file():
        raise SystemExit(f"这篇还没有渲染产物：{out}\n→ 先跑 build --md {md}")

    # 产物归属校验：目录里的东西必须确实是这篇稿子生成的。
    # 没有这一步，"改了稿子忘了重跑 build"会把旧图配到新正文上，而页面看起来完全正常。
    built = json.loads(mf.read_text(encoding="utf-8"))
    if built.get("title") != piece.title:
        raise SystemExit(
            f"产物和稿件对不上：{out} 里的产物属于《{built.get('title')}》，"
            f"当前稿件是《{piece.title}》\n→ 先重跑 build --md {md}")

    # 只上传这篇真正引用的卡片；未定义的 key 在 md_to_html 里已经炸过。
    _, used = md_to_html(piece.body, {k: "" for k in CARDS})
    missing_files = [k for k in used if not (img_dir / f"card-{k}.png").is_file()]
    if missing_files:
        raise SystemExit(f"卡片图缺失：{missing_files}（{img_dir}）→ 重跑 build")

    # 产物漂移校验：正文或卡片文案改过、但没重跑 build，就拒绝发。
    # 只比标题不够 —— 标题能不变，正文能改，卡片文案也能改，
    # 那样发出去的就是"旧图配新正文"，而草稿看上去完全正常。
    want = source_fingerprint(piece.body, used)
    got = built.get("fingerprint")
    if got and got != want:
        raise SystemExit(
            f"稿件或卡片文案在 build 之后改过了，产物已经漂移：\n"
            f"→ build 时指纹 {got[:16]}…，现在 {want[:16]}…\n"
            f"→ 重跑 build --md {md} 再发，否则发出去的是旧图配新正文。")

    plan = {
        "steps": [
            "GET  /cgi-bin/token",
            f"POST /cgi-bin/media/uploadimg ×{len(used)}（正文图 → mmbiz URL，<1MB/jpg|png）",
            "POST /cgi-bin/material/add_material?type=image（封面 → 永久 MediaID，10MB 内）",
            "POST /cgi-bin/draft/add（thumb_media_id + content）",
        ],
        "then": "人工到后台预览排版 → 自己点发布（本脚本不调 freepublish/submit）",
        "images": [f"card-{k}.png" for k in used],
        "cover": "cover-2.35x1.png",
        "out_dir": str(out),
    }
    if not args.apply:
        print(json.dumps({"ok": True, "dry": True, "stage": "send-plan",
                          "plan": plan, "config": str(cfg_path),
                          "secret_set": bool(secret)},
                         ensure_ascii=False, indent=1))
        return 0

    token = get_token(appid, secret)
    t0 = time.time()

    # 1) 正文图 → uploadimg
    urls: dict[str, str] = {}
    for key in used:
        urls[key] = wxapi.upload_content_image(token, img_dir / f"card-{key}.png")

    # 2) 封面 → 永久 MediaID（先 image，失败回退 thumb）
    cover = img_dir / "cover-2.35x1.png"
    thumb = img_dir / "cover-2.35x1-thumb.jpg"
    thumb_media_id = wxapi.add_material(token, cover, "image")
    cover_via = "image"
    if not thumb_media_id and thumb.is_file():
        thumb_media_id = wxapi.add_material(token, thumb, "thumb")
        cover_via = "thumb"

    html = md_to_html(piece.body, urls)[0]
    leftover = re.findall(r"__UPLOADIMG_[a-z0-9\-]+__", html)
    if leftover:
        raise SystemExit(f"占位符没替换干净：{leftover}（会导致正文吞图）")

    payload = wxapi.build_article(
        title=piece.title, author=piece.author, digest=piece.digest,
        content=html, thumb_media_id=thumb_media_id,
        crop_percent_list=_crop_list(),
    )

    res = wxapi.draft_add(token, payload)

    # 3) 封面 MediaID 不被接受时，用 thumb 重试一次（40007 invalid media_id 的常见来源）
    retried = False
    if res.get("errcode") in (40007, 40004) and cover_via == "image" and thumb.is_file():
        mid = wxapi.add_material(token, thumb, "thumb")
        if mid:
            payload["articles"][0]["thumb_media_id"] = mid
            res = wxapi.draft_add(token, payload)
            cover_via, retried = "thumb", True

    ok = bool(res.get("media_id"))
    print(json.dumps({
        "ok": ok,
        "stage": "draft",
        "elapsed_s": round(time.time() - t0, 1),
        "media_id": res.get("media_id", ""),
        "cover_via": cover_via,
        "cover_retried": retried,
        "content_chars": len(html),
        "content_bytes": len(html.encode("utf-8")),
        "uploaded": urls,
        "error": "" if ok else str(_redact(res)),
        "next": "到公众平台 → 草稿箱 打开这篇，检查排版与封面裁切，再自己点发布" if ok else "",
    }, ensure_ascii=False, indent=1))
    return 0 if ok else 1


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="wechat_draft.py", description="公众号发布件：图 + 排版 + 草稿箱")
    sub = ap.add_subparsers(dest="cmd", required=True)

    b = sub.add_parser("build", help="渲染图片 + 生成 preview.html / payload.json（不发请求）")
    b.add_argument("--md", required=True, help="发布件 Markdown 路径")

    s = sub.add_parser("send", help="推到草稿箱（缺省只打印计划）")
    s.add_argument("--md", required=True, help="发布件 Markdown 路径")
    s.add_argument("--apply", action="store_true", help="真的调接口（缺省干跑）")

    args = ap.parse_args(argv)
    return cmd_build(args) if args.cmd == "build" else cmd_send(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
