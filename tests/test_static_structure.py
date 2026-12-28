"""H 轮：静态页结构契约。

用户报「记忆和 agent 模块都是一样的，没什么其他内容」，真因不是数据、不是后端：
F 轮的 F3-MEM 补丁锚点吞掉了 `#tab-skills` 的收尾 `</div>`，于是 `#tab-memory` 与
`#tab-agent` 被嵌进默认 `hidden` 的 `#tab-skills` 里——页签切换逻辑把 `hidden` 正确设了，
但两个子面板的可见性被祖先的 `hidden` 吃掉，永远看不到内容。

这类缺陷 pytest / cargo / 补丁层**全绿**（补丁层只验「锚点命中」，不验「产物是合法
DOM」），只有真打开浏览器才暴露。故在此立契约：静态页必须结构自洽。

测的是结构不测文案——文案会改，结构不该坏。
"""
from __future__ import annotations

import unittest
from collections import Counter
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
INDEX = ROOT / "runtime" / "crates" / "host" / "web-dist" / "index.html"

VOID = {"br", "hr", "img", "input", "meta", "link", "source", "area", "col",
        "embed", "param", "track", "wbr"}

# 7 个设置页签。改造前这里只有 5 个（im / publish 没进契约），
# 因为下面那条断言不比集合全等，所以少写两个也不红——契约漏项本身就是缺陷。
TABS = ("tab-llm", "tab-tools", "tab-skills", "tab-memory", "tab-agent",
        "tab-im", "tab-publish")


class _Struct(HTMLParser):
    """记录 id 计数、各页签的祖先 id/class 链、标签配对情况。"""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.ids: Counter[str] = Counter()
        self.chains: dict[str, list[str]] = {}
        self.stack: list[tuple[str, str | None, str | None]] = []
        self.implicit_close: list[str] = []
        self.extra_close: list[str] = []

    def handle_starttag(self, tag, attrs):
        d = dict(attrs)
        i = d.get("id")
        if i:
            self.ids[i] += 1
            if i in TABS:
                self.chains[i] = [x[1] or x[2] or x[0] for x in self.stack]
        if tag in VOID:
            return
        self.stack.append((tag, i, d.get("class")))

    def handle_endtag(self, tag):
        if tag in VOID:
            return
        for k in range(len(self.stack) - 1, -1, -1):
            if self.stack[k][0] == tag:
                if k != len(self.stack) - 1:
                    self.implicit_close.append(
                        f"</{tag}> 隐式关闭了 " + ", ".join(
                            f"<{x[0]}{'#' + x[1] if x[1] else ''}>"
                            for x in self.stack[k + 1:])
                    )
                del self.stack[k:]
                return
        self.extra_close.append(f"多余的 </{tag}>")


def parse() -> _Struct:
    p = _Struct()
    p.feed(INDEX.read_text(encoding="utf-8"))
    return p


class StaticStructure(unittest.TestCase):
    """静态页要么结构自洽，要么这里红——不靠人去点浏览器发现。"""

    def test_no_duplicate_id(self):
        """id 重复会让 $() 取到错误节点：顶栏 conn/status 曾整组重复。"""
        dups = {k: v for k, v in parse().ids.items() if v > 1}
        self.assertEqual(dups, {}, f"存在重复 id（getElementById 只取第一个）: {dups}")

    def test_tags_balanced(self):
        """标签必须成对：隐式关闭 = 作者少写了闭合，是嵌入错误的前兆。"""
        p = parse()
        self.assertEqual(p.extra_close, [], "有多余的闭合标签")
        self.assertEqual(p.implicit_close, [], "有标签未显式闭合（被祖先隐式关闭）")
        self.assertEqual(p.stack, [], "有标签到文件末尾仍未闭合")

    def test_tabs_are_siblings(self):
        """五个设置页签必须是同一层兄弟。

        这是 H 轮那个 bug 的定点回归：任一面板嵌进另一个 hidden 面板，
        点该页签就永远看不到内容——而 hidden 标志位本身是对的，查 JS 查不出来。
        """
        p = parse()
        missing = [t for t in TABS if t not in p.chains]
        self.assertEqual(missing, [], f"页签缺失: {missing}")
        parents = {t: tuple(p.chains[t]) for t in TABS}
        distinct = set(parents.values())
        self.assertEqual(
            len(distinct), 1,
            "页签不在同一父节点下（嵌套会让 hidden 祖先吃掉子面板可见性）: "
            + repr(parents),
        )
        # 进一步：父链里不能出现另一个页签 id
        for name, chain in parents.items():
            others = [c for c in chain if c in TABS and c != name]
            self.assertEqual(others, [], f"{name} 被嵌在 {others} 内部")

    def test_body_wrapper_not_nested(self):
        """设置抽屉的 .body 容器只应出现一次（曾重复嵌套一层）。"""
        src = INDEX.read_text(encoding="utf-8")
        self.assertEqual(
            src.count('<div class="body">'), 1,
            '设置抽屉里 <div class="body"> 应恰有 1 个（重复嵌套会打乱高度/滚动）',
        )

    def test_every_tab_has_toggle_route(self):
        """切换逻辑列出的页签集合必须与实际 DOM 里的页签集合一致。

        防「加了面板忘了接切换」与「删了面板留下死引用」两种漂移。

        名单的单一事实源是 vendor/app-settings-manifest.js（window.RSI_SETTINGS），
        切换逻辑由它派生。改造前这里数的是 app-settings.js 里的字面量——
        那条判据能过，却过不了「名单本身是错的」（"channels" 就在名单里活了很久）。
        所以现在两侧都读：manifest 必须覆盖全部 DOM 页签，且 JS 必须真的用派生名单。
        """
        p = parse()
        man = (ROOT / "runtime" / "crates" / "host" / "web-dist"
               / "vendor" / "app-settings-manifest.js").read_text(encoding="utf-8")
        js = (ROOT / "runtime" / "crates" / "host" / "web-dist"
              / "vendor" / "app-settings.js").read_text(encoding="utf-8")
        listed = [t.replace("tab-", "") for t in TABS if f'tab: "{t.replace("tab-", "")}"' in man]
        self.assertEqual(sorted(listed), sorted(t.replace("tab-", "") for t in TABS),
                         f"manifest 缺页签：DOM={sorted(p.chains)} manifest={sorted(listed)}")
        self.assertIn("window.rsiSettingTabs", js, "切换逻辑没有用 manifest 派生名单")
        # 反向：DOM 里也不能缺 manifest 登记过的面板容器
        extra = [t for t in TABS if t not in p.chains]
        self.assertEqual(extra, [], f"DOM 缺页签容器: {extra}")


