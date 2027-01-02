"""One-click release for rsi-agent (run on the dev machine, needs cargo + gh).

    python scripts/release.py --version 0.1.27

Steps (each printed, fail-fast):
  0. bump the version in runtime/Cargo.toml, desktop/Cargo.toml, desktop/tauri.conf.json and
     both Cargo.lock files to --version, so the tag and the binaries never disagree
  0b. rebuild desktop/rsi-agent-desktop.exe when desktop/ sources (or the just-bumped
     desktop/Cargo.toml) are newer than the copy that ships -- it embeds FileVersion and goes
     into setup.exe only
  1. git add + commit + tag v<version> (the bundle is built from `git ls-files`, so the
     sources must be committed first or they will not be in the zip)
  2. cargo build --release --manifest-path runtime/Cargo.toml -p react-agent-host
     (skipped when BOTH runtime/target/release/{react-agent-host,sandbox-run}.exe are newer
      than every tracked source file under runtime/; refuses to run while a host instance is
      alive, because its image file is locked and cargo would fail with os error 5)
  3. scripts/release-bundle.py -> outputs/rsi-agent-<version>-win.zip + .sha256
     (--with-env also cuts runtime-env.zip + runtime-env.json; --with-installer also builds
      rsi-agent-<version>-setup.exe via scripts/build-installer.py)
  4. git push (branch + tag) and gh release create with every built asset
Nothing is pushed unless the bundle built cleanly.
"""
from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
REL = REPO / "runtime/target/release"
EXE = REL / "react-agent-host.exe"
SANDBOX = REL / "sandbox-run.exe"
# a running host keeps its image file locked (os error 5), so releasing while the app is open
# builds into a sibling target dir instead of asking the user to close the window first
ALT_TARGET = REPO / "runtime/target/alt"
ALT_REL = ALT_TARGET / "release"
# the desktop shell ships inside setup.exe only, and it is the prebuilt copy (never committed):
# build-installer.py appends desktop/rsi-agent-desktop.exe straight from the working tree
DESKTOP = REPO / "desktop/rsi-agent-desktop.exe"
DESKTOP_BUILT = REPO / "desktop/target/release/rsi-agent-desktop.exe"
GIT = ["git", "-c", "core.quotepath=false"]
# run.cmd starts from the repo root, so cargo needs an explicit manifest
CARGO = ["cargo", "build", "--release", "--manifest-path", "runtime/Cargo.toml", "-p", "react-agent-host"]


def run(cmd: list[str], **kw) -> subprocess.CompletedProcess:
    print(f"[release] {' '.join(cmd)}", flush=True)
    r = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, encoding="utf-8", errors="replace", **kw)
    if r.stdout.strip():
        print(r.stdout.rstrip()[-2000:])
    if r.returncode != 0:
        print(r.stderr.rstrip()[-3000:], file=sys.stderr)
        raise SystemExit(f"[release] FAILED ({r.returncode}): {' '.join(cmd)}")
    return r


def exe_stale(bin_dir: Path) -> bool:
    """Are the two binaries in `bin_dir` older than the sources they were built from?"""
    # both binaries ship in the zip, so a stale sandbox-run.exe is just as fatal
    exes = (bin_dir / EXE.name, bin_dir / SANDBOX.name)
    for exe in exes:
        if not exe.is_file():
            return True
    t = min(exe.stat().st_mtime for exe in exes)
    # runtime/Cargo.toml 不在 runtime/crates 下：sync_versions 改版本号后它不会触发上面的
    # rglob，导致 v0.2.16 曾把 0.2.15 的 exe 打进包（版本串/更新检查对不上）。显式纳入。
    for p in (REPO / "runtime" / "Cargo.toml",):
        if p.is_file() and p.stat().st_mtime > t:
            return True
    for sub in ("runtime/crates", "runtime/plugins", "runtime/kernel"):
        for p in (REPO / sub).rglob("*"):
            if p.is_file() and "target" not in p.parts and p.suffix in (".rs", ".py", ".toml", ".html", ".js", ".css", ".json", ".wasm"):
                if p.stat().st_mtime > t:
                    return True
    return False


def running_host_pids() -> list[int]:
    """PIDs of a live react-agent-host.exe. Its image file is locked, so cargo cannot
    relink it (os error 5) until it exits -- the user's own instance must be closed first."""
    try:
        r = subprocess.run(["powershell", "-NoProfile", "-Command",
                            "(Get-Process react-agent-host -ErrorAction SilentlyContinue).Id"],
                           capture_output=True, text=True, timeout=30)
    except Exception:
        return []
    return [int(x) for x in r.stdout.split() if x.strip().isdigit()]


