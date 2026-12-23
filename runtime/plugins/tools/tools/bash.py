"""bash 工具：命令执行 + 超时 + 截断 + 受限令牌沙箱（宿主层 fail-closed，05 §2.1）。

执行路径由宿主装配决定（SANDBOX_HELPER 指向 sandbox-run 助手则走沙箱）：
  沙箱路径：助手以 SAFER NORMALUSER 受限令牌执行（剥离高危特权、管理组 deny-only），
            助手缺失/令牌创建失败 → SANDBOX_FAILED 字段级错误，绝不回退无沙箱直跑；
  直跑路径：仅当 BASH_SANDBOX=off 显式豁免时（宿主不传 SANDBOX_HELPER），描述如实声明无沙箱。

cwd 归一（rsi-agent 快照适配第 3 处）：子进程 cwd 一律走 `_shell_cwd()`——剥 `\\?\` 扩展长度
前缀再校验可用性，不可用即 fail-closed。原因：宿主 instances.rs 用 `canonicalize()` 写
WORKSPACE_ROOT 会带该前缀，而 Windows cmd.exe 拒绝 UNC 形态并**静默改在 C:\Windows 执行且
exit=0**（错目录 + 越界写 + 追溯失效三重危害）。

N3 输出解码：沙箱/直跑两侧统一 `_decode_output()`——UTF-8 优先，非法字节段以
反斜杠十六进制（backslash-x-ff 形态）转义保留（原样可读，零信息丢失），不再按
locale（中文 Windows 缺省 GBK）解码。模型无需再垫 `chcp 65001` 仪式；GBK 输出
会以混合形态呈现（合法 UTF-8 序列正常解码，罕见重合序列呈现为可读字符——诚实
边界，不影响命令执行与退出码判定）。

W16 bash 文件追溯（B 方案，不禁写只留痕）：对「快照区」= WORKSPACE_ROOT −（噪音目录 /
.stream / 产物目录 / MEMORY_DATA_DIR / .git）执行前 pre-copy、执行后逐文件比对，变更
（新增/修改/删除）写 undo 快照并随结果返回 changes[]——agent-loop 转发为 op=bash 的
file_change 事件，与 write/edit 同一追溯/回滚链路（diff 双栏 + 回滚撤销全自动生效），
含核心区路径的间接写也被留痕可撤销。诚实边界：工作区外的 bash 改动不追踪；同
mtime+size 的内容替换不检测。`BASH_WRITE_TRACE=off` 可关闭快照。
"""

import base64
import json
import locale
import os
import subprocess
import sys
import time
import uuid
from pathlib import Path

from . import ToolError, optional_int, require, worker_root, workspace_root
from . import permissions
from .files import _NOISE_DIRS, _UNDO_MAX_BYTES, _snapshot_change

_MAX_TIMEOUT_MS = 240_000
# 前台命令上限 240s：低于外层 tools 闸（缺省 300s）留 60s 余量，避免外层 K502 把结果整段吞掉。
# 更长的命令（全量测试/构建）走 background=true 后台作业，预算独立。
_BG_TIMEOUT_MS = 1_800_000
_BG_MAX_TIMEOUT_MS = 3_600_000
_BG_WAIT_MAX_MS = 120_000
_BG_DIR = ".scratch/bg"
_BG_KEEP = 30
_MAX_OUTPUT = 64 * 1024
# 快照区 pre-copy 内容缓存上限：总字节 / 文件数双闸（超限仍做 stat 清单比对，
# 但变更无 before 字节 → 无 undo 引用，diff 降级单侧、回滚跳过）
_SNAP_MAX_BYTES = 32 * 1024 * 1024
_SNAP_MAX_FILES = 4_000
_CHANGES_MAX = 50
# I-2 溢出落盘：截断时把完整输出写进 `.scratch/tool-output/`。目录以点开头，
# `_scan_zone` 在遍历期就把它剪掉（见 :155），故这些文件不进写追溯快照。
# 滚动保留最近 _SPILL_KEEP 个；单文件落盘上限防一条疯命令写满磁盘。
_SPILL_DIR = ".scratch/tool-output"
_SPILL_KEEP = 50
_SPILL_MAX_BYTES = 8 * 1024 * 1024

# 助手退出码协议（sandbox-run）：0=已执行（stdout 单行 JSON）；2=用法；3=平台不支持；4=沙箱建立失败
# 惰性读取（不再 import 期固化）：spawn 期 env 已固定，行为不变；可测试注入。
def _sandbox_helper() -> str:
    return os.environ.get("SANDBOX_HELPER", "").strip()


# 沙箱描述随调用期助手存在性变化（不 import 期固化：宿主装配与运行期 env 可能不同）
def _sandboxed() -> bool:
    return bool(_sandbox_helper())

def _child_env() -> dict:
    """子进程环境：继承当前环境，并把本调用所属会话写进 RSI_SESSION（K4 原始会话锚点）。

    tools 插件是全会话共享进程，进程级 env 区分不了会话；会话 id 由 tools_plugin 每次
    调用绑进 tools.current_session()，这里按调用快照进 bash 子进程。board.py 新建任务
    未显式传 session 时回退读 RSI_SESSION（否则任务永远记成 main，前端「原始会话」入口失效）。
    """
    env = os.environ.copy()
    try:
        from tools import current_session
        sid = (current_session() or "").strip()
    except Exception:
        sid = ""
    if sid:
        env["RSI_SESSION"] = sid
    else:
        env.pop("RSI_SESSION", None)
    return env


