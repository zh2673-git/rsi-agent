"""P0：设置面板的单一事实源契约。

改造前，同一份「设置有哪些页签」写在 5 处各自维护：index.html 的 data-tab、
app-settings.js 的硬编码数组、能力总览的 data-goto、以及两个测试文件。加一个页签
要人工对齐 5 处，漏一处**不报错**——只是静默不一致。"channels" 就是这么活下来的：
它在切换名单里、在概览里没有、在 HTML 里从来没有过面板，点它什么都不发生。

所以这里锁三件事，都是「漂移了但不会报错」的那一类：

1. manifest 的每个 anchor 必须在 index.html 里真实存在（否则搜索结果点进去落空）；
2. 拼音表必须覆盖 manifest 文案里出现的每一个汉字（否则打首字母搜不到，
   而且是**部分**搜不到——用户只会觉得搜索时灵时不灵，不会想到是缺表）；
3. manifest 的 tab 集合 == HTML 里 data-tab 集合 == #tab-* 容器集合（三者互证）。

测的是**契约**不是实现：不测分组标题渲染成什么样、不测打分公式的具体权重。
"""
from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "runtime" / "crates" / "host" / "web-dist"
INDEX = WEB / "index.html"
MANIFEST = WEB / "vendor" / "app-settings-manifest.js"
PINYIN = WEB / "vendor" / "app-pinyin.js"
SHELL = WEB / "vendor" / "app-settings-shell.js"

CJK = re.compile(r"[\u4e00-\u9fff]")


def read(p: Path) -> str:
    return p.read_text(encoding="utf-8")


def strip_js_comments(src: str) -> str:
    """去掉 JS 注释。

    判据只该看**真的会进界面的字符串**：manifest 里大量中文注释在解释「为什么这么设计」，
    它们不进搜索索引。拿整份源码去比拼音表，缺的永远是注释里的字——
    那不是缺陷，是判据取错了范围（测试的红必须是「界面上真搜不到」，不能是「注释里有生词」）。
    """
    src = re.sub(r"/\*.*?\*/", "", src, flags=re.S)
    return re.sub(r"//[^\n]*", "", src)


def searchable_text() -> str:
    """manifest 里会出现在界面/搜索里的中文：页签标题、分组标题、字段标签、别名。"""
    src = strip_js_comments(read(MANIFEST))
    parts = re.findall(r'(?:title|label):\s*"([^"]*)"', src)
    for grp in re.findall(r"aliases:\s*\[([^\]]*)\]", src):
        parts.extend(re.findall(r'"([^"]*)"', grp))
    return "".join(parts)


def manifest_entries() -> list[dict]:
    """按源码顺序解析 manifest 的页签条目（不执行 JS，只读结构）。

    只取契约需要的那几个字段，用正则而不是 JSON.parse：manifest 里带注释、
    带函数定义，不是纯 JSON；为一个测试引入 JS 运行时是更重的依赖。
    """
    src = read(MANIFEST)
    out = []
    for m in re.finditer(
        r'\{\s*tab:\s*"([^"]+)",\s*title:\s*"([^"]*)",\s*group:\s*(null|"[^"]*"),(.*?)\n  \},',
        src,
        re.S,
    ):
        tab, title, group, body = m.group(1), m.group(2), m.group(3), m.group(4)
        anchors = re.findall(r'anchor:\s*"([^"]+)"', body)
        labels = re.findall(r'label:\s*"([^"]*)"', body)
        out.append({
            "tab": tab,
            "title": title,
            "group": None if group == "null" else group.strip('"'),
            "anchors": anchors,
            "labels": labels,
        })
    return out


class ManifestParseable(unittest.TestCase):
    def test_manifest_entries_found(self):
        ents = manifest_entries()
        self.assertGreaterEqual(len(ents), 7, f"只解析出 {len(ents)} 个页签条目（结构变了？）")
        tabs = [e["tab"] for e in ents]
        for want in ("llm", "tools", "skills", "memory", "agent", "im", "publish"):
            self.assertIn(want, tabs, f"manifest 缺页签 {want}")

    def test_no_ghost_tab(self):
        """channels 幽灵项的定点回归：它必须在任何名单里都不存在。

        它曾经同时活在切换数组与概览里，而 HTML 里从来没有 #tab-channels。
        判据写成「页签条目里没有 channels」，而不是「搜不到 channels 这个词」——
        本文件与 manifest 的注释里都还会提到它（那是解释，不是登记）。
        """
        tabs = [e["tab"] for e in manifest_entries()]
        self.assertNotIn("channels", tabs, "channels 是没有面板的幽灵页签，不该进 manifest")

    def test_every_tab_has_fields(self):
        for e in manifest_entries():
            self.assertTrue(e["anchors"], f"{e['tab']} 一个字段都没有，搜索永远搜不到它")


