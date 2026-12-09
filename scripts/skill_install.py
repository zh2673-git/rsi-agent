#!/usr/bin/env python
"""技能安装器：从技能总仓库（zh2673-git/skills）按 commit 取文件 → 校验树哈希 → 落盘。

为什么是「python helper 由 host 调用」而不是在 Rust 里写下载：
  runtime/crates/host 的依赖表里没有 HTTP 客户端。为一个安装通道引 reqwest + rustls 是
  整棵依赖树；而宿主本来就在多处 spawn python（misc.rs::self_update_start 跑
  scripts/update_check.py）。沿用同一模式：零新依赖、失败可读、可单独命令行复现。

三条硬约束（任何一条不满足就拒绝，不降级）：
  1. **按 commit 取文件，不按分支。** registry.json 声明自己在哪个提交上生成；客户端先问
     分支头拿到 sha，再按该 sha 取内容。否则「先读 registry 再下 main」是 TOCTOU：两次
     请求之间仓库前进一步，哈希必然对不上，用户只看到「安装失败」。
     顺带解决 CDN 缓存：raw 的 /main/ 路径有缓存（实测仓库已推到 7dc69f1，raw 仍在发
     20084 B 的旧 registry），而 /<sha>/ 路径是内容寻址的，不受影响。
  2. **每个技能单独校 tree-v1。** registry 里的 sha256 与下载后复算值必须相等。
     不等 = 内容与声明不一致 → 拒绝落盘（不是警告）。
  3. **路径必须落在技能根之下。** 文件相对路径来自 GitHub trees API，仍逐个规范化，
     任何 `..` / 绝对路径 / 非 blob 一律拒绝。

为什么不下载整包 tarball（实测数据，2026-12）：
  codeload 的 `tar.gz/<sha>` 整包 8.0 MB，本机 **>55 s**（两次撞 60 s deadline），
  而 trees API 161 KB / 2.5 s、单文件 raw 平均 0.7 s。装一个技能只该付这个技能的钱，
  所以走「列文件 + 并发取 raw」，14 个文件约 3 s，80 个文件约 12 s。

用法：
    python scripts/skill_install.py --list            # 远端清单 + 已装状态
    python scripts/skill_install.py --verify          # 只校验本地已装技能
    python scripts/skill_install.py <name> [...]      # 安装/更新
    python scripts/skill_install.py <name> --dry-run  # 只下载+校验，不落盘
    python scripts/skill_install.py <name> --json     # 机器可读（host 用这个）

退出码：0 成功；2 未知技能 / 哈希不符 / 结构非法；3 网络失败。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent

# 与 hub/install.py 完全一致：决定「一个技能由哪些文件构成」，从而决定哈希覆盖范围。
SKIP_DIRS = {"outputs", "config", ".scratch", ".rsi", "gen-scenes", "node_modules",
             "__pycache__", ".venv", "venv", ".git", "projects", "dist", ".pytest_cache"}
SKIP_FILE_RE = re.compile(r"(\.bak|\.bak_.*|\.patchbak|\.log|\.pyc|\.tmp|~)$", re.I)
HASH_ALGO = "tree-v1"

OWNER_REPO = "zh2673-git/skills"
HEAD_API = "https://api.github.com/repos/%s/commits/main" % OWNER_REPO
REGISTRY_URL = "https://raw.githubusercontent.com/%s/{ref}/registry.json" % OWNER_REPO
TREES_API = "https://api.github.com/repos/%s/git/trees/{sha}?recursive=1" % OWNER_REPO
RAW_URL = "https://raw.githubusercontent.com/%s/{ref}/{path}" % OWNER_REPO
TARBALL_URL = "https://codeload.github.com/%s/tar.gz/{commit}" % OWNER_REPO


# ── 树哈希（必须与 hub/install.py::tree_sha256 逐字节同算法）──────────────────
def _norm_bytes(raw: bytes) -> bytes:
    if raw.startswith(b"\xef\xbb\xbf"):
        raw = raw[3:]
    return raw.replace(b"\r\n", b"\n").replace(b"\r", b"\n")


def _walk_files(root: Path) -> dict:
    out = {}
    for dp, dn, fn in os.walk(root):
        dn[:] = [d for d in dn if d not in SKIP_DIRS]
        rel_dir = os.path.relpath(dp, root)
        for f in fn:
            if SKIP_FILE_RE.search(f):
                continue
            rel = f if rel_dir == "." else os.path.join(rel_dir, f)
            out[rel.replace("\\", "/")] = Path(dp) / f
    return out


def tree_sha256(root: Path) -> str:
    h = hashlib.sha256()
    files = _walk_files(root)
    for i, rel in enumerate(sorted(files)):
        if i:
            h.update(b"\n")
        fh = hashlib.sha256(_norm_bytes(files[rel].read_bytes())).hexdigest()
        h.update(rel.encode("utf-8") + b"\x00" + fh.encode("ascii"))
    return h.hexdigest()


# ── 网络 ─────────────────────────────────────────────────────────────────────
def _q(url: str) -> str:
    """路径百分号编码。

    技能名与文件路径里有中文（classical-lens/references/01-视角卡-中国.md）。urllib 把 str
    直接塞进请求行，非 ASCII 会在 http.client 里抛
    UnicodeEncodeError: 'ascii' codec can't encode —— 实测踩到，必须编码。
    （不要用 url.split("/", 3) 手工拆：'https://' 会切出空 netloc。）
    """
    u = urllib.parse.urlsplit(url)
    return urllib.parse.urlunsplit(
        (u.scheme, u.netloc, urllib.parse.quote(u.path, safe="/:@!$&'()*+,;=~"),
         u.query, u.fragment))


def fetch(url: str, timeout: int = 60) -> bytes:
    req = urllib.request.Request(_q(url), headers={"User-Agent": "rsi-agent-skill-install"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read()


def load_registry(ref: str | None) -> dict:
    """取 registry，并记住「它是在哪个 ref 上取的」。

    顺序有讲究：**先问分支头拿 sha，再按 sha 取内容**。直接读 /main/registry.json 会踩 CDN
    缓存——实测仓库已推到 7dc69f1，raw 的 main 仍在发 20084 B 的旧文件（新的是 24214 B），
    于是客户端把整库 43 个技能全判成「哈希不符」。

    返回的 `_ref` 是**实际下载技能文件时用的 ref**，与 registry 里自报的 `commit` 分开：
    自报值只能指向更早的提交（写完 registry 才知道自己的哈希），把它当下载锚点会永久落后
    一代；而 `_ref` 是我们真正取到这份 registry 的提交，内容与它自洽。
    """
    pinned = True
    if ref is None:
        try:
            ref = json.loads(fetch(HEAD_API).decode("utf-8"))["sha"]
        except Exception:
            ref, pinned = "main", False
    try:
        reg = json.loads(fetch(REGISTRY_URL.format(ref=ref)).decode("utf-8"))
    except urllib.error.HTTPError as e:
        if e.code != 404:
            raise
        reg, pinned = json.loads(fetch(REGISTRY_URL.format(ref="main")).decode("utf-8")), False
    reg["_ref"] = ref
    reg["_pinned"] = pinned
    return reg


def list_skill_files(commit: str, name: str) -> list:
    """该提交下 `<name>/` 的全部 blob 相对路径（不含 name/ 前缀）。"""
    tree = json.loads(fetch(TREES_API.format(sha=commit)).decode("utf-8"))
    if tree.get("truncated"):
        raise SystemExit("[install] trees API 返回被截断，拒绝在不完整清单上装")
    out = []
    for e in tree.get("tree", []):
        if e.get("type") != "blob":
            continue
        p = e["path"]
        if not p.startswith(name + "/"):
            continue
        rel = p[len(name) + 1:]
        parts = rel.split("/")
        if not rel or rel.startswith("/") or ".." in parts:
            raise SystemExit("[install] 非法路径：%s" % p)
        if any(d in SKIP_DIRS for d in parts[:-1]) or SKIP_FILE_RE.search(parts[-1]):
            continue
        out.append(rel)
    return sorted(out)


def download_skill(commit: str, name: str, dest: Path, jobs: int = 12) -> int:
    files = list_skill_files(commit, name)
    if not files:
        raise SystemExit("[install] 提交 %s 里没有技能目录 %s" % (commit[:8], name))

    def one(rel: str) -> int:
        data = fetch(RAW_URL.format(ref=commit, path=name + "/" + rel))
        out = dest / rel
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(data)
        return len(data)

    with ThreadPoolExecutor(max_workers=max(1, min(jobs, len(files)))) as ex:
        return sum(ex.map(one, files))


def read_origin(md: Path) -> str:
    if not md.is_file():
        return ""
    for line in md.read_text(encoding="utf-8", errors="replace").splitlines()[1:]:
        if line.strip() == "---":
            break
        if line.strip().startswith("origin:"):
            return line.split(":", 1)[1].strip()
    return ""


# ── 落盘（先落临时目录再整体替换，半成品不会留下）────────────────────────────
def install_one(name: str, meta: dict, commit: str, root: Path,
                dry_run: bool, jobs: int) -> dict:
    with tempfile.TemporaryDirectory(prefix="rsi-skill-") as td:
        got = Path(td) / name
        got.mkdir(parents=True, exist_ok=True)
        try:
            nbytes = download_skill(commit, name, got, jobs)
        except SystemExit as e:
            return {"skill": name, "ok": False, "code": "E_FETCH", "message": str(e)}
        if not (got / "SKILL.md").is_file():
            return {"skill": name, "ok": False, "code": "E_NO_SKILL_MD"}
        actual = tree_sha256(got)
        expect = (meta.get("sha256") or "").strip()
        if not expect:
            return {"skill": name, "ok": False, "code": "E_NO_EXPECTED_HASH",
                    "hint": "registry.json 缺 sha256：先跑 hub install.py --reindex"}
        if actual != expect:
            return {"skill": name, "ok": False, "code": "E_HASH_MISMATCH",
                    "expected": expect, "actual": actual}
        nfiles = len(_walk_files(got))
        if dry_run:
            return {"skill": name, "ok": True, "code": "DRY_RUN",
                    "sha256": actual, "files": nfiles, "bytes": nbytes}
        dst = root / name
        stage = root / (".%s.installing" % name)
        if stage.exists():
            shutil.rmtree(stage, ignore_errors=True)
        shutil.copytree(got, stage)
        # 出厂件不可被安装通道覆盖：delete_skill 对 preset fail-closed（api/skills.rs），
        # 否则「不能删」可以用「装一遍」绕过。
        if dst.is_dir() and read_origin(dst / "SKILL.md") == "preset":
            shutil.rmtree(stage, ignore_errors=True)
            return {"skill": name, "ok": False, "code": "E_PRESET_PROTECTED"}
        if dst.is_dir():
            shutil.rmtree(dst, ignore_errors=True)
        stage.rename(dst)
        return {"skill": name, "ok": True, "code": "INSTALLED", "sha256": actual,
                "files": nfiles, "bytes": nbytes, "path": str(dst)}


def default_root() -> Path:
    env = os.environ.get("SKILLS_DIR", "").strip()
    return Path(env).expanduser().resolve() if env else REPO / "skills"


def main() -> int:
    ap = argparse.ArgumentParser(description="从技能总仓库安装技能（校验树哈希）")
    ap.add_argument("names", nargs="*", help="技能名")
    ap.add_argument("--list", action="store_true", help="列出远端清单 + 已装状态")
    ap.add_argument("--verify", action="store_true", help="只校验本地已装技能")
    ap.add_argument("--dry-run", action="store_true", help="下载+校验，不落盘")
    ap.add_argument("--json", action="store_true", help="机器可读输出")
    ap.add_argument("--commit", default=None, help="指定提交（缺省跟随远端 main）")
    ap.add_argument("--to", default=None, help="目标技能根（缺省 $SKILLS_DIR 或 <repo>/skills）")
    ap.add_argument("--jobs", type=int, default=12, help="并发下载数（默认 12）")
    args = ap.parse_args()

    root = Path(args.to).expanduser().resolve() if args.to else default_root()

    try:
        reg = load_registry(args.commit)
    except Exception as e:
        print(json.dumps({"ok": False, "code": "E_NETWORK", "message": str(e)},
                         ensure_ascii=False))
        return 3
    rows = {s["name"]: s for s in reg.get("skills", [])}

    def state(name: str) -> str:
        d = root / name
        if not (d / "SKILL.md").is_file():
            return "missing"
        return "same" if tree_sha256(d) == rows.get(name, {}).get("sha256") else "differs"

    if args.list or args.verify:
        out = []
        for n in sorted(rows):
            st = state(n)
            if args.verify and st == "missing":
                continue
            out.append({"name": n, "origin": rows[n].get("origin"), "state": st,
                        "sha256": rows[n].get("sha256")})
        if args.json:
            print(json.dumps({"ok": True, "commit": reg.get("commit"), "dest": str(root),
                              "skills": out}, ensure_ascii=False))
        else:
            for r in out:
                print("%-34s %-7s %s" % (r["name"], r["origin"], r["state"]))
        return 0

    names = args.names
    if not names:
        ap.error("需要技能名，或 --list / --verify")
    unknown = [n for n in names if n not in rows]
    if unknown:
        print(json.dumps({"ok": False, "code": "E_UNKNOWN_SKILL", "skills": unknown},
                         ensure_ascii=False))
        return 2

    commit = (reg.get("_ref") or "").strip()
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        # 只有分支名可用（API 不可达时的降级）：内容仍要过 tree-v1 校验，但不可复现，
        # 因此明说，而不是悄悄当成 pin。
        commit = "main"
    if not reg.get("_pinned", True):
        print(json.dumps({"ok": False, "code": "E_UNPINNED",
                          "message": "无法解析 main 的提交（GitHub API 不可达），拒绝按分支装"},
                         ensure_ascii=False))
        return 2

    results = [install_one(n, rows[n], commit, root, args.dry_run, args.jobs) for n in names]
    ok = all(r["ok"] for r in results)
    print(json.dumps({"ok": ok, "commit": commit, "dest": str(root), "results": results},
                     ensure_ascii=False, indent=1))
    return 0 if ok else 2


if __name__ == "__main__":
    raise SystemExit(main())