def _shell_cwd() -> str:
    """shell 子进程 cwd：WORKSPACE_ROOT 的「shell 可用」形态，fail-closed。

    Windows `cmd.exe` 不认 `\\\\?\\` 扩展长度前缀（会打印
    「UNC paths are not supported. Defaulting to Windows directory」并以
    **exit=0 在 C:\\Windows 执行**——静默错目录 + 越界写 + 追溯失效）。
    宿主 instances.rs 用 `canonicalize()` 写 WORKSPACE_ROOT 正好产出该前缀，
    故在执行点归一：剥前缀、分隔符统一，再校验可用性；不可用即报错，
    **绝不回落到系统目录**（工具声明的 cwd=WORKSPACE_ROOT 是硬契约）。
    """
    worker = worker_root()
    ws = str(worker) if worker else str(workspace_root())
    if ws.startswith("\\\\?\\UNC\\"):  # UNC 的扩展形态 → 普通 UNC
        ws = "\\\\" + ws[len("\\\\?\\UNC\\"):]
    elif ws.startswith("\\\\?\\"):
        ws = ws[len("\\\\?\\"):]
    ws = ws.replace("/", os.sep)
    if not os.path.isdir(ws):
        raise ToolError(
            f"工作区不可作为 shell cwd: WORKSPACE_ROOT='{ws}' 不存在或不是目录。"
            "bash 工具不会回落到系统目录执行（fail-closed）；请检查 WORKSPACE_ROOT 配置。",
            code="BAD_WORKSPACE",
        )
    return ws


def _trace_enabled() -> bool:
    return os.environ.get("BASH_WRITE_TRACE", "").strip().lower() != "off"


def _excluded_roots() -> list[str]:
    """快照区排除项（normcase 绝对路径前缀）：噪音目录 / 流目录 / 产物目录 / memory 数据目录。"""
    ws = os.path.normcase(str(workspace_root()))
    out = []
    for d in _NOISE_DIRS:
        out.append(os.path.normcase(os.path.join(ws, d)))
    stream = os.environ.get("AGENT_STREAM_DIR") or os.path.join(ws, ".stream")
    out.append(os.path.normcase(stream))
    out_dir = os.environ.get("AGENT_OUTPUT_DIR") or os.path.join(ws, "outputs")
    out.append(os.path.normcase(out_dir if os.path.isabs(out_dir) else os.path.join(ws, out_dir)))
    mem = os.environ.get("MEMORY_DATA_DIR") or os.path.join(ws, "plugins", "memory", "data")
    out.append(os.path.normcase(mem))
    return out


def _in_snapshot_zone(path: str, excluded: list[str]) -> bool:
    """`path` 是否属于快照区（= 未被 excluded 覆盖）。可传相对路径或绝对路径。

    绝对路径调用时不再重解析工作区根：`workspace_root()` 每次调用都做
    `Path.resolve()`（实测 ~0.14ms），逐文件调用 23496 次即 ~3.4s——这是 bash
    执行前后两次遍历的主要成本之一（见 `_scan_zone`）。
    """
    if not os.path.isabs(path):
        path = os.path.join(str(workspace_root()), path.replace("/", os.sep))
    real = os.path.normcase(path)
    return not any(real == e or real.startswith(e + os.sep) for e in excluded)


def _scan_zone(with_content: bool = True) -> tuple[dict[str, tuple[int, int]], dict[str, bytes] | None]:
    """遍历快照区：返回 (stat 清单 rel->(mtime_ns,size), 内容缓存或 None=超限/未请求)。

    P6 性能：`os.walk` + 逐文件 `_in_snapshot_zone()` 改为 `os.scandir` 显式栈 +
    **遍历期剪枝**。三处成本被消掉（本机实测 23496 个快照区内文件）：
      · 排除目录（outputs / .stream / memory data / 噪音目录）在**下钻前**剪掉，
        不再走进去再逐文件丢弃（原实现白扫约 21500 个文件）；
      · `workspace_root()` 由「每文件一次」提到「每次扫描一次」（Path.resolve 有
        syscall）；
      · 目录项类型取 scandir 的 DirEntry（Windows 来自 FindFirstFile，零额外 syscall）。
    实测 with_content 11.0s→0.50s、stat-only 11.3s→0.45s，清单逐字节一致。
    bash 每次调用会跑两遍（执行前 with_content + 执行后 stat-only），故每次调用
    省下约 21s。

    内容缓存另加一条剪枝：`_UNDO_MAX_BYTES`（2MB）以上的文件**永不**会有 undo 快照
    （`_snapshot_change` 直接返回 None），故不再 pre-copy 其字节——省的是纯浪费的读取。
    清单里仍记录其 (mtime,size)，变更仍可见，只是无 before 字节。

    语义与 `os.walk(followlinks=False)` 对齐：目录符号链接不下钻（防环）。
    """
    ws = str(workspace_root())
    excluded = _excluded_roots()
    manifest: dict[str, tuple[int, int]] = {}
    content: dict[str, bytes] | None = {} if with_content else None
    total = 0
    stack = [ws]
    while stack:
        try:
            it = os.scandir(stack.pop())
        except OSError:
            continue  # 目录在遍历中消失/无权限：静默跳过（与原实现一致）
        with it:
            for entry in it:
                try:
                    is_dir = entry.is_dir()
                except OSError:
                    continue
                if not _in_snapshot_zone(entry.path, excluded):
                    continue
                if is_dir:
                    if entry.is_symlink():
                        continue  # 对齐 os.walk(followlinks=False)：目录链接不下钻
                    if entry.name in _NOISE_DIRS or entry.name.startswith("."):
                        continue
                    stack.append(entry.path)
                    continue
                try:
                    st = entry.stat()
                except OSError:
                    continue
                rel = os.path.relpath(entry.path, ws).replace("\\", "/")
                manifest[rel] = (st.st_mtime_ns, st.st_size)
                if content is not None:
                    if total + st.st_size > _SNAP_MAX_BYTES or len(content) >= _SNAP_MAX_FILES:
                        content = None  # 超限：放弃内容缓存，退化为 stat 清单比对
                    elif st.st_size > _UNDO_MAX_BYTES:
                        continue  # 超 undo 上限：不可能有 undo 快照，读字节纯浪费
                    else:
                        try:
                            with open(entry.path, "rb") as f:
                                b = f.read()
                        except OSError:
                            b = None
                        if b is not None:
                            content[rel] = b
                            total += len(b)
    return manifest, content