def pick_bin_dir() -> Path:
    """Where the shipped exes must come from.

    A live host locks its own image, so cargo cannot relink runtime/target/release (os error 5).
    In that case the build goes to runtime/target/alt and the bundle is cut from there -- the
    user should not have to close the app just to cut a release."""
    return ALT_REL if running_host_pids() else REL


def build_host() -> Path:
    """Build both binaries if stale, and return the dir holding the ones that will ship.

    Staleness is measured on the SAME dir we would package from. Measuring runtime/target/
    release while the host is running (and packaging alt) shipped a months-old exe: a dry run
    had just refreshed alt, so release/ looked fresh and nothing was rebuilt.
    """
    bin_dir = pick_bin_dir()
    if not exe_stale(bin_dir):
        print(f"[release] binaries up to date: {bin_dir}", flush=True)
        return bin_dir
    if bin_dir == REL:
        run(CARGO)
    else:
        print(f"[release] host running (PID {', '.join(map(str, running_host_pids()))}) -> building into {ALT_TARGET}", flush=True)
        run([*CARGO, "--target-dir", str(ALT_TARGET)])
    return bin_dir


def desktop_stale() -> bool:
    """Is the shell copy that ships older than the sources it is built from?

    sync_versions() bumps desktop/Cargo.toml on every release, so a version bump alone makes this
    true -- which is the point: the shell embeds FileVersion, and nothing else rebuilt it. v0.1.45
    shipped a setup.exe whose installed shell still said 0.1.44 while manifest.json said 0.1.45.
    """
    if not DESKTOP.is_file():
        return True
    t = DESKTOP.stat().st_mtime
    for p in (REPO / "desktop").rglob("*"):
        if "target" in p.parts or not p.is_file():
            continue
        if p.suffix in (".rs", ".toml", ".json", ".ico", ".rc", ".build") and p.stat().st_mtime > t:
            return True
    return False


def build_desktop() -> None:
    """Rebuild desktop/rsi-agent-desktop.exe when stale, so its FileVersion tracks the tag."""
    if not desktop_stale():
        print(f"[release] desktop shell up to date: {DESKTOP.relative_to(REPO)}", flush=True)
        return
    run(["cargo", "build", "--release", "--manifest-path", "desktop/Cargo.toml"])
    if not DESKTOP_BUILT.is_file():
        raise SystemExit(f"desktop shell missing after build: {DESKTOP_BUILT}")
    try:
        shutil.copyfile(DESKTOP_BUILT, DESKTOP)
    except PermissionError:
        # a running shell locks the copy it was launched from; ask for the one thing only the
        # user can do instead of silently packaging the previous build
        raise SystemExit(f"[release] {DESKTOP.relative_to(REPO)} is locked by a running shell -- "
                         "close rsi-agent and re-run")
    print(f"[release] desktop shell -> {DESKTOP.relative_to(REPO)}  ({DESKTOP.stat().st_size:,} B)", flush=True)


def bump(path: Path, pattern: str, ver: str, what: str) -> bool:
    """Replace the first regex hit in `path` with `ver` substituted into group 1.

    Decoded straight from bytes (no universal-newline translation) so a CRLF file keeps its
    CRLF and a BOM keeps its BOM: this edit must not show up as a whole-file rewrite.
    """
    raw = path.read_bytes()
    text = raw.decode("utf-8")
    new, n = re.subn(pattern, lambda m: m.group(0).replace(m.group(1), ver), text, count=1, flags=re.M)
    if not n:
        raise SystemExit(f"[release] version anchor not found in {path}: {what}")
    if new != text:
        path.write_bytes(new.encode("utf-8"))
        return True
    return False


def bump_lock(path: Path, names: tuple[str, ...], ver: str) -> list[str]:
    """Set version = "<ver>" in the [[package]] blocks of `names` in a Cargo.lock."""
    text = path.read_bytes().decode("utf-8")
    lines = text.splitlines(keepends=True)
    hit = []
    for i, line in enumerate(lines):
        m = re.match(r'name = "([^"]+)"', line)
        if m and m.group(1) in names and i + 1 < len(lines) and re.match(r'^version = "', lines[i + 1]):
            eol = '\r\n' if lines[i + 1].endswith('\r\n') else '\n'
            if lines[i + 1] != f'version = "{ver}"{eol}':
                lines[i + 1] = f'version = "{ver}"{eol}'
                hit.append(m.group(1))
    if hit:
        path.write_bytes(''.join(lines).encode("utf-8"))
    return hit


