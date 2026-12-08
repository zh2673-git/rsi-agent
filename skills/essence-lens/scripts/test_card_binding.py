# -*- coding: utf-8 -*-
"""卡片绑定闸门回归测试。

为什么要有这个文件：串图事故（工作稿配上理性与感性的回路图）是**静默**的 ——
稿件标题对、manifest 对、图片文件也在，只有图片内容属于另一篇稿。
闸门写进 md_to_html 之后，如果没有回归测试，下一次改卡片文案或改图注的人
很可能顺手把绑定词改掉，闸门就名存实亡了。

跑法：  python scripts/test_card_binding.py
返回码：0 = 全过；1 = 有失败
"""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import wechat_draft as W  # noqa: E402

MDS = [
    "公众号-理性与感性-发布件.md", "公众号-自我-发布件.md", "公众号-系统-发布件.md",
    "公众号-规则-发布件.md", "公众号-工作-发布件.md",
]

allok = True


def expect_block(tag: str, body: str) -> None:
    """这段 body 必须被闸门拦下。"""
    global allok
    try:
        W.md_to_html(body, {k: "" for k in W.CARDS})
    except SystemExit as e:
        print(f"OK   {tag} 被拦：{str(e).splitlines()[0]}")
        print(f"       {str(e).splitlines()[1].strip()}")
        return
    allok = False
    print(f"FAIL {tag} 没报错！闸门失效了")


def expect_pass(tag: str, body: str) -> None:
    global allok
    try:
        W.md_to_html(body, {k: "" for k in W.CARDS})
        print(f"OK   {tag} 通过")
    except SystemExit as e:
        allok = False
        print(f"FAIL {tag} 被误拦：{str(e).splitlines()[0]}")


print("=== 正例：每篇稿的每个 card 引用都要通过闸门 ===")
for md in MDS:
    piece = W.load_piece(ROOT / "outputs" / md)
    try:
        _, used = W.md_to_html(piece.body, {k: "" for k in W.CARDS})
        print(f"OK   {md}: {used}")
    except SystemExit as e:
        allok = False
        print(f"FAIL {md}: {e}")

print("\n=== 负例 1：历史真事故 —— 工作稿散文配理性与感性卡 ===")
WORK_PROSE = "回路：第一个出现的不是动作；他者取用，才让偏离回到目的。"
expect_block(
    "1a 图注也照抄理性与感性那句",
    f"---\ntitle: x\n---\n\n{WORK_PROSE}\n\n"
    "![回路的顺序是锁死的：不能先有理性。](card:rx-loop)\n")
expect_block(
    "1b 图注是本篇自己的，配别人的卡",
    f"---\ntitle: x\n---\n\n{WORK_PROSE}\n\n"
    f"![{WORK_PROSE}](card:rx-loop)\n")

print("\n=== 负例 2：本篇的卡配别篇的图注 ===")
expect_block(
    "2 work-loop + 理性与感性图注",
    "---\ntitle: x\n---\n\n"
    "![回路的顺序是锁死的：不能先有理性。](card:work-loop)\n")

print("\n=== 负例 3：未登记的 key ===")
expect_block("3 no-such-card",
             "---\ntitle: x\n---\n\n![随便](card:no-such-card)\n")

print("\n=== 负例 4：跨卡组合（图注合法但 key 是别的卡）===")
for key, cap in [("work-loop", "顺序是锁死的"), ("rx-loop", "他者取用"),
                 ("self-two", "他者取用"), ("rule-cache", "他者取用")]:
    expect_block(f"4 {key} + 「{cap}」",
                 f"---\ntitle: x\n---\n\n![{cap}](card:{key})\n")

print("\n=== 负例 5：注册表自检（绑定词缺失 / 跨卡重复）===")
for tag, mutate in (
    ("绑定词不在卡上",
     lambda C: C.__setitem__("work-loop", (*C["work-loop"][:2], ("这是卡上没有的字",)))),
    ("绑定词跨卡重复",
     lambda C: (C.__setitem__("work-loop", (*C["work-loop"][:2], ("第04步",))),
                C.__setitem__("rx-loop", (*C["rx-loop"][:2], ("第04步",))))),
):
    saved = dict(W.CARDS)
    try:
        mutate(W.CARDS)
        W._validate_card_registry()
        allok = False
        print(f"FAIL 5 {tag} 没报错")
    except SystemExit as e:
        print(f"OK   5 {tag} 被拦：{str(e).splitlines()[0]}")
    finally:
        W.CARDS.clear()
        W.CARDS.update(saved)
        W._validate_card_registry()

print("\n=== 复查：每个绑定词在对应卡的渲染文本里，且全局唯一 ===")
for key, (_desc, _fn, binds) in W.CARDS.items():
    t = W.card_text(key)
    for b in binds:
        others = [o for o in W.CARDS if o != key and b in W.card_text(o)]
        if not (b in t and not others):
            allok = False
            print(f"FAIL {key} {b!r} 在卡上={b in t} 撞词={others}")
print("（无 FAIL 行即全部唯一且都在卡上）")

print("\n=== 复查：跨稿不得有字节完全相同的卡片图 ===")
import hashlib
seen: dict[str, Path] = {}
for d in sorted((ROOT / "outputs" / "wechat").iterdir()):
    if not d.is_dir():
        continue
    for p in sorted((d / "img").glob("card-*.png")):
        h = hashlib.sha256(p.read_bytes()).hexdigest()
        if h in seen:
            allok = False
            print(f"FAIL {seen[h]} == {p}")
        else:
            seen[h] = p
print(f"（共 {len(seen)} 张卡图，无 FAIL 行即互不相同）")

print(f"\n总结果：{'全部通过' if allok else '有失败'}")
sys.exit(0 if allok else 1)