def _diff_zone(
    before_m: dict[str, tuple[int, int]], content: dict[str, bytes] | None
) -> tuple[list[dict], bool]:
    """执行后比对：返回 (changes, truncated)。change = {path, kind, undo?}。"""
    ws = str(workspace_root())
    after_m, _ = _scan_zone(with_content=False)  # 二次遍历（仅 stat 清单）
    changes: list[dict] = []
    truncated = False

    seen = set(after_m)
    for rel in after_m:
        if rel not in before_m:
            kind = "create"
        elif before_m[rel] != after_m[rel]:
            kind = "modify"
        else:
            continue
        changes.append({"path": rel, "kind": kind})
    for rel in before_m:
        if rel not in seen:
            changes.append({"path": rel, "kind": "delete"})

    # 逐条落 undo 快照（kind 判定后读现盘字节；stat 未变的内容替换不检测——诚实边界）
    out: list[dict] = []
    for ch in changes:
        if len(out) >= _CHANGES_MAX:
            truncated = True
            break
        rel, kind = ch["path"], ch["kind"]
        before_b = content.get(rel) if content is not None else None
        item: dict = {"path": rel, "kind": kind}
        if kind == "delete":
            if before_b is not None:
                if (snap := _snapshot_change(before_b, None)) is not None:
                    item["undo"] = snap
            else:
                item["note"] = "文件过大未快照，删除不可自动恢复"
        elif kind == "create":
            try:
                after_b = open(os.path.join(ws, rel.replace("/", os.sep)), "rb").read()
            except OSError:
                after_b = None
            if after_b is not None and len(after_b) <= _UNDO_MAX_BYTES:
                if (snap := _snapshot_change(None, after_b)) is not None:
                    item["undo"] = snap
        else:  # modify
            try:
                after_b = open(os.path.join(ws, rel.replace("/", os.sep)), "rb").read()
            except OSError:
                after_b = None
            if before_b is not None and after_b is not None and before_b == after_b:
                continue  # stat 变了但内容没变（touch）：不登记
            if (
                before_b is not None
                and after_b is not None
                and len(before_b) <= _UNDO_MAX_BYTES
                and len(after_b) <= _UNDO_MAX_BYTES
            ):
                if (snap := _snapshot_change(before_b, after_b)) is not None:
                    item["undo"] = snap
        out.append(item)
    return out, truncated


def _kill_tree(pid: int) -> None:
    """终止整个进程树（Windows taskkill /T；POSIX 进程组），避免孙进程成为孤儿。"""
    if not pid:
        return
    try:
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/PID", str(pid), "/T", "/F"],
                capture_output=True,
                timeout=15,
            )
        else:
            import signal

            os.killpg(os.getpgid(pid), signal.SIGKILL)
    except Exception:
        pass


def _pid_alive(pid: int) -> bool:
    if not pid:
        return False
    try:
        if os.name == "nt":
            import ctypes

            k32 = ctypes.windll.kernel32
            h = k32.OpenProcess(0x1000, False, int(pid))
            if not h:
                return False
            try:
                code = ctypes.c_ulong()
                if not k32.GetExitCodeProcess(h, ctypes.byref(code)):
                    return False
                return code.value == 259  # STILL_ACTIVE
            finally:
                k32.CloseHandle(h)
        os.kill(pid, 0)
        return True
    except Exception:
        return False


def _read_all(path: str) -> str:
    try:
        with open(path, "rb") as f:
            return _decode_output(f.read())
    except OSError:
        return ""


def _read_tail(path: str, limit: int = 4000) -> str:
    """读日志尾部（按字节回退，UTF-8 非法段由 _decode_output 转义保留）。"""
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - limit * 4))
            raw = f.read()
        text = _decode_output(raw)
        if len(text) > limit:
            text = text[-limit:]
        return text
    except OSError:
        return ""


def _timeout_result(timeout_ms: int, partial: str = "") -> dict:
    msg = (
        f"[timeout] 命令超过 {timeout_ms}ms 被终止（进程树已回收）。"
        f"需要更久请用 background=true 起后台作业，再用 bash(job_id=..., wait_ms=...) 取结果；"
        f"或调大 timeout_ms（前台上限 {_MAX_TIMEOUT_MS}ms）。"
    )
    if partial.strip():
        msg += "\n--- 超时前输出尾部 ---\n" + partial[-4000:]
    return {"exit_code": None, "timeout": True, "truncated": False, "output": msg}


def _run_direct(command: str, timeout_ms: int) -> dict:
    import tempfile

    fd, log_path = tempfile.mkstemp(prefix="rsi-bash-", suffix=".log")
    os.close(fd)
    proc = None
    try:
        with open(log_path, "wb") as out:
            kw = {}
            if os.name == "nt":
                kw["creationflags"] = 0x00000200  # CREATE_NEW_PROCESS_GROUP
            proc = subprocess.Popen(  # noqa: S602 - 仅 BASH_SANDBOX=off 显式豁免时可达
                command,
                shell=True,
                stdout=out,
                stderr=subprocess.STDOUT,
                cwd=_shell_cwd(),
                env=_child_env(),
                **kw,
            )
            try:
                rc = proc.wait(timeout=timeout_ms / 1000)
            except subprocess.TimeoutExpired:
                _kill_tree(proc.pid)
                try:
                    proc.wait(timeout=5)
                except Exception:
                    pass
                return _timeout_result(timeout_ms, _read_tail(log_path))
        return _result(rc, False, _read_all(log_path))
    finally:
        try:
            os.remove(log_path)
        except OSError:
            pass