class AnchorsExist(unittest.TestCase):
    def test_every_anchor_exists_in_html(self):
        """搜索结果是「跳到某个 id」，锚点不在 = 点了没反应（最坏的一类：看起来正常）。"""
        html = read(INDEX)
        missing = []
        for e in manifest_entries():
            for a in e["anchors"]:
                if f'id="{a}"' not in html:
                    missing.append(f"{e['tab']} / {a}")
        self.assertEqual(missing, [], f"manifest 里的锚点在 index.html 里不存在: {missing}")

    def test_anchor_ids_unique_in_html(self):
        """重复 id 会让 getElementById 只取第一个，跳转落到看不见的那个上。"""
        # 先去掉 HTML 注释：#llm-model 在注释里被提过一次（解释它为什么保留在 DOM 里），
        # 那是说明文字不是第二个节点。判据要数的是**真实标签**。
        html = re.sub(r"<!--.*?-->", "", read(INDEX), flags=re.S)
        anchors = {a for e in manifest_entries() for a in e["anchors"]}
        dups = [a for a in anchors if html.count(f'id="{a}"') > 1]
        self.assertEqual(dups, [], f"锚点 id 在 HTML 里重复: {dups}")


class TabSetsAgree(unittest.TestCase):
    """三方互证：manifest == data-tab 按钮 == #tab-* 容器。"""

    def test_manifest_matches_html(self):
        html = read(INDEX)
        man = {e["tab"] for e in manifest_entries()}
        btns = set(re.findall(r'data-tab="([a-z0-9_-]+)"', html))
        boxes = set(re.findall(r'<div id="tab-([a-z0-9_-]+)"', html))
        self.assertEqual(man, btns, f"manifest 与导航按钮不一致：manifest={sorted(man)} html={sorted(btns)}")
        self.assertEqual(man, boxes, f"manifest 与面板容器不一致：manifest={sorted(man)} 容器={sorted(boxes)}")

    def test_tab_order_matches_manifest(self):
        """顺序也是内容：分组标题靠相邻比较插入，顺序错了组就串位。

        集合断言（test_manifest_matches_html）只能证明「不多不少」，
        抓不到「记忆排在 Agent 前面」这种漂移——而它会让左栏渲染成
        模型/能力/记忆/运行/进出，与 RSI_SETTINGS_GROUPS 的声明顺序矛盾。
        """
        html = re.sub(r"<!--.*?-->", "", read(INDEX), flags=re.S)
        man = [e["tab"] for e in manifest_entries()]
        btns = re.findall(r'data-tab="([a-z0-9_-]+)"', html)
        self.assertEqual(btns, man, f"导航按钮顺序与 manifest 不一致：按钮={btns} manifest={man}")

    def test_groups_appear_in_declared_order(self):
        """按 manifest 顺序做相邻比较，得到的组序必须与 RSI_SETTINGS_GROUPS 同序。

        相邻比较只保证「同一组连着」，组与组之间的先后由 manifest 排列决定；
        如果 manifest 里 agent 排在 memory 之后，组序就会变成 记忆→运行，
        与声明的 运行→记忆 相反。这条断言把「组序」也钉进测试。
        """
        src = read(MANIFEST)
        declared = re.findall(r'\{\s*key:\s*"([^"]+)",\s*title:', src)
        seen, used = set(), []
        for e in manifest_entries():
            g = e.get("group")
            if g and g not in seen:
                seen.add(g)
                used.append(g)
        self.assertEqual(used, declared, f"分组出现顺序与声明顺序不一致：实际={used} 声明={declared}")

    def test_no_orphan_tab_container(self):
        """反向：HTML 里有 #tab-x 但 manifest 没登记 = 点不到它的死面板。"""
        html = read(INDEX)
        man = {e["tab"] for e in manifest_entries()}
        boxes = set(re.findall(r'<div id="tab-([a-z0-9_-]+)"', html))
        self.assertEqual(boxes - man, set(), f"有面板没进 manifest（永远点不到）: {sorted(boxes - man)}")

    def test_groups_declared(self):
        """每个用到的 group 必须在 RSI_SETTINGS_GROUPS 里有标题，否则分组标题显示成 key。"""
        src = read(MANIFEST)
        declared = set(re.findall(r'\{\s*key:\s*"([^"]+)",\s*title:', src))
        used = {e["group"] for e in manifest_entries() if e["group"]}
        self.assertEqual(used - declared, set(), f"分组缺标题定义: {sorted(used - declared)}")


