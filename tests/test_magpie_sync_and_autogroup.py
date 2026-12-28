"""Magpie 双端渠道同步、交互式登录、自定义 Auto 路由组与品牌 Logo 的静态契约回归。

背景（对应用户反馈）：
1. 左栏「扩展 → 插件（模型与积分）」与「设置 → 本地网关」的登录渠道必须同源同步；
   扩展新装插件后，设置里立刻能登录同一批渠道。
2. 京东 JoyClaw 等渠道没有网页 OAuth（只有本机导入 / ptKey / API Key），旧实现默认误选
   「本机导入」且不展示插件真实报错，用户表现为「点了登录网页弹不出来」。交互式登录必须
   保留 stdin、把密钥/授权码输入放进面板，并明示哪种方式不弹网页。
3. 用户可以按关键词搜索模型、勾选多个平台的同名/同系列模型，自由命名（如 deepseek-4.1-flash）
   编成自定义 Auto 组（group/<slug>），并在模型选择器里选用后自动路由。
4. 扩展渠道、模型 chips、外部 Agent（Claude Code / Codex 等）必须有具体品牌 Logo，与设置统一。
"""
from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WEB = ROOT / "runtime" / "crates" / "host" / "web-dist"
HOST_SRC = ROOT / "runtime" / "crates" / "host" / "src"


def read(p: Path) -> str:
    return p.read_text(encoding="utf-8")


class SharedBackendDataAndRoutes(unittest.TestCase):
    def setUp(self):
        self.mp_rs = read(HOST_SRC / "web" / "api" / "magpie_plugins.rs")
        self.misc_rs = read(HOST_SRC / "web" / "api" / "misc.rs")
        self.api_mod = read(HOST_SRC / "web" / "api" / "mod.rs")
        self.web_mod = read(HOST_SRC / "web" / "mod.rs")

    def test_login_input_open_cancel_routes_registered(self):
        for route in (
            "magpie-plugins/login-input",
            "magpie-plugins/login-open",
            "magpie-plugins/login-cancel",
        ):
            self.assertIn(route, self.web_mod, f"缺少路由 {route}")
        for fn in (
            "magpie_plugins_login_input",
            "magpie_plugins_login_open",
            "magpie_plugins_login_cancel",
        ):
            self.assertIn(fn, self.api_mod, f"api/mod.rs 未导出 {fn}")

    def test_upstream_and_settings_share_same_provider_source(self):
        # 设置页 upstream/providers 必须复用 Magpie 插件同一摘要函数，不能各跑各的 CLI
        self.assertIn("cached_provider_summaries()", self.misc_rs)
        up_fn = self.misc_rs[self.misc_rs.index("async fn upstream_providers"):]
        up_fn = up_fn[: up_fn.index("\n}\n") + 2]
        self.assertNotIn("Command::new", up_fn, "upstream_providers 不应再自己拼 CLI 调用")
        # 设置页登录也必须走同一个登录任务引擎（两端看到同一份 login-status）
        ul = self.misc_rs[self.misc_rs.index("async fn upstream_login"):]
        ul = ul[: ul.index("\n}\n") + 2]
        self.assertIn("magpie_plugins_login_start", ul)

    def test_login_child_keeps_stdin_and_long_timeout(self):
        self.assertIn("Stdio::piped()", self.mp_rs, "登录子进程必须 pipe stdin 以支持密钥/Code 回填")
        self.assertIn("from_secs(600)", self.mp_rs, "CLI 自身超时 10 分钟，外层超时须对齐 600s")
        self.assertIn("login_ios()", self.mp_rs, "必须持有子进程 stdin 句柄用于写入用户输入")
        self.assertIn("open_url_in_browser", self.mp_rs, "必须支持通过系统浏览器打开登录 URL")
        self.assertIn("kill_pid_tree", self.mp_rs, "取消登录必须清理整个进程树")
        # 密钥原文不能写进轮询日志
        self.assertIn("[已提交一项输入]", self.mp_rs)

    def test_provider_summary_carries_icon_and_method_kind(self):
        for frag in ('"icon": icon', '"kind": method_kind(m)', '"keyless"'):
            self.assertIn(frag, self.mp_rs)
        # pick_method 默认顺序必须优先网页/表单，其次非本机导入方式
        self.assertIn('for kind in ["browser", "oauth", "form"]', self.mp_rs)
        self.assertIn('method_kind(m) != "local-import"', self.mp_rs)


class CustomAutoGroupAndModelCatalog(unittest.TestCase):
    def test_group_prefix_treated_as_route_group_in_adapter(self):
        py = read(ROOT / "runtime" / "plugins" / "llm_adapter" / "providers" / "openai_compat.py")
        self.assertIn('mid.startswith("auto/") or mid.startswith("group/")', py)

    def test_shared_auto_builder_free_name_default_group_prefix(self):
        js = read(WEB / "vendor" / "magpie-ui.js")
        self.assertIn("createAutoGroupBuilder", js)
        self.assertIn("window.RSI_MagpieUI", js)
        # 默认自由命名（autoMode 初值为 false），生成 group/<slug>
        self.assertIn("autoMode: false", js)
        self.assertIn('"group/" + sl', js)
        # 同名跨平台归并 + 多词搜索 + 模型/平台双 Logo
        self.assertIn("data-mbu-merge-name", js)
        self.assertIn("providerLogo", js)
        self.assertIn("modelLogo", js)