def _run_sandboxed(command: str, timeout_ms: int) -> dict:
    helper = _sandbox_helper()
    if not helper:
        raise ToolError(
            "SANDBOX_HELPER 为空（沙箱模式已启用但助手路径缺失）；fail-closed，"
            "不回退无沙箱执行；如接受直跑请设 BASH_SANDBOX=off",
            code="SANDBOX_FAILED",
        )
    import tempfile

    fd, log_path = tempfile.mkstemp(prefix="rsi-bash-", suffix=".log")
    os.close(fd)
    # 输出重定向到临时文件：① 孙进程继承写句柄时不会再卡住 helper 的管道读取
    # （旧实现超时 kill helper 后 communicate() 仍等孙进程关闭管道，整条调用被外层
    #  deadline 砍成 K502 且丢光输出）；② 超时被杀时还能把已产出的尾部回给模型。
    wrapped = f'( {command} ) > "{log_path}" 2>&1'
    try:
        for attempt in range(2):
            try:
                kw = {}
                if os.name == "nt":
                    kw["creationflags"] = 0x00000200  # CREATE_NEW_PROCESS_GROUP
                proc = subprocess.Popen(
                    [helper, "exec", str(timeout_ms), wrapped],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    cwd=_shell_cwd(),
                    env=_child_env(),
                    **kw,
                )
                try:
                    out_b, err_b = proc.communicate(timeout=timeout_ms / 1000 + 10.0)
                except subprocess.TimeoutExpired:
                    _kill_tree(proc.pid)
                    try:
                        proc.communicate(timeout=5)
                    except Exception:
                        pass
                    return _timeout_result(timeout_ms + 10_000, _read_tail(log_path))
            except OSError as exc:
                raise ToolError(
                    f"沙箱助手不可用: {exc}（fail-closed，不回退无沙箱执行；如接受直跑请设 BASH_SANDBOX=off）",
                    code="SANDBOX_FAILED",
                )
            if proc.returncode == 0:
                break
            if attempt == 0 and not err_b:
                time.sleep(0.15)
                continue
            rc = proc.returncode
            detail = _decode_output(err_b or b"").strip().splitlines()
            rc_hex = f"0x{rc & 0xffffffff:08X}"
            hint = ""
            if (rc & 0xffffffff) == 0xC0000142:
                hint = "（STATUS_DLL_INIT_FAILED：助手进程初始化失败；若反复出现请检查系统桌面堆/句柄资源）"
            raise ToolError(
                f"沙箱建立失败（助手 exit={rc} / {rc_hex}）: {detail[-1] if detail else '未知原因（助手无 stderr）'}。"
                f"{hint}fail-closed，不回退无沙箱执行；如接受直跑请设 BASH_SANDBOX=off。",
                code="SANDBOX_FAILED",
            )
        try:
            data = json.loads(out_b.decode(errors="replace"))
        except (ValueError, UnicodeDecodeError) as exc:
            raise ToolError(f"沙箱助手返回不可解析: {exc}", code="SANDBOX_FAILED")
        return _result(data.get("exit_code"), bool(data.get("timeout")), _read_all(log_path))
    finally:
        try:
            os.remove(log_path)
        except OSError:
            pass


# ── 后台作业（长测试/构建）：起一次、之后用 job_id 等待/取尾部，不再 sleep 轮询 ──────────
_BG_RUNNER = r"""import json, os, subprocess, sys, time
result_path, mode, helper, timeout_ms, cwd, log_path, command = sys.argv[1:8]
timeout_ms = int(timeout_ms)
env = os.environ.copy()
t0 = time.time()

def write_result(obj):
    tmp = result_path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(obj, f, ensure_ascii=False)
    os.replace(tmp, result_path)

def kill_tree(pid):
    try:
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True, timeout=15)
        else:
            import signal
            os.killpg(os.getpgid(pid), signal.SIGKILL)
    except Exception:
        pass

exit_code = None
timed_out = False
try:
    if mode == "sandbox":
        wrapped = f'( {command} ) > "{log_path}" 2>&1'
        p = subprocess.Popen([helper, "exec", str(timeout_ms), wrapped],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             cwd=cwd, env=env)
        try:
            out_b, err_b = p.communicate(timeout=timeout_ms / 1000 + 15.0)
        except subprocess.TimeoutExpired:
            kill_tree(p.pid)
            try:
                p.communicate(timeout=5)
            except Exception:
                pass
            timed_out = True
        else:
            try:
                data = json.loads(out_b.decode(errors="replace"))
                exit_code = data.get("exit_code")
                timed_out = bool(data.get("timeout"))
            except Exception:
                exit_code = p.returncode
    else:
        with open(log_path, "wb") as out:
            kw = {"creationflags": 0x00000200} if os.name == "nt" else {}
            p = subprocess.Popen(command, shell=True, stdout=out, stderr=subprocess.STDOUT,
                                 cwd=cwd, env=env, **kw)
            try:
                exit_code = p.wait(timeout=timeout_ms / 1000)
            except subprocess.TimeoutExpired:
                kill_tree(p.pid)
                timed_out = True
    write_result({"status": "timeout" if timed_out else "done",
                  "exit_code": exit_code, "timeout": timed_out,
                  "elapsed_ms": int((time.time() - t0) * 1000)})
except Exception as exc:
    write_result({"status": "failed", "exit_code": None, "timeout": False,
                  "elapsed_ms": int((time.time() - t0) * 1000),
                  "error": f"{type(exc).__name__}: {exc}"})
"""


def _bg_root() -> Path:
    d = workspace_root() / _BG_DIR
    d.mkdir(parents=True, exist_ok=True)
    return d


def _prune_bg(root: Path) -> None:
    try:
        stems = []
        for p in sorted(root.glob("bg-*"), key=lambda p: p.stat().st_mtime, reverse=True):
            stem = p.name.split(".")[0]
            if stem not in stems:
                stems.append(stem)
        for stem in stems[_BG_KEEP:]:
            for p in root.glob(stem + "*"):
                try:
                    p.unlink()
                except OSError:
                    pass
    except OSError:
        pass


def _start_background(command: str, timeout_ms: int) -> dict:
    root = _bg_root()
    job_id = "bg-" + uuid.uuid4().hex[:10]
    runner_path = root / "_runner.py"
    if not runner_path.exists():
        runner_path.write_text(_BG_RUNNER, encoding="utf-8")
    log_path = root / f"{job_id}.log"
    result_path = root / f"{job_id}.result.json"
    meta_path = root / f"{job_id}.json"
    log_path.touch()
    mode = "sandbox" if _sandboxed() else "direct"
    helper = _sandbox_helper() if mode == "sandbox" else ""
    args = [
        sys.executable,
        str(runner_path),
        str(result_path),
        mode,
        helper,
        str(timeout_ms),
        _shell_cwd(),
        str(log_path),
        command,
    ]
    kw = {}
    if os.name == "nt":
        kw["creationflags"] = 0x00000008 | 0x00000200  # DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    p = subprocess.Popen(
        args,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        cwd=_shell_cwd(),
        env=_child_env(),
        close_fds=True,
        **kw,
    )
    meta = {
        "job_id": job_id,
        "command": command,
        "pid": p.pid,
        "mode": mode,
        "timeout_ms": timeout_ms,
        "started_ms": int(time.time() * 1000),
        "log": str(log_path),
        "result": str(result_path),
    }
    meta_path.write_text(json.dumps(meta, ensure_ascii=False), encoding="utf-8")
    _prune_bg(root)
    return {
        "job_id": job_id,
        "status": "running",
        "pid": p.pid,
        "log": log_path.relative_to(workspace_root()).as_posix(),
        "timeout_ms": timeout_ms,
        "note": "后台作业已启动。用 bash(job_id=..., wait_ms=...) 等待并取输出；不要 sleep 轮询。",
    }


