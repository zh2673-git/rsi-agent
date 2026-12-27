"""前端 JS 的「引用了从未声明的常量」静态守护。

为什么要有这条：`vendor/app-files.js` 里 `renderArtifactCard` 的模板串引用了
`PREVIEW_VIDEO_EXTS`，而这个常量在**整个仓库历史里从未被定义过**（`git log --all
-S "const PREVIEW_VIDEO_EXTS"` 为空）。后果不是「视频预览没了」这么轻——模板串求值时
就抛 ReferenceError，`el()` 根本没执行，**每一个产物卡片都渲染失败**；异常又被
`app-events.js` 的 `try { render(ev) } catch` 吞成一条 `console.warn`，页面不报错、
pytest 全绿、cargo 全绿，只有人盯着界面才发现卡片不见了。

`node --check` 抓不到它：那只是语法检查，未声明标识符是运行期 ReferenceError。
所以这里用「窄模式 + 全语料」的静态对账：只盯 `大写常量.includes(` / `.indexOf(` /
`.has(` / `.startsWith(` / `.endsWith(` 这一种形态（成员调用必然需要左值存在），
再去全语料找它的声明。实测这条窄模式在 web-dist 里只有 8 个使用点、0 假阳性，
便宜到可以每次跑。

不扫 monaco/xterm 等第三方大包：它们不是我们写的，混进来只会制造噪音。
"""
from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "runtime" / "crates" / "host" / "web-dist"

# 第三方包：不参与对账（不是我们的代码）
SKIP_DIRS = {"monaco", "xterm", "pdf", "mermaid"}

# 成员调用点：`FOO_BAR.includes(` / `FOO.has(` …（排除 obj.PROP、字符串、属性名）
USE = re.compile(
    r"(?<![\w$.])([A-Z][A-Z0-9_]{2,})\s*\.\s*(?:includes|indexOf|has|startsWith|endsWith)\s*\("
)

DECL = [
    re.compile(r"\b(?:const|let|var)\s+([A-Z][A-Z0-9_]*)\b"),
    re.compile(r"\bfunction\s+([A-Z][A-Z0-9_]*)\b"),
    re.compile(r"\bclass\s+([A-Z][A-Z0-9_]*)\b"),
    re.compile(r"\bwindow\.([A-Z][A-Z0-9_]*)\s*="),
    re.compile(r"\bwindow\[\s*[\"']([A-Z][A-Z0-9_]*)[\"']\s*\]\s*="),
]


def _js_files() -> list[Path]:
    return sorted(
        p for p in WEB.rglob("*.js")
        if not (set(p.relative_to(WEB).parts) & SKIP_DIRS)
    )


def _strip_noise(src: str) -> str:
    """去掉注释与字符串字面量，避免把注释里的示例代码当成真实引用。

    模板串保留 `${...}` 里的表达式——上一版 bug 就长在插值里，整段剥掉会把它藏起来。
    """
    out = re.sub(r"/\*.*?\*/", " ", src, flags=re.S)
    out = re.sub(r"`(?:[^`\\]|\\.)*`", _template_exprs, out, flags=re.S)
    out = re.sub(r"\"(?:[^\"\\\n]|\\.)*\"", " ", out)
    out = re.sub(r"'(?:[^'\\\n]|\\.)*'", " ", out)
    out = re.sub(r"(?m)//.*$", " ", out)
    return out


def _template_exprs(m: re.Match[str]) -> str:
    body = m.group(0)[1:-1]
    kept, buf, depth, i = [], [], 0, 0
    while i < len(body):
        ch = body[i]
        if ch == "$" and i + 1 < len(body) and body[i + 1] == "{":
            depth, buf, i = depth + 1, [], i + 2
            continue
        if depth and ch == "}":
            depth -= 1
            kept.append("".join(buf))
            i += 1
            continue
        if depth:
            buf.append(ch)
        i += 1
    return " " + " ".join(kept) + " "


class VendorJsIdentifiers(unittest.TestCase):
    def test_member_call_targets_are_declared(self):
        files = _js_files()
        self.assertTrue(files, "web-dist 下没找到 vendor JS，路径口径变了？")

        declared: set[str] = set()
        stripped: dict[Path, str] = {}
        for p in files:
            body = _strip_noise(p.read_text(encoding="utf-8", errors="replace"))
            stripped[p] = body
            for rx in DECL:
                declared.update(rx.findall(body))

        undeclared: list[str] = []
        for p, body in stripped.items():
            for m in USE.finditer(body):
                name = m.group(1)
                if name not in declared:
                    line = body[: m.start()].count("\n") + 1
                    undeclared.append(f"{p.relative_to(WEB)}:{line} 引用了未声明的 {name}")

        self.assertEqual(
            undeclared, [],
            "以下常量被使用但从未声明——运行期会是 ReferenceError（且常被 try/catch 吞掉）：\n  "
            + "\n  ".join(undeclared),
        )

    def test_artifact_card_ext_lists_are_declared(self):
        """上一版 bug 的具体形状：产物卡片的扩展名白名单必须全部真实存在。

        单独钉一遍，因为这条链断了的表现是「所有产物卡片静默消失」，
        值得比通用规则多一道显式断言。
        """
        js = (WEB / "vendor" / "app-files.js").read_text(encoding="utf-8")
        for const in ("PREVIEW_TEXT_EXTS", "PREVIEW_NATIVE_EXTS"):
            self.assertIn(f"const {const} = [", js, f"app-files.js 缺 {const} 定义")
        used = set(re.findall(r"(PREVIEW_[A-Z_]+)\.includes\(", js))
        self.assertTrue(used, "产物卡片没有按扩展名分流了？分流消失也该有人看一眼")
        for name in used:
            self.assertIn(f"const {name} = [", js, f"{name} 被使用但没有定义")

    def test_icon_consts_initialized_before_mpick_boot(self):
        """v0.4.0 线上事故防回归：localStorage 有常用模型时，bindMpick() 在顶层立即执行
        mpickRender → mpickPaintPins → modelLogoHtml。若 ICONS / MODEL_BRAND_RULES 声明在
        其后，会抛 TDZ ReferenceError 使 app-settings.js 整份中断——后面的 let sitePresets
        未初始化（外部 typeof 也报 is not defined）、window.RSI_MODEL_LOGO 未导出，
        连带表现为模型选择器报 sitePresets 未定义、LLM 供应商宫格消失、会话胶囊无模型图标。
        """
        s = (WEB / "vendor" / "app-settings.js").read_text(encoding="utf-8")
        boot_pos = s.index("mpickRender([], [], \"\");")
        for anchor in ("const ICONS = {", "const PLATFORM_ICONS = {", "const MODEL_BRAND_RULES = [",
                       "const MLOGO_COLORS = [", "window.RSI_MODEL_LOGO = modelLogoHtml;"):
            self.assertLess(s.index(anchor), boot_pos, f"{anchor} 声明在 mpick 顶层初始化之后，存在 TDZ 崩溃风险")
        wb = (WEB / "vendor" / "app-workbench.js").read_text(encoding="utf-8")
        bare = re.findall(r"(?<![\w$.])sitePresets\b", _strip_noise(wb))
        self.assertEqual(bare, [], "app-workbench.js 不应裸引用全局 let sitePresets，请走 window.RSI_SITE_PRESETS()")


if __name__ == "__main__":
    unittest.main()