class FrontendSyncAndLoginPanelContract(unittest.TestCase):
    def setUp(self):
        self.settings_js = read(WEB / "vendor" / "app-settings.js")
        self.hub_js = read(WEB / "vendor" / "hub-plugins.js")
        self.html = read(WEB / "index.html")
        self.css = read(WEB / "style.css")

    def test_magpie_ui_script_loaded_before_consumers(self):
        i_shared = self.html.index("/vendor/magpie-ui.js")
        for consumer in ("/vendor/app-settings.js", "/vendor/app-external.js", "/vendor/hub-plugins.js"):
            self.assertLess(i_shared, self.html.index(consumer), f"magpie-ui.js 必须先于 {consumer} 加载")

    def test_settings_channels_not_sticky_latch_and_mounts_login_box(self):
        self.assertIn("checkinProvidersTs", self.settings_js)
        self.assertIn('window.addEventListener("rsi:magpie-changed"', self.settings_js)
        self.assertIn("up-ch-login-slot", self.settings_js)
        # 回归：设置卡片内登录必须把 lbox.el 挂进 slot，否则登录框不在 DOM 里用户看不到
        self.assertIn("slot.appendChild(lbox.el)", self.settings_js)
        self.assertIn('setAttribute("data-up-login", p.id)', self.settings_js)
        self.assertIn("RSI_MagpieUI.createLoginBox", self.settings_js)

    def test_login_box_preserves_typing_across_polling(self):
        shared = read(WEB / "vendor" / "magpie-ui.js")
        self.assertIn("lastAwaitingSig", shared)
        # 取消按钮走后端 /login-cancel
        self.assertIn('"/api/magpie-plugins/login-cancel"', shared)
        self.assertIn('"/api/magpie-plugins/login-input"', shared)
        self.assertIn('"/api/magpie-plugins/login-open"', shared)

    def test_hub_overview_race_guard_and_inline_login_slots(self):
        # 回归：旧实现 mp.loading 为真直接 return，且旧 root 脱离 DOM 后连 mp.overview 都不写，卡死在加载中
        self.assertIn("mp.rootEl", self.hub_js)
        self.assertIn("activeMpRoot()", self.hub_js)
        self.assertIn("mp.overviewGen", self.hub_js)
        self.assertIn('data-mp-lslot="${esc(p.id)}"', self.hub_js)
        self.assertIn("data-mp-autobuilder", self.hub_js)

    def test_hub_and_settings_legacy_form_removed_cleanly(self):
        for dead in ("id=\"rg-name\"", "id=\"rg-members\"", "id=\"rg-routing\""):
            self.assertNotIn(dead, self.html)
        self.assertIn('id="rg-builder"', self.html)
        manifest = read(WEB / "vendor" / "app-settings-manifest.js")
        self.assertNotIn('anchor: "rg-name"', manifest)
        self.assertIn('anchor: "rg-builder"', manifest)

    def test_new_overlay_panels_have_explicit_hidden_rules(self):
        for sel in (
            ".mbu-login-box[hidden]",
            ".mbu-login-links[hidden]",
            ".mbu-login-input[hidden]",
            ".mbu-ag-created[hidden]",
        ):
            pat = re.escape(sel) + r"\s*\{\s*display:\s*none\s*!important"
            self.assertRegex(self.css, pat, f"缺少 {sel} 的 display:none !important 保护")


class BrandLogosContract(unittest.TestCase):
    def test_official_claudecode_codex_svgs_and_exports(self):
        s = read(WEB / "vendor" / "app-settings.js")
        for key in ("claudecode", "codex"):
            self.assertRegex(s, rf"\b{key}:\s*['\"]`?<svg|{key}:\s*`<svg|\"{key}\":", f"ICONS 缺少 {key}")
        self.assertIn("D97757", s, "Claude Code 官方橙 #D97757 应保留")
        self.assertIn("rsi-codex-grad", s, "Codex 渐变 id 须改名防冲突")
        self.assertIn("window.RSI_PROVIDER_LOGO", s)
        self.assertIn("window.RSI_PLATFORM_ICON_KEY", s)
        self.assertIn("window.RSI_MODEL_LOGO", s)
        self.assertIn('name.indexOf("group/") === 0', s)

    def test_external_agent_presets_and_hub_use_logos(self):
        ex_js = read(WEB / "vendor" / "app-external.js")
        ex_css = read(WEB / "vendor" / "app-external.css")
        self.assertIn("presetLogoHtml", ex_js)
        for brand in ("claudecode", "codex"):
            self.assertIn(brand, ex_js)
        self.assertIn(".excli-logo", ex_css)
        hub = read(WEB / "vendor" / "hub-plugins.js")
        self.assertIn("mp-card-logo-i", hub)
        self.assertIn("mp-pico", hub)
        self.assertIn("mp-chip-ico", hub)


if __name__ == "__main__":
    unittest.main()