def _job_view(job_id: str, meta: dict, res: dict, log_path: Path) -> dict:
    try:
        rel_log = log_path.relative_to(workspace_root()).as_posix()
    except ValueError:
        rel_log = str(log_path)
    out = {
        "job_id": job_id,
        "status": res.get("status", "running"),
        "exit_code": res.get("exit_code"),
        "timeout": bool(res.get("timeout")),
        "elapsed_ms": res.get("elapsed_ms"),
        "log": rel_log,
        "output_tail": _read_tail(str(log_path), 6000),
    }
    if res.get("error"):
        out["error"] = res["error"]
    if out["status"] == "running":
        out["note"] = "作业仍在运行；继续用 bash(job_id=..., wait_ms=...) 等待，不要 sleep 轮询。"
    return out


def _job_payload(job_id: str, wait_ms: int = 0, kill: bool = False) -> dict:
    if not job_id or any(c not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_" for c in job_id):
        raise ToolError("job_id 形状不合法（只允许字母/数字/-/_）", code="BAD_JOB_ID", field="job_id")
    root = _bg_root()
    meta_path = root / f"{job_id}.json"
    if not meta_path.exists():
        raise ToolError(f"未知 job_id: {job_id}（作业记录不存在或已被清理）", code="JOB_NOT_FOUND", field="job_id")
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    result_path = Path(meta["result"])
    log_path = Path(meta["log"])
    if kill:
        _kill_tree(int(meta.get("pid") or 0))
        res = {
            "status": "killed",
            "exit_code": None,
            "timeout": False,
            "elapsed_ms": int(time.time() * 1000) - int(meta.get("started_ms") or 0),
        }
        try:
            tmp = str(result_path) + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(res, f, ensure_ascii=False)
            os.replace(tmp, result_path)
        except OSError:
            pass
        return _job_view(job_id, meta, res, log_path)
    deadline = time.time() + max(0, min(wait_ms, _BG_WAIT_MAX_MS)) / 1000.0
    while True:
        if result_path.exists():
            try:
                res = json.loads(result_path.read_text(encoding="utf-8"))
                return _job_view(job_id, meta, res, log_path)
            except Exception:
                pass
        if not _pid_alive(int(meta.get("pid") or 0)):
            for _ in range(5):
                if result_path.exists():
                    try:
                        res = json.loads(result_path.read_text(encoding="utf-8"))
                        return _job_view(job_id, meta, res, log_path)
                    except Exception:
                        pass
                time.sleep(0.1)
            res = {
                "status": "failed",
                "exit_code": None,
                "timeout": False,
                "elapsed_ms": int(time.time() * 1000) - int(meta.get("started_ms") or 0),
                "error": "后台 runner 已退出但没有写出结果文件（可能被外部终止）",
            }
            return _job_view(job_id, meta, res, log_path)
        if time.time() >= deadline:
            res = {
                "status": "running",
                "exit_code": None,
                "timeout": False,
                "elapsed_ms": int(time.time() * 1000) - int(meta.get("started_ms") or 0),
            }
            return _job_view(job_id, meta, res, log_path)
        time.sleep(0.25)


def _decode_output(raw: bytes) -> str:
    """N3 输出解码：UTF-8 优先，非法字节以转义序列保留（零信息丢失）。

    旧逻辑按 locale.getpreferredencoding(False) 解码——中文 Windows 缺省 GBK，
    工具链（git/python/rust）普遍吐 UTF-8 → 每次中文输出都是乱码，模型被迫
    在命令前垫 `chcp 65001` 仪式（实测 46 会话 62 次）。新语义：strict UTF-8
    成功即用；失败则**按首字节定长**逐段扫描——ASCII（<0x80）直出；首字节
    C2-DF / E0-EF / F0-F4 分别按 2/3/4 字节成段试解码；首字节非法、或段解码
    失败（含尾部截断）只转义当前字节再前进一个。任何分支指针必推进 ≥1：
    不死循环，也不会把失败段之后的合法字节卷进失败窗口（定长窗扫法两病
    皆犯——尾部 ASCII 被转义——由回归用例抓住后改为本算法）。诚实边界：
    GBK 双字节几乎总不是合法 UTF-8（如「你」= C4 E3，E3 不可作续字节），
    会以 backslash-x-NN 转义呈现——不假装解码成功，模型可按转义反推原始编码。
    """
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        pass
    out: list[str] = []
    i, n = 0, len(raw)
    while i < n:
        lead = raw[i]
        if lead < 0x80:
            out.append(chr(lead))
            i += 1
            continue
        if 0xC2 <= lead <= 0xDF:
            expect = 2
        elif 0xE0 <= lead <= 0xEF:
            expect = 3
        elif 0xF0 <= lead <= 0xF4:
            expect = 4
        else:
            out.append("\\x%02x" % lead)
            i += 1
            continue
        chunk = raw[i : i + expect]
        try:
            out.append(chunk.decode("utf-8"))
            i += expect
        except UnicodeDecodeError:
            out.append("\\x%02x" % lead)
            i += 1
    return "".join(out)


def _prune_spill(d: Path) -> None:
    """滚动清理：只留最近 _SPILL_KEEP 个 .log。按 mtime 排序删最旧的，失败静默。"""
    try:
        files = [p for p in d.iterdir() if p.is_file() and p.suffix == ".log"]
        if len(files) <= _SPILL_KEEP:
            return
        files.sort(key=lambda p: p.stat().st_mtime)
        for p in files[: len(files) - _SPILL_KEEP]:
            try:
                p.unlink()
            except OSError:
                pass
    except OSError:
        pass


def _spill_output(output: str) -> tuple[str, int] | None:
    """I-2：把完整输出落盘，返回 (工作区相对路径, 落盘字节数)；失败返回 None。

    为什么要有这条通道：截断只留头 40KB + 尾 20KB 时，中段是**永久**丢弃——被淹没的
    报错、表格、diff 再也取不回来，模型只能看到「略去约 N KB」。落盘后回给模型一张
    取件单，需要时用 read_file 局部读回。

    文件名本地生成（时间戳 + uuid4 前 8 位）：`_result` 拿不到 tool_call_id / session，
    计划文档里 `<tool_call_id>.log` 那种命名在这里不可实现。

    落盘失败必须返回 None 而不是抛：这是便利通道，不是正确性前提，绝不能因此让命令
    结果本身丢失（与 `_run_bash` 里「追溯失败不影响命令结果」同一条纪律）。
    """
    try:
        ws = workspace_root()
        d = ws / _SPILL_DIR
        d.mkdir(parents=True, exist_ok=True)
        body = output.encode("utf-8")
        cut = len(body) > _SPILL_MAX_BYTES
        p = d / f"{time.strftime('%Y%m%d-%H%M%S')}-{uuid.uuid4().hex[:8]}.log"
        with open(p, "wb") as f:
            f.write(body[:_SPILL_MAX_BYTES])
            if cut:
                f.write(
                    f"\n…[落盘上限 {_SPILL_MAX_BYTES // 1024}KB，其后 "
                    f"{len(body) - _SPILL_MAX_BYTES} 字节未写入]…\n".encode("utf-8")
                )
        _prune_spill(d)
        return p.relative_to(ws).as_posix(), min(len(body), _SPILL_MAX_BYTES)
    except OSError:
        return None


def _result(exit_code, timeout: bool, output: str) -> dict:
    total = len(output.encode("utf-8"))
    truncated = total > _MAX_OUTPUT
    result = {"exit_code": exit_code, "timeout": timeout, "truncated": truncated, "output": output}
    if truncated:
        # head+tail 双保留：报错信息多在尾部，只留头部会丢关键线索（v3）
        eb = output.encode("utf-8")
        head = eb[:40_000].decode("utf-8", errors="ignore")
        tail = eb[-20_000:].decode("utf-8", errors="ignore")
        output = head + f"\n…[中段略去约 {(total - 60_000) // 1024}KB，保留头部 40KB + 尾部 20KB]…\n" + tail
        # I-2：中段不再永久消失——完整输出落盘，回一张取件单。
        spilled = _spill_output(result["output"])
        if spilled:
            rel, nbytes = spilled
            result["output_file"] = rel
            output += f"\n…[完整输出：{rel}（{nbytes} 字节）]…"
        result["output"] = output
    return result


def _run_bash(args: dict) -> dict:
    job_id = args.get("job_id")
    if job_id is not None and str(job_id).strip():
        wait_ms = optional_int(args, "wait_ms", 0, 0, _BG_WAIT_MAX_MS)
        return _job_payload(str(job_id).strip(), wait_ms=wait_ms, kill=bool(args.get("kill")))
    command = require(args, "command")
    # cmd.exe /c 只执行首行（换行即命令终止，且不尊重引号）：多行命令的其余行会被
    # **静默丢弃且 exit_code 仍为 0**。静默截断比报错危险得多——模型会基于虚假成功
    # 继续推理。故此处 fail-loud，把问题挡在入口。
    if "\n" in command or "\r" in command:
        raise ToolError(
            "bash command 含换行符：cmd.exe /c 只执行首行，其余行会被静默丢弃（exit_code 仍为 0）。"
            "请改用单行 + `&&` / `&` 串联，或拆成多次调用；python 多语句用 `;` 分隔。",
            code="MULTILINE_UNSUPPORTED",
            field="command",
        )
    # cd 前缀容错（实测：提示词与工具描述都已明写「cwd 已是工作区根，禁止 cd 前缀」，
    # 但今日 7711 次 bash 调用里仍有 7196 次（93%）以 `cd` 开头——指令在长提示词里
    # 权重不足，靠「服从」不可靠）。故在执行层**静默剥掉**前导 cd：
    #   cd /d "D:\...\repo" && cmd   →   cmd
    # 只处理**前导** cd（不碰命令中间的 cd），剥完若为空则保持原样（不静默执行空命令）。
    # helper 定义在文件末尾——插在 `_run_bash` 之前会打断内置 P1 补丁的锚点连续性，
    # 造成两条补丁来回震荡（apply 两次即重复插入）。
    command = _strip_leading_cd(command)
    # K7：按名杀进程拦截（与上面的 cd 剥离同一条思路——提示词写不住的护栏放执行层）。
    # `Stop-Process -Name node` / `taskkill /IM node.exe` / `killall node` 会杀掉**本机所有**
    # 同名进程，而 memory guest 就是 node.exe：宿主于是被自己杀死，之后每次 dispatch 都是
    # K700（用户看到的就是「跑久了突然中断，重启才好」）。按 PID 才能只杀目标。
    _guard_kill_by_name(command)
    # 命令级白名单（调度台人格的机制级收窄）：bash 能干一切，光靠工具白名单挡掉
    # write_file 挡不住「bash 写文件」。env BASH_COMMAND_ALLOW 与 tools_allow 同三态：
    # 未配/空串=不限制（存量行为不变），"-"=禁一切，逗号列表=命令前缀白名单。
    _guard_command_allow(command)
    # 声明式权限规则（TOOL_PERMISSIONS / config.json tools.permissions / AGENT_PERMISSIONS）：
    # deny 优先、allow 收窄；与上面的前缀白名单叠加，任一拒绝即拒绝（fail-closed）。
    permissions.check_bash(command)
    if bool(args.get("background")):
        timeout_ms = optional_int(args, "timeout_ms", _BG_TIMEOUT_MS, 1_000, _BG_MAX_TIMEOUT_MS)
        return _start_background(command, timeout_ms)
    timeout_ms = optional_int(args, "timeout_ms", 30_000, 1_000, _MAX_TIMEOUT_MS)
    before = _scan_zone() if _trace_enabled() else None  # 执行前快照（pre-copy 内容缓存）
    result = _run_sandboxed(command, timeout_ms) if _sandboxed() else _run_direct(command, timeout_ms)
    if before is not None:
        try:
            changes, cut = _diff_zone(*before)
            if changes or cut:
                result["changes"] = changes
                if cut:
                    result["changes_truncated"] = True
        except OSError:
            pass  # 追溯失败不影响命令结果本身
    return result


def _description() -> str:
    """工具描述：沙箱有无随调用期 env 定形（诚实声明，不 import 期固化）。"""
    return (
        "Run a shell command in the workspace (cwd = WORKSPACE_ROOT) via a restricted-token sandbox helper "
        "(reduced privileges, admin groups deny-only; fail-closed). Large output keeps head 40KB + tail 20KB. "
        "Never kill processes by name (Stop-Process -Name node / taskkill /IM node.exe / killall node): node.exe is also this agent's own memory guest, so a by-name kill takes the host down with it - locate the PID first and kill by PID. "
        "Output over 64KB is spilled to .scratch/tool-output/<stamp>-<rand>.log (latest 50 kept) and the returned text names that file - read it back with read_file when the middle of the output matters. "
        "Args: command (required unless job_id), timeout_ms (foreground default 30000, max 240000; background default 1800000, max 3600000), background (bool: start a detached job and return job_id immediately), job_id (query/wait/kill a background job), wait_ms (with job_id, block up to 120000ms), kill (with job_id). Long commands (full test suites/builds > 4 min) MUST use background=true then bash(job_id=..., wait_ms=...); never launch detached processes and sleep-poll in a loop. On timeout the whole process tree is killed and the output tail is returned. Background logs live in .scratch/bg/<job_id>.log. "
        "IMPORTANT: command must be a SINGLE line - a newline makes cmd.exe /c run only the first line "
        "and silently drop the rest with exit_code=0; chain steps with && or & instead. "
        "This tool is for running/building/testing, git, process and port queries - do NOT use it for "
        "file operations (reading, writing, editing, searching, listing files); use the dedicated tools "
        "(read_file/write_file/edit_file/grep/list_dir/symbols_search) instead. "
        "The cwd is ALREADY the workspace root: never prefix commands with 'cd /d \"...\" &&' (redundant). "
        "Paths inside the workspace are off-limits for file work: read/write/edit/search/list there MUST go "
        "through the dedicated tools, never through powershell Get-Content/Set-Content/Get-ChildItem/Select-String. "
        "Use bash for file access only when a path legitimately falls outside the workspace "
        "(after the dedicated tool returns PATH_OUTSIDE_WORKSPACE), or for binary/archive operations."
        if _sandboxed()
        else (
            "Run a shell command in the workspace (cwd = WORKSPACE_ROOT). "
            "Runs with full user permissions - NOT sandboxed (BASH_SANDBOX=off). "
            "Large output keeps head 40KB + tail 20KB. "
            "Never kill processes by name (Stop-Process -Name node / taskkill /IM node.exe / killall node): node.exe is also this agent's own memory guest, so a by-name kill takes the host down with it - locate the PID first and kill by PID. "
            "Output over 64KB is spilled to .scratch/tool-output/<stamp>-<rand>.log (latest 50 kept) and the returned text names that file - read it back with read_file when the middle of the output matters. "
            "Args: command (required unless job_id), timeout_ms (foreground default 30000, max 240000; background default 1800000, max 3600000), background (bool: start a detached job and return job_id immediately), job_id (query/wait/kill a background job), wait_ms (with job_id, block up to 120000ms), kill (with job_id). Long commands (full test suites/builds > 4 min) MUST use background=true then bash(job_id=..., wait_ms=...); never launch detached processes and sleep-poll in a loop. On timeout the whole process tree is killed and the output tail is returned. Background logs live in .scratch/bg/<job_id>.log. "
            "IMPORTANT: command must be a SINGLE line - a newline makes cmd.exe /c run only the first line "
            "and silently drop the rest with exit_code=0; chain steps with && or & instead. "
            "Output is decoded as UTF-8 (non-UTF-8 bytes appear as backslash-x escapes) - do NOT prefix "
            "commands with chcp 65001 or code-page env vars; they are unnecessary. "
            "This tool is for running/building/testing, git, process and port queries - do NOT use it for "
            "file operations (reading, writing, editing, searching, listing files); use the dedicated tools "
            "(read_file/write_file/edit_file/grep/list_dir/symbols_search) instead. "
            "The cwd is ALREADY the workspace root: never prefix commands with 'cd /d \"...\" &&' (redundant). "
            "Paths inside the workspace are off-limits for file work: read/write/edit/search/list there MUST go "
            "through the dedicated tools, never through powershell Get-Content/Set-Content/Get-ChildItem/Select-String. "
            "Use bash for file access only when a path legitimately falls outside the workspace "
            "(after the dedicated tool returns PATH_OUTSIDE_WORKSPACE), or for binary/archive operations."
        )
    )


TOOLS = {
    "bash": {
        "description": _description(),
        "parameters": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout_ms": {"type": "integer"},
                "background": {"type": "boolean"},
                "job_id": {"type": "string"},
                "wait_ms": {"type": "integer"},
                "kill": {"type": "boolean"},
            },
            "required": [],
        },
        # R16 观测胸牌：输出文本扫描产物 + changes[] 快照区变更展开（W16 追溯半）
        "obs": {"artifacts": "output_text", "changes": {"op": "bash", "from": "change_list"}},
        "run": _run_bash,
    },
}


