"""0.2.0 技能总仓库安装通道：跨语言契约 + 前端接线 + 拒绝路径。

为什么这个文件存在（而不是只靠 Rust 单测）：
  1. **顺序契约**：`GET /api/skills/catalog` 必须排在泛化的 `GET /api/skills/<name>`
     之前。Rust 的 match 首命中即生效，写反了不会有编译错误、不会有单测失败，
     只会在活体上把 `catalog` 当成技能名读成 404。这条只能在源码里按 index 比。
  2. **零新依赖**：安装器是 python 子进程，宿主侧不许为此引 HTTP/压缩库——
     一旦有人「顺手加个 reqwest」，打包体积和交叉编译面立刻变。
  3. **前端接线**：按钮/面板的 id 与 JS 里取的 id 必须同名，且 JS 真的调了这两个
     端点。前端没有单测，id 拼错的表现是「点了没反应」，最难查。
  4. **安装器的拒绝路径**：哈希不符必须拒绝落盘，不能是警告。

不起 host 进程：HTTP 层行为由 `web::api::skills::tests` + 手工 e2e 覆盖；
这里保证「不装 host 也能跑红」的契约。
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HOST = ROOT / "runtime" / "crates" / "host"
WEB_MOD = HOST / "src" / "web" / "mod.rs"
API_MOD = HOST / "src" / "web" / "api" / "mod.rs"
SKILLS_RS = HOST / "src" / "web" / "api" / "skills.rs"
HOST_TOML = HOST / "Cargo.toml"
INDEX = HOST / "web-dist" / "index.html"
SETTINGS_JS = HOST / "web-dist" / "vendor" / "app-settings.js"
INSTALLER = ROOT / "scripts" / "skill_install.py"


def read(p: Path) -> str:
    return p.read_text(encoding="utf-8")


def run_installer(*args: str, timeout: int = 240) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(INSTALLER), *args],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
        timeout=timeout, cwd=str(ROOT),
    )


class RouteOrderTest(unittest.TestCase):
    """match 首个命中即生效——顺序就是行为，写反了只会在活体上 404。"""

    def test_catalog_and_install_routes_registered(self):
        src = read(WEB_MOD)
        self.assertIn('("GET", "/api/skills/catalog")', src)
        self.assertIn('("POST", "/api/skills/install")', src)

    def test_specific_routes_precede_generic_skill_name_route(self):
        src = read(WEB_MOD)
        generic = src.index('starts_with("/api/skills/")')
        for needle in ('"/api/skills/catalog"', '"/api/skills/install"'):
            self.assertLess(
                src.index(needle), generic,
                f"{needle} 必须排在泛化 starts_with(\"/api/skills/\") 之前，"
                f"否则会被当成技能名读成 404",
            )

    def test_no_get_install_or_post_catalog_confusion(self):
        """方法不许混：catalog 只读（GET），install 有副作用（POST）。"""
        src = read(WEB_MOD)
        self.assertNotIn('("POST", "/api/skills/catalog")', src)
        self.assertNotIn('("GET", "/api/skills/install")', src)


class ExportContractTest(unittest.TestCase):
    """I07 的 skills re-export 行是既有补丁的幂等锚点，不能改。"""

    def test_i07_skills_reexport_line_is_untouched(self):
        src = read(API_MOD)
        self.assertIn(
            "pub(super) use skills::{delete_skill, get_skill, get_skills, put_skill};", src,
        )

    def test_new_exports_are_a_separate_later_line(self):
        src = read(API_MOD)
        old = src.index(
            "pub(super) use skills::{delete_skill, get_skill, get_skills, put_skill};"
        )
        new = src.index("pub(super) use skills::{get_skills_catalog, post_skill_install};")
        self.assertLess(old, new, "新增导出应另起一行插在既有行之后")

    def test_handlers_exist_with_expected_signatures(self):
        src = read(SKILLS_RS)
        self.assertIn("pub(crate) async fn get_skills_catalog", src)
        self.assertIn("pub(crate) async fn post_skill_install", src)


class NoNewDependencyTest(unittest.TestCase):
    """安装通道 = 校验入参 + 转发子进程 + 翻错误文案，不需要网络/压缩库。"""

    def test_host_crate_has_no_http_or_archive_deps(self):
        # 按「依赖名」判，不按子串：`target` / `start` 里都含 tar。
        lines = read(HOST_TOML).lower().splitlines()
        deps = [
            l.split("=", 1)[0].strip().strip('"')
            for l in lines
            if "=" in l and not l.strip().startswith("#")
        ]
        for bad in ("reqwest", "hyper", "ureq", "zip", "tar", "flate2", "zstd", "curl"):
            self.assertNotIn(
                bad, deps,
                f"host 依赖表出现 {bad}：下载/解包在 scripts/skill_install.py 里，宿主只转发",
            )

    def test_installer_is_a_subprocess_not_in_process_http(self):
        src = read(SKILLS_RS)
        self.assertIn("tokio::process::Command", src)
        self.assertIn("skill_install.py", src)


class InstallerCliContractTest(unittest.TestCase):
    """host 传给安装器的参数名必须真的存在，否则报 502「输出无法解析」。"""

    def test_installer_exists_and_declares_its_flags(self):
        self.assertTrue(INSTALLER.is_file(), "缺 scripts/skill_install.py")
        src = read(INSTALLER)
        for flag in ("--list", "--verify", "--dry-run", "--json", "--commit", "--to", "--jobs"):
            self.assertIn(f'"{flag}"', src, f"安装器缺参数 {flag}")

    def test_hash_contract_is_tree_v1_and_fails_closed(self):
        src = read(INSTALLER)
        self.assertIn('HASH_ALGO = "tree-v1"', src)
        self.assertIn("E_HASH_MISMATCH", src)
        self.assertIn("E_PRESET_PROTECTED", src)
        self.assertIn("OWNER_REPO = \"zh2673-git/skills\"", src)

    def test_list_json_shape_matches_host_contract(self):
        """host 只读 ok/commit/skills[]，前端只读 name/origin/state/sha256。"""
        r = run_installer("--list", "--json", "--to", str(ROOT / "skills"))
        if r.returncode == 3:
            self.skipTest(f"网络不可达（rc=3）：{r.stdout[:200]}")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        out = json.loads(r.stdout)
        self.assertTrue(out.get("ok"))
        self.assertTrue(out.get("commit"), "缺 commit：前端会显示「提交 ?」")
        self.assertIsInstance(out.get("skills"), list)
        self.assertTrue(out["skills"], "清单为空：registry 或网络有问题")
        for s in out["skills"]:
            self.assertIn("name", s)
            self.assertIn(s.get("state"), {"same", "differs", "missing"}, s)

    def test_unknown_skill_is_rejected_with_rc2(self):
        """未知技能名必须失败，不能静默返回空 results（那等于「装过了」）。"""
        r = run_installer("--json", "--dry-run", "--to", str(ROOT / "skills"),
                          "definitely-no-such-skill-xyz")
        if r.returncode == 3:
            self.skipTest("网络不可达")
        self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
        self.assertFalse(json.loads(r.stdout).get("ok"))


class InstallPathGuardTest(unittest.TestCase):
    """安装端点的三条不降级：名字合法、根固定、哈希照校。"""

    def _install_fn(self) -> str:
        src = read(SKILLS_RS)
        start = src.index("pub(crate) async fn post_skill_install")
        end = src.index("#[cfg(test)]", start)
        return src[start:end]

    def test_skill_name_is_validated_before_spawning(self):
        body = self._install_fn()
        self.assertIn("valid_skill_name", body, "安装前必须过与 PUT/DELETE 同一把尺")

    def test_target_root_is_fixed_by_config_not_by_request_body(self):
        body = self._install_fn()
        self.assertIn("crate::config::skills_dir()", body)
        # 请求体里不许带目标根：那会变成任意写盘
        self.assertNotIn('get("to")', body)
        self.assertNotIn('get("dest")', body)

    def test_batch_size_is_bounded(self):
        body = self._install_fn()
        self.assertRegex(body, r"names\.len\(\) > \d+", "批量安装必须有上限")


class FrontendWiringTest(unittest.TestCase):
    """按钮/面板 id 与 JS 取用的 id 必须同名——拼错的表现是「点了没反应」。"""

    def test_ids_exist_in_html(self):
        html = read(INDEX)
        for el_id in (
            "skill-catalog-toggle", "skills-catalog", "skills-catalog-q",
            "skills-catalog-reload", "skills-catalog-flash", "skills-catalog-list",
        ):
            self.assertIn(f'id="{el_id}"', html, f"index.html 缺 #{el_id}")

    def test_catalog_panel_is_collapsed_by_default(self):
        html = read(INDEX)
        m = re.search(r'<div id="skills-catalog"([^>]*)>', html)
        self.assertIsNotNone(m)
        self.assertIn("hidden", m.group(1), "仓库清单默认收起：它要访问网络，不该拖慢设置面板")

    def test_js_calls_both_endpoints(self):
        js = read(SETTINGS_JS)
        self.assertIn('api("GET", "/api/skills/catalog")', js)
        self.assertIn('api("POST", "/api/skills/install"', js)

    def test_js_reads_only_contract_fields(self):
        js = read(SETTINGS_JS)
        for field in ("state", "results"):
            self.assertIn(field, js)

    def test_no_full_page_reload_after_install(self):
        """装完只重拉清单：整页 reload 会丢掉用户正在编辑的技能草稿。"""
        js = read(SETTINGS_JS)
        self.assertNotIn("location.reload()", js)


if __name__ == "__main__":
    unittest.main()