class LauncherReadinessContract(unittest.TestCase):
    """I-20261109-01「重启后 web 页面等半天」的定点回归。

    真因：run.cmd 用固定 `timeout /t 4` 之后无脑开浏览器，而 `cargo run` 是
    **先编译再启动**——实测有改动时全量重编 ~25s、只动 agent-loop 也 ~2s，
    编译完 assemble 还要 ~3.1s（bash 沙箱探测 + provider ping + 技能预热）
    才 bind 端口。浏览器在编译期就被打开，用户看到白屏，等多久取决于编译。

    契约：启动器不得再用固定延时开页面，必须等端口真就绪。
    """

    def test_no_fixed_delay_browser_open(self):
        src = (ROOT / "run.cmd").read_text(encoding="utf-8", errors="replace")
        self.assertNotIn(
            "timeout /t 4 /nobreak >nul & start http://",
            src,
            "run.cmd 又回到了「固定等 4 秒就开浏览器」——重启后会白屏，等多久取决于编译耗时",
        )

    def test_opens_browser_after_readiness_probe(self):
        src = (ROOT / "run.cmd").read_text(encoding="utf-8", errors="replace")
        self.assertIn("wait-host-ready.ps1", src,
                      "run.cmd 应调用就绪探测脚本，而不是无脑开页面")
        self.assertRegex(src, r"wait-host-ready\.ps1\"\s+-Url",
                         "就绪探测必须传入真实地址")

    def test_readiness_script_waits_and_times_out(self):
        """探测脚本必须「就绪才开」且「有上限」，否则会永久挂着或静默失败。"""
        ps = (ROOT / "scripts" / "wait-host-ready.ps1").read_text(encoding="utf-8")
        self.assertIn("Invoke-WebRequest", ps, "必须有真实 HTTP 探测")
        self.assertIn("TimeoutSecs", ps, "必须有超时上限")
        self.assertIn("Start-Process $Url", ps, "就绪后才打开浏览器")
        # 退出码：成功 0 / 超时非 0（让 run.cmd 能区分）
        self.assertIn("exit 0", ps)
        self.assertRegex(ps, r"exit\s+7", "超时必须返回非 0，便于上层判断")

    def test_bots_overlay_never_blocks_panel(self):
        """Bots 副标题不得与子弹层共用 .bots-sub，且 [hidden] 子弹层必须真正隐藏。"""
        js = (ROOT / "runtime/crates/host/web-dist/vendor/app-bots.js").read_text(encoding="utf-8")
        css = (ROOT / "runtime/crates/host/web-dist/vendor/app-bots.css").read_text(encoding="utf-8")
        self.assertIn('class="bots-head-sub"', js)
        self.assertNotIn("'<div class=\"bots-sub\">跨项目共享", js)
        self.assertIn(".bots-sub[hidden] { display: none !important; }", css)

    def test_extensions_hub_three_tabs_and_plugins_api_wiring(self):
        """左栏第 4 标签为「扩展」，含插件 / 外部 Agent / Skill 三子页，且不占用 data-tab 契约。"""
        html = (ROOT / "runtime/crates/host/web-dist/index.html").read_text(encoding="utf-8")
        hub = (ROOT / "runtime/crates/host/web-dist/vendor/orca-hub.js").read_text(encoding="utf-8")
        plug = (ROOT / "runtime/crates/host/web-dist/vendor/hub-plugins.js").read_text(encoding="utf-8")
        css = (ROOT / "runtime/crates/host/web-dist/vendor/orca-hub.css").read_text(encoding="utf-8")
        self.assertIn('<span class="mn-t">扩展</span>', html)
        self.assertIn('/vendor/hub-plugins.js', html)
        self.assertLess(html.index('/vendor/hub-plugins.js'), html.index('/vendor/orca-hub.js'))
        for key in ('key: "plugins"', 'key: "agents"', 'key: "skills"'):
            self.assertIn(key, hub)
        self.assertIn('data-hub-tab=', hub)
        self.assertIn('data-ext-sub=', hub)
        self.assertNotIn('data-tab="plugins"', html)
        self.assertTrue(plug.lstrip().startswith("/*") and "(() => {" in plug[:400])
        self.assertIn("/api/magpie-plugins", plug)
        self.assertIn("[data-mp-login-banner][hidden] { display: none !important; }", css)
        rs = (ROOT / "runtime/crates/host/src/web/mod.rs").read_text(encoding="utf-8")
        for ep in ('"/api/magpie-plugins"', '"/api/magpie-plugins/action"', '"/api/magpie-plugins/login"', '"/api/magpie-plugins/login-status"'):
            self.assertIn(ep, rs)


if __name__ == "__main__":
    unittest.main()