def _guard_kill_by_name(command: str) -> None:
    """拦下「按进程名通杀」：这类命令会顺手杀死本 agent 自己的 guest 进程。

    为什么必须在执行层拦（而不是只写进描述）：`node.exe` / `chrome.exe` / `python.exe` 是
    本机共享进程名，memory guest 本身就是 `node.exe`。实测事故链是——
    `Stop-Process -Name node` → memory guest 死亡 → 内核 dispatch 对进程型 guest 返回
    `DomainUnavailable`（Display: `[K700] execution domain 'memory' not available in this
    build`）→ 插件状态仍是 Running，之后每次调用都 K700，只能重启宿主。按名杀是「一次
    手滑、全场报废」，且模型看到 K700 还会以为是「这个构建不支持」，越查越远。

    判据刻意宽松（只要出现按名杀的组合就拒），因为误拒的代价只是让模型改用 PID，
    而漏放的代价是记忆服务被自己杀死。
    """
    low = command.lower()
    hit = None
    if "stop-process" in low and "-name" in low:
        hit = "Stop-Process -Name"
    elif "taskkill" in low and "/im" in low:
        hit = "taskkill /IM"
    elif "killall" in low:
        hit = "killall"
    elif "get-process" in low and "-name" in low:
        hit = "Get-Process -Name"
    if hit is None:
        return
    raise ToolError(
        f"禁止按进程名通杀（命中 `{hit}`）：node.exe / chrome.exe / python.exe 都是本机共享"
        "进程名，其中 memory guest 就是 node.exe —— 按名杀会把宿主自己的记忆服务一起杀死，"
        "之后每次调用都返回 K700（表现为「跑久了突然中断，重启才好」）。"
        "请先按端口或命令行定位 PID（Get-CimInstance Win32_Process / netstat -ano），"
        "再 `Stop-Process -Id <PID>` 或 `taskkill /PID <pid> /T /F` 只杀目标。",
        code="KILL_BY_NAME_BLOCKED",
        field="command",
    )