class PinyinCoverage(unittest.TestCase):
    """拼音首字母：缺一个字 = 那条设置打首字母搜不到，且只在特定查询下失效。"""

    def test_table_exists(self):
        src = read(PINYIN)
        self.assertIn("window.RSI_PY_INITIAL", src)
        self.assertIn("window.rsiPinyinInitials", src)

    def test_covers_every_cjk_char_in_manifest(self):
        table = set(re.findall(r'"([\u4e00-\u9fff])":\s*"[a-z]"', read(PINYIN)))
        self.assertGreater(len(table), 200, f"拼音表只有 {len(table)} 字，疑似生成失败")
        chars = set(CJK.findall(searchable_text()))
        missing = sorted(chars - table)
        self.assertEqual(missing, [], f"manifest 里这些汉字没有拼音首字母（打首字母搜不到）: {''.join(missing)}")

    def test_covers_group_titles(self):
        """分组标题（模型 / 能力 / 运行 / 记忆 / 进出）也要能打首字母搜到——
        它们在搜索索引里作为 group 标签出现。"""
        table = set(re.findall(r'"([\u4e00-\u9fff])":\s*"[a-z]"', read(PINYIN)))
        titles = re.findall(r'\{\s*key:\s*"[^"]+",\s*title:\s*"([^"]+)"',
                            strip_js_comments(read(MANIFEST)))
        chars = set(CJK.findall("".join(titles)))
        self.assertEqual(sorted(chars - table), [], f"分组标题有汉字缺拼音: {sorted(chars - table)}")


class ShellWiring(unittest.TestCase):
    """外壳脚本与页面的接线：少了任何一条，搜索/深链/分组都静默不工作。"""

    def setUp(self):
        self.html = read(INDEX)

    def test_scripts_ordered(self):
        """manifest 与 pinyin 必须排在 shell 与 settings 之前（defer 按文档序执行）。"""
        order = [
            self.html.index("/vendor/app-settings-manifest.js"),
            self.html.index("/vendor/app-pinyin.js"),
            self.html.index("/vendor/app-settings.js"),
            self.html.index("/vendor/app-settings-shell.js"),
        ]
        self.assertEqual(order, sorted(order), "脚本顺序不对：shell 读不到 manifest")

    def test_search_skeleton(self):
        for frag in ('id="set-search-open"', 'id="set-search"', 'id="set-q"',
                     'id="set-q-clear"', 'id="set-hits"', 'id="set-rail"'):
            self.assertIn(frag, self.html, f"缺搜索/导航骨架元素 {frag}")

    def test_shell_exports(self):
        js = read(SHELL)
        self.assertIn("window.rsiOpenSetting", js, "外壳没有导出统一入口（总览/搜索/深链要共用）")
        self.assertIn("window.rsiSettingsAudit", js, "外壳没有导出启动对账")
        self.assertIn("hashchange", js, "深链没有监听 hashchange")
        self.assertIn('block: "center"', js, "跳转没有把落点滚到视口中间")

    def test_settings_uses_derived_tabs(self):
        js = read(WEB / "vendor" / "app-settings.js")
        self.assertIn("window.rsiSettingTabs", js, "切换逻辑没有用 manifest 派生名单")
        self.assertNotIn('"channels"]', js, "app-settings.js 里仍有 channels 幽灵项")

    def test_overview_fills_channel_and_publish(self):
        js = read(WEB / "vendor" / "app-settings.js")
        body = js[js.index("function renderOverview"):]
        body = body[: body.index("\n}\n")]
        for k in ('ovSet("ov-im"', 'ovSet("ov-pub"'):
            self.assertIn(k, body, f"总览没给 {k} 填值（会一直显示 —）")
        self.assertNotIn("await api(", body, "renderOverview 不该发请求（取自缓存）")


if __name__ == "__main__":
    unittest.main()