def sync_versions(ver: str) -> None:
    """Make every version field say `ver`.

    Why this exists: the tag is `git describe`-driven but the binaries carry Cargo.toml's
    version, and those two drifted twice (tag v0.1.43 shipped exes built from 0.1.42), which
    makes an installed manifest.json unable to say which source cut it.
    """
    todo = [
        (REPO / "runtime/Cargo.toml", r'^version = "([^"]+)"', "workspace.package"),
        (REPO / "desktop/Cargo.toml", r'^version = "([^"]+)"', "package"),
        (REPO / "desktop/tauri.conf.json", r'"version"\s*:\s*"([^"]+)"', "app version"),
    ]
    for path, pat, what in todo:
        print(f"[release] version {'-> ' + ver if bump(path, pat, ver, what) else 'already ' + ver}  {path.relative_to(REPO)}")
    for lock, names in ((REPO / "runtime/Cargo.lock", ("react-agent-agent-loop", "react-agent-host")),
                        (REPO / "desktop/Cargo.lock", ("rsi-agent-desktop",))):
        hit = bump_lock(lock, names, ver)
        print(f"[release] lock {lock.relative_to(REPO)}: {', '.join(hit) or 'already ' + ver}")


# Every tree that ships in the zip must be reachable from this list, otherwise its edits stay
# out of the commit while release-bundle.py (which reads the WORKING TREE, using git ls-files
# only as a name list) still ships them -- the tag then cannot reproduce its own zip.
COMMIT_PATHS = [
    "run.cmd", "release.cmd", "PLAN.md", "README.md", ".gitignore", "config.example.json",
    "scripts", "tests", "skills",
    "runtime/crates/agent-loop", "runtime/crates/host/src", "runtime/crates/host/web-dist",
    "runtime/plugins/tools", "runtime/plugins/assets", "runtime/plugins/llm_adapter",
    # memory 插件同样随包分发（runtime/plugins/ 整树进 app zip）：漏掉它会让 memory 改动
    # 留在工作区未提交，tag 复现不出 zip（v0.3.3 实测发现）。
    "runtime/plugins/memory",
    # voice 插件（手机端语音转写 asr.py + plugin.json，B3）同样随包分发；漏掉它就进不了 zip。
    "runtime/plugins/voice",
    "runtime/Cargo.toml", "runtime/Cargo.lock", "runtime/crates/host/Cargo.toml",
    # desktop shell sources (the built exe itself is never committed: 8.8 MB binary,
    # and scripts/build-installer.py reads it straight from the working tree)
    "desktop/src", "desktop/Cargo.toml", "desktop/Cargo.lock",
    "desktop/tauri.conf.json", "desktop/build.rs",
]
# Per-skill working state and render output are machine-local, never release assets.
# The `**` is load-bearing: `skills/*/outputs` does NOT match, because git's default pathspec
# wildmatch lets `*` cross `/` here and then the trailing-dir rule stops applying (measured:
# 138 output files still staged). `skills/**/outputs/**` matches nothing extra and works.
COMMIT_EXCLUDE = [
    ":(exclude)skills/**/outputs/**",
    ":(exclude)skills/**/config/**",
]


def report_unstaged() -> None:
    """Loudly list what the pathspec above still leaves uncommitted.

    A silent omission is the failure mode that matters: the release succeeds, the zip is
    correct, and the tag is missing half the sources. Never fatal -- a stray local file must
    not block a release -- but it must be visible in the log.
    """
    out = run([*GIT, "status", "--porcelain", "--untracked-files=normal", "--",
               *COMMIT_PATHS, *COMMIT_EXCLUDE]).stdout
    left = [ln for ln in out.splitlines() if ln.strip()]
    if left:
        print(f"[release] WARNING {len(left)} path(s) under the release trees are NOT committed:", flush=True)
        for ln in left[:30]:
            print(f"[release]   {ln}", flush=True)
        if len(left) > 30:
            print(f"[release]   ... and {len(left) - 30} more (git status)", flush=True)