def _guard_command_allow(command: str) -> None:
    """命令级前缀白名单（env ``BASH_COMMAND_ALLOW``）——给「只派活不自己干」的人格补上机制闸。

    为什么必须有这一层：调度台人格的 ``write_file``/``edit_file`` 已被工具白名单挡掉，
    但 ``bash`` 仍在白名单里，而 bash 能写文件、能跑构建、能杀进程——工具白名单挡住的是
    「工具名」，挡不住「bash 一句话干同一件事」。故在**执行层**按命令串收窄，与
    ``parse_name_list``/``tools_allow`` 共用同一套三态语义：

      * env 未设置 / 空串 / 只含逗号 → 不限制（存量实例行为逐字不变）；
      * env == ``"-"`` → 禁止一切 bash（空集哨兵，危险默认值只能显式触发）；
      * 其余按 ``,`` 切成前缀列表，命令 strip 后必须命中某一前缀才放行。

    命中规则三层（按序）：① 先禁 shell 拼接/重定向/替换——前缀白名单挡不住
    ``cmd1 && cmd2`` 或 ``python x.py > file`` 这种「前缀合法、尾巴越界」的绕过；
    ② 命令 strip 后 startswith 某一前缀（两边 strip + Windows 下大小写不敏感，与
    ``files.py`` 的 normcase 思路一致）；③ 都不中则 fail-loud，消息里列出被拒命令
    前 200 字符和当前允许的前缀清单——模型只有看得见「允许什么」才改得对。
    """
    raw = os.environ.get("BASH_COMMAND_ALLOW", "").strip()
    if not raw:  # 未配置 / 空串 → 向后兼容，不限制
        return
    if raw != "-":
        prefixes = [p.strip() for p in raw.split(",") if p.strip()]
        if not prefixes:  # `" , ,"` 只含分隔符 → 与 parse_name_list 一致按未配置处理
            return
    else:
        prefixes = []

    # ① 先禁拼接/重定向/替换：否则 `python scripts/board.py && rm -rf x` 这种
    # 「前缀合法、后半句越界」的话术能把前缀白名单变成摆设。
    if any(tok in command for tok in (";", "&&", "||", "|", ">", "<", "`", "$(")):
        raise ToolError(
            "bash 命令被拒绝：本会话启用了命令级白名单，而该命令含有 shell 拼接/重定向/替换"
            "（`;`、`&&`、`||`、`|`、`>`、`<`、反引号、`$(`）。前缀白名单只能约束整条命令，"
            "一句话里串第二条命令就能绕过——请拆成多次调用，每次只跑一条白名单前缀内的命令。",
            code="BASH_CHAIN_BLOCKED",
            field="command",
        )

    # ② 前缀命中（两边 strip + 大小写不敏感）
    low = command.strip().lower()
    if any(low.startswith(p.lower()) for p in prefixes):
        return

    # ③ 都没中 → 列出「被拒命令 + 允许清单」，让模型能自我修正
    shown = command.strip()[:200]
    if raw == "-":
        hint = "本会话禁止一切 bash"
    else:
        allow_list = "、".join(f"`{p}`" for p in prefixes)
        hint = f"本会话仅允许这些前缀：{allow_list}"
    raise ToolError(
        f"bash 命令被命令级白名单拒绝: `{shown}`——{hint}。"
        "本会话的 bash 只用于「查账」（看板/画像/索引/记忆摘要 + 实例接口），"
        "不要试图用 bash 读写文件、跑构建、装软件或排查技术卡点；"
        "需要动手的活请按任务派给有相应工具的会话。",
        code="BASH_COMMAND_DENIED",
        field="command",
    )


def _strip_leading_cd(command: str) -> str:
    """剥掉命令的**前导** `cd <dir> &&` / `cd <dir> &`（cwd 已是工作区根，这段是冗余）。

    只动开头的一层 cd：命令中间的 `cd`（如 `cd sub && ls`）不动——那是在切子目录，
    语义上确实需要。剥完若命令为空则原样返回（由调用方报错，不静默执行空命令）。

    实测依据：今日 bash 调用 7711 次中 7196 次（93%）以 cd 开头，每次多带 ~30–50 token，
    且在长会话里被反复重发（放大进 cache_read）。
    """
    s = command.strip()
    for _ in range(2):  # 允许 `cd a && cd b && cmd`（最多剥两层）
        if not s.lower().startswith("cd "):
            break
        rest = s[3:].lstrip()
        if rest.startswith("/d "):
            rest = rest[3:].lstrip()
        if rest.startswith('"'):
            end = rest.find('"', 1)
            if end < 0:
                break
            after = rest[end + 1:].lstrip()
        elif rest.startswith("'"):
            end = rest.find("'", 1)
            if end < 0:
                break
            after = rest[end + 1:].lstrip()
        else:
            idx = rest.find(" ")
            if idx < 0:
                after = ""
            else:
                after = rest[idx:].lstrip()
        if after.startswith("&&"):
            s = after[2:].lstrip()
        elif after.startswith("&"):
            s = after[1:].lstrip()
        else:
            break
    return s or command