def main() -> int:
    ap = argparse.ArgumentParser(description="one-click release: commit, tag, build, bundle, publish")
    ap.add_argument("--version", required=True, help="release version without v, e.g. 0.1.27")
    ap.add_argument("--message", default=None, help="commit + release title (default: auto)")
    ap.add_argument("--no-commit", action="store_true", help="sources already committed; only build/bundle/publish")
    ap.add_argument("--dry-run", action="store_true", help="do everything except push / gh release create")
    ap.add_argument("--with-env", action="store_true",
                    help="also upload runtime-env.zip + runtime-env.json (only needed when the "
                         "portable Python/Node payload changed; it is ~53 MB)")
    ap.add_argument("--with-installer", action="store_true",
                    help="also build + upload the one-click setup.exe (~42 MB, the end-user artifact)")
    ns = ap.parse_args()
    if not re.fullmatch(r"\d+\.\d+\.\d+", ns.version):
        raise SystemExit(f"bad version: {ns.version}")
    tag = f"v{ns.version}"
    title = ns.message or f"rsi-agent {tag}"

    # 0a. version fields first: the exes are compiled from Cargo.toml, so bumping after the
    # build would ship binaries whose manifest.json disagrees with the tag (v0.1.43 shipped
    # 0.1.42 exes that way).
    sync_versions(ns.version)

    # 0a-2. rebuild the shell: it embeds FileVersion and ships inside setup.exe only. Must come
    # after sync_versions (which touches desktop/Cargo.toml, making the old shell stale) and
    # before the commit/build/bundle steps.
    build_desktop()

    # 0b. preflight：技能目录静态校验。为什么必须在这里拦——技能描述会整段进系统提示词
    # （agent-loop `skills_appendix`），一条 500 字的 description 就是每轮对话的固定税；
    # 而 install 档只查结构、不查长度预算，故这里走 full 档。放在 commit 之前：坏技能
    # 不该先被提交、打 tag，再在发版中途失败（那时 tag 已经动了）。
    # 显式 --root：宿主进程会给子进程注入 SKILLS_DIR（指向安装树/用户技能目录），
    # 不指定 root 时校验器会去查那份 43 个技能的目录、把一批既有 draft 技能的
    # E_ACCEPTANCE_MISSING 当成本次发布的失败；预检要查的是仓库内 skills/。
    run([sys.executable, "scripts/skill_validate.py", "--all", "--mode", "full",
         "--root", str(REPO / "skills")])

    # 1. commit (explicit pathspec: never stage another session's stray files)
    if not ns.no_commit:
        run([*GIT, "add", "--", *COMMIT_PATHS, *COMMIT_EXCLUDE])
        staged = run([*GIT, "diff", "--cached", "--name-only"]).stdout.split()
        if staged:
            run([*GIT, "commit", "-m", ns.message or f"feat(release): {tag} - zip 分发 + 更新自动提醒 + 一键更新"])
        report_unstaged()
        run([*GIT, "tag", "-f", tag])

    # 2. build the host (the shipped exe must contain the self-update patches)
    bin_dir = build_host()
    for name in ("react-agent-host.exe", "sandbox-run.exe"):
        if not (bin_dir / name).is_file():
            raise SystemExit(f"binary missing after build: {bin_dir / name}")

    # 3. bundle. The app zip is the updater payload and is built every time; the 53 MB runtime
    #    zip is only cut when the portable Python/Node payload actually changed (--with-env),
    #    because uploading it on every patch release would make each update 6x bigger.
    out = REPO / "outputs"
    what = "all" if ns.with_env else "app"
    run([sys.executable, "scripts/release-bundle.py", "--out", str(out),
         "--version", ns.version, "--bin-dir", str(bin_dir), "--what", what])
    assets = [out / f"rsi-agent-{ns.version}-win.zip",
              out / f"rsi-agent-{ns.version}-win.zip.sha256"]
    if ns.with_env:
        assets += [out / "runtime-env.zip", out / "runtime-env.zip.sha256",
                   out / "runtime-env.json"]
    if ns.with_installer:
        run([sys.executable, "scripts/build-installer.py", "--out", str(out),
             "--version", ns.version, "--bin-dir", str(bin_dir)])
        assets += [out / f"rsi-agent-{ns.version}-setup.exe",
                   out / f"rsi-agent-{ns.version}-setup.exe.sha256"]
    for p in assets:
        if not p.is_file():
            raise SystemExit(f"bundle output missing: {p}")

    # 4. publish
    if ns.dry_run:
        print(f"[release] DRY-RUN: would push HEAD + {tag} and create the GitHub release")
        print(f"[release] DRY-RUN assets: {', '.join(p.name for p in assets)}")
        print(f"[release] OK  {tag}  {assets[0]}")
        return 0
    run([*GIT, "push", "origin", "HEAD"])
    run([*GIT, "push", "origin", tag])
    notes = ("Windows 一键安装包：下载 rsi-agent-<ver>-setup.exe 双击安装（无需 Python/Node/Rust）。"
             if ns.with_installer else
             "Windows zip 包：解压后双击 run.cmd 即可运行（无需 Rust 工具链）。")
    run(["gh", "release", "create", tag, *[str(p) for p in assets], "--title", title,
         "--notes", notes + " sha256 见同名 .sha256 文件。"])
    print(f"[release] OK  {tag}  {assets[0]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
