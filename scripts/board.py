#!/usr/bin/env python
"""任务看板 / 灵感看板 CLI —— agent 侧对 `.rsi/board.json` 的**唯一写口（仅任务）**。

**灵感归用户，agent 只读**（I-20261108-04 第 1 条）。原话：「灵感是用户记录碎片想法的地方。
不需要呈现 agent 对灵感的总结。agent 运行的时候在需要的情况下只是读取灵感，agent 不能编辑，
用户可以编辑。」故本 CLI 侧移除了全部灵感写命令（`insp-add`/`insp-set`/`insp-adopt`/
`insp-edit`/`insp-rm`）：agent 对灵感的权限收缩为**读**（`list`/`show`/`stats`/`resolve`）。
灵感的增删改只走 UI（host `/api/board` 的 inspiration.* op，唯一调用方是用户界面）。

那「这条灵感被哪件任务采纳」怎么记？**记在任务一侧**（`task-upsert` 的 `inspirations`
字段），不反向改灵感对象。理由：一个事实只存一处，就不存在「两边说法不一致」；
而任务本来就是 agent 的领域，把关联写在任务上是权限的自然延伸，不是越界。

为什么是 CLI 而不是技能工具：技能工具（skills/*/tools.json）装载后默认**未启用**，需用户在
设置面板批准；bash 是缺省启用集。若 agent 的写作通道依赖「要人点一下才生效」的入口，任务
看板的闭环就断在配置上。故 CLI 是保证通道，`skills/rsi-board/` 只承载「怎么想、怎么写」。

数据契约见 `docs/self-evolution/01-单会话与任务看板.md` §2；Rust 侧 `host/src/web/api/board.rs`
是同一份契约的**灵感写**实现（UI 用）。两侧共享三条纪律：
  1. 读 → 改 → 写，按 id 合并，不做整表覆盖（两边并发写不互相吞条目）；
  2. 写盘 tmp + 原子替换（半截 JSON 永不落地）；
  3. 状态枚举封闭、字段长度与条数上限固定（越界即拒，不静默截断）。

用法（agent 侧全部命令；**灵感无写命令**）：
    python scripts/board.py list [--status doing] [--compact]
    python scripts/board.py show T-20261107-01
    python scripts/board.py stats
    python scripts/board.py task-upsert --file plan.json        # JSON 文件或 - 读 stdin
    python scripts/board.py task-status T-20261107-01 doing --note "开始改 Rust"
    python scripts/board.py task-progress T-20261107-01 3/5 --note "路由已通"
    python scripts/board.py task-append T-... --artifact outputs/x.md
    python scripts/board.py refresh            # 只会重建缺失字段（不删条目）

退出码：0 成功；1 业务失败（打印 {"ok":false,"error":{...}}）；2 参数错。
"""

from __future__ import annotations

from contextlib import nullcontext

import argparse
import json
import os
import re
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

# ── 契约常量（与 Rust 侧 board.rs 逐字一致；改一侧必须改另一侧）────────────────
TASK_STATUSES = ("planning", "doing", "verifying", "done", "blocked", "cancelled")
PLAN_STATUSES = ("pending", "in_progress", "completed", "cancelled")
# D5 分解与委派：每个 plan 步必须显式说是谁干——否则「计划」只是一句话列表，
# 看不出哪步该交给子代理/哪步要现造技能。owner 是**决策记录**，不是调度指令。
PLAN_OWNERS = ("self", "subagent", "skill")
PRIORITIES = ("P0", "P1", "P2", "P3")
EFFORTS = ("small", "medium", "large")
INSP_STATUSES = ("open", "adopted", "archived")
MAX_TASKS = 200
MAX_INSP = 500
MAX_PLAN = 50
MAX_ACCEPTANCE = 30
MAX_TAGS = 10
MAX_TITLE = 120
MAX_GOAL = 500
MAX_STEP = 200
MAX_NOTE = 500
MAX_INSP_TEXT = 2000
MAX_TAG = 32
MAX_ID = 40
# 会话 id 上限：session / origin_session / dispatch_session 同一个尺（与 Rust 侧
# `/api/trace`、`/api/board/link` 的 64 字符校验同源）。
MAX_SESSION = 64
# 评价体系（C1）：acceptance = 人读的标准；checks = 机跑的证明；evaluation = 跑出来的结论。
MAX_CHECKS = 30
# I-4 证据落盘：一次检查的完整输出上限。evidence 只留尾部 2000 字，中段（多行报错、
# 表格、diff）事后要靠这个文件复核；单文件设上限防一条刷屏命令写满磁盘。
_EVIDENCE_MAX_BYTES = 512 * 1024
_EVIDENCE_TAIL = 2000
MAX_CMD = 500
CHECK_KINDS = ("cmd", "file", "grep", "manual")
CHECK_STATUSES = ("pending", "pass", "fail", "skip")
VERDICTS = ("none", "pending", "pass", "fail")
# 受约束的插件化看板（C4）：声明式布局，白名单校验，顺序由 kind 钉死。
LAYOUT_KINDS = ("tasks", "inspirations", "metrics")
# v13：`workspace` 也是分组维度。用户诉求原话是「全部中分类编号，一眼可以看到
# 哪个工作区的任务」——分组是这件事最直接的表达，比在每行末尾挂个小徽章更省眼。
# 与 `host/src/web/api/board.rs::GROUP_BYS` 必须逐字同源（Rust 侧有跨语言用例守着）。
GROUP_BYS = ("status", "priority", "skill", "workspace")
FILTERS = ("all", "open", "done")
METRIC_IDS = ("by_status", "by_skill", "verdict", "acceptance")
MAX_SECTIONS = 6
MAX_SECTION_TITLE = 40
SECTION_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,23}$")

DEFAULT_LAYOUT = {
    "sections": [
        {"id": "tasks", "kind": "tasks", "title": "任务看板", "group_by": "status", "filter": "all", "limit": 30},
        {"id": "insp", "kind": "inspirations", "title": "灵感"},
    ]
}

TASK_ID_RE = re.compile(r"^T-\d{8}-\d{2,3}$")
INSP_ID_RE = re.compile(r"^I-\d{8}-\d{2,3}$")

# ── task-upsert 的字段规格（`--help` 末尾原样印出）──────────────────────────────
# 为什么规格要印在 --help 里（I-20261116 实测）：子窗口的 agent 连撞 4 次 BAD_ARG
# （task 级写了 in_progress、自造 id `T-blind-full`、acceptance 给了裸字符串），
# 第 4 次才对；另一个窗口查了 --help 就放弃了——**规格不在调用点同框**，模型只能猜。
# 提示词 brief 档也印同一份（skills.rs），两处必须同时在位，且枚举逐字一致
# （tests/test_board_schema_contract.py 守着这条不变量）。
# 枚举由下面的常量格式化进来，不手抄字面量——手抄必然漂移。
TASK_UPSERT_HELP = f"""\
JSON schema（task-upsert 读 ONE JSON 对象；`--file -` 从 stdin 读）

最小可用形状：
  {{"title": "一句话标题", "status": "planning", "priority": "P1",
   "plan": [{{"step": "第一步", "status": "pending", "owner": "self"}}],
   "acceptance": ["可核对的验收项"],
   "resourcing": {{"model": "current", "effort": "medium"}}}}

字段规则（违反即拒，不做纠正/不猜）：
  id            省略即由 CLI 自动分配（形如 T-20261107-01）。自己写就必须匹配
                T-YYYYMMDD-NN；写 `T-foo-bar` 这类会被拒。
  status        task 级，只能是 {"|".join(TASK_STATUSES)}
                —— in_progress 不是 task 级状态（它属于 plan 步）。
  plan[].status 只能是 {"|".join(PLAN_STATUSES)}
  plan[].owner  只能是 {"|".join(PLAN_OWNERS)}（记录谁干，不是调度指令）
  acceptance    必须是**字符串数组**；给一整段裸字符串会被拒。
  priority      {"|".join(PRIORITIES)}；resourcing.model 取 current|cheap|strong；
                resourcing.effort 取 {"|".join(EFFORTS)}
  checks        数组，元素 {{id, kind, name, target, timeout_secs}}；
                kind 取 {"|".join(CHECK_KINDS)}；grep 另接受 scope（文件或目录，缺省 "." 会扫整个工作区）
                与 pattern（默认取 target）。target 必须是真实存在的绝对路径或仓库根相对路径。
  verify_cmd    可选字符串：可直接执行的真实验收命令 + 期望输出摘要（如 pytest 尾行含 N passed）；
                回执必须附它的实际输出；长命令用 bash background=true 后台作业，禁止 sleep 轮询。
  outcomes      {{brief, pro}}，两条短句，移到 done 时写。
  session       旧字段（**兼容别名，仍读写**），等价于 origin_session。
  origin_session   可选，发布该任务的会话 id（≤64 字符）=「用户↔调度台」那一路；缺省取
                当前会话（bash 工具注入的 RSI_SESSION，子代理会话归到父会话），无则 "main"；
                更新存量任务沿用原值。前端「发布会话」入口读此字段：非 main 才显示跳转按钮。
  dispatch_session 可选，**调度台↔任务 agent** 那一路的会话 id（≤64 字符），缺省 ""（还没派发
                过就留空）。它由调度台派发时写，不是「发布会话」；前端第二个 tab 读它。
                旧账本只有 session 一个字段，跑 `backfill-sessions` 回填：session → origin_session，
                dispatch_session 留空（除非 .rsi/dispatch-deliveries.jsonl 能明确推出）。

常见拒因（实测撞过的，照着改就能过）：
  - status: 'in_progress'        → task 级没有它，用 doing / verifying
  - id: 'T-blind-full'           → 形状错，省略 id 让它自动分配
  - acceptance: "一整段字符串"    → 必须是 ["第一条", "第二条"]
  被拒时任务**不在**看板上（用户看不到任何东西）：改完形状立刻重试，不要放着。"""


class BoardError(Exception):
    """业务错误：带 code/field，CLI 出口统一序列化。"""

    def __init__(self, message: str, code: str = "BAD_ARG", field: str | None = None):
        super().__init__(message)
        self.code = code
        self.field = field


# ── 路径与时钟 ────────────────────────────────────────────────────────────────


def workspace_root() -> Path:
    env = os.environ.get("WORKSPACE_ROOT", "").strip()
    return Path(env) if env else Path.cwd()


# v12（B 方案）：任务的「归属工作区」标签。
#
# 为什么要它（用户 2026-11-09 提的「要不要每个工作区一块板」）：账本**只有一本**
# （见 data_root 的长注释），但「这本账现在记的是哪个项目的活」这个信息原先丢了——
# 28 条任务全部 session=main，没有任何字段能回答「这件是 1108 那个项目的」。
# 于是一本账里混着多个项目的活，用户在自己项目的窗口里看不出哪些是自己的。
#
# 解法不是拆板（那会退回「每窗口各一块、互不相见」），而是给每条记一个**归属标签**，
# 再让视图按标签过滤：同一个文件，两种投影。
#
# 标签取**目录名**而不是完整路径：完整路径（`D:\ZH\vibe code\WF\1108`）既长又含
# 反斜杠，在 UI 里是噪声，且换机器就失真；目录名（`1108`）足够区分用户自己开的窗口。
# 同名目录冲突时用户看到的是两个同标签分组——比一片完整路径更好认，不为这种边缘
# 情况引入哈希后缀（那才是真正难懂的东西）。
MAX_WORKSPACE = 64


def workspace_tag() -> str:
    """当前进程所属工作区的短标签；解析不出则空串（**不猜**）。

    空串的语义是「不知道归属」，不是「属于某个叫空的目录」：视图侧把空标签的条目
    在两个过滤档里都显示，宁可多显示也不让老条目凭空消失（28 条既有任务全无此字段，
    一旦按标签硬过滤，它们会集体消失——那不是整理，那是丢账）。
    """
    try:
        name = workspace_root().resolve().name
    except (OSError, RuntimeError):
        return ""
    return name[:MAX_WORKSPACE]


def data_root() -> Path:
    """看板/画像的数据根：`RSI_HOME`（代码根）优先，退化到工作区。

    为什么数据跟着代码根走、而不是跟着工作区走（v11，I-20261108-14）：
    v10 只修了「能力在哪」（RSI_HOME 让子窗口找得到 board.py），但「数据在哪」
    仍绑 WORKSPACE_ROOT。结果每个窗口各有一块板：主窗口 22 条、子窗口 0 条，
    两边的板永不相见——用户实测「新窗口里任务在跑、左侧看板没变化」。

    判据：看板是 agent 与用户之间的**账**，账只有一本；工作区只是「这本账
    当前记到哪个项目」。把账拆成 N 份，等于让用户在每个窗口重新建立上下文，
    而看板存在的全部理由就是避免这件事。

    与 Rust 侧 `host/src/web/api/board.rs::data_root` 判定顺序必须逐字一致，
    否则 CLI 与 UI 会写两份文件——那是最难查的一种不一致。
    """
    for key in ("RSI_HOME", "WORKSPACE_ROOT"):
        env = os.environ.get(key, "").strip()
        if env:
            return Path(env)
    return Path.cwd()


def board_path() -> Path:
    """`RSI_BOARD_PATH`（相对或绝对）覆盖，缺省 `<data_root>/.rsi/board.json`。"""
    env = os.environ.get("RSI_BOARD_PATH", "").strip()
    p = Path(env) if env else Path(".rsi") / "board.json"
    if not p.is_absolute():
        p = data_root() / p
    return p


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def stale_minutes() -> int:
    """BUG-3：doing 任务多久没更新算 stale（默认 20 分钟，RSI_BOARD_STALE_MINUTES 可配）。"""
    try:
        return max(1, int(os.environ.get("RSI_BOARD_STALE_MINUTES", "20")))
    except (TypeError, ValueError):
        return 20


def task_is_stale(t: dict) -> bool:
    """只标注不改状态：任务仍 doing 且 updated_at 距今超过阈值即 True。"""
    if str(t.get("status", "")) != "doing":
        return False
    raw = str(t.get("updated_at", "") or "")
    if not raw:
        return False
    try:
        ts = datetime.strptime(raw[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    except ValueError:
        return False
    return (datetime.now(timezone.utc) - ts).total_seconds() > stale_minutes() * 60


def today() -> str:
    return datetime.now().strftime("%Y%m%d")


# ── 读写 ─────────────────────────────────────────────────────────────────────


def empty_board() -> dict:
    return {"version": 1, "updated_at": now_iso(), "tasks": [], "inspirations": [],
            "layout": json.loads(json.dumps(DEFAULT_LAYOUT))}


def load() -> dict:
    """读板。缺文件 → 空板；坏 JSON → 空板 + corrupt 标记（调用方决定是否提示，绝不静默覆盖坏文件）。"""
    p = board_path()
    if not p.is_file():
        return empty_board()
    try:
        raw = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        board = empty_board()
        board["corrupt"] = True
        return board
    if not isinstance(raw, dict):
        board = empty_board()
        board["corrupt"] = True
        return board
    board = empty_board()
    for k in ("tasks", "inspirations", "archived_tasks"):
        v = raw.get(k)
        if isinstance(v, list):
            board[k] = [x for x in v if isinstance(x, dict)]
    lay = raw.get("layout")
    if isinstance(lay, dict) and isinstance(lay.get("sections"), list):
        board["layout"] = lay
    board["updated_at"] = str(raw.get("updated_at") or board["updated_at"])
    return board


def all_tasks(board: dict) -> list[dict]:
    """热区 + 归档。给「按 ID 找任务」「跨任务聚合」用；占额度、列表、提示词注入只用 board["tasks"]。"""
    return list(board.get("archived_tasks") or []) + list(board["tasks"])


def _lock_path() -> Path:
    return board_path().parent / "board.lock"


class BoardLock:
    """跨进程独占锁（G4a）：读→改→写整段互斥。

    为什么必须有：`board.py`（agent）与 host `/api/board`（UI）都是「load → 改 → save」。
    两路并行时 A 读到旧快照、B 写入新条目、A 再整体覆盖 → B 的条目凭空消失。
    这不是理论风险：I-20261108-06 要求「不同任务可以并行」，并行一旦开闸，两件任务
    各自登记进度就是常态，丢更新会直接表现为「我明明加了一步，看板上没有」。

    实现选型（三条取舍）：
    1. **文件锁而非内存锁**：写者是两个不同进程（Python CLI / Rust host），进程内锁拦不住。
    2. **`O_CREAT|O_EXCL` 而非 flock**：Windows 上 Python 的 `fcntl` 不存在，
       `msvcrt.locking` 语义又按字节区间、行为不一致。独占创建空文件跨平台一致，
       代价是崩溃可能留残锁——故带**过期时间**（stale 判定见 `_acquire`）。
    3. **拿不到就失败，不阻塞等待**：看板写是用户可感知的短操作，阻塞会让 UI 卡住；
       宁可明确报「正在被写入，请重试」，也不让调用方在锁上空转。
    """

    def __init__(self, timeout: float = 3.0, stale: float = 15.0):
        self.timeout = timeout      # 最多等多久（秒）：短重试窗口，不是无界等待
        self.stale = stale          # 锁超过这个年龄视为残锁（持锁者已死）
        self.fh = None

    def __enter__(self):
        import time
        p = _lock_path()
        p.parent.mkdir(parents=True, exist_ok=True)
        deadline = time.time() + self.timeout
        reclaimed = 0
        while True:
            try:
                self.fh = os.open(str(p), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
                os.write(self.fh, f"{os.getpid()} {time.time():.3f}".encode())
                return self
            except FileExistsError:
                # 残锁回收：进程崩在锁内时文件会留下。按 mtime 年龄判定，超龄即删。
                try:
                    age = time.time() - p.stat().st_mtime
                except OSError:
                    age = 0.0
                if age > self.stale:
                    try:
                        p.unlink()
                    except OSError:
                        pass  # 别人刚好也删了：让下一轮重试处理
                    # 必须有 sleep：锁文件被另一个存活进程打开时 unlink 会一直失败
                    # （Windows 上删除打开中的文件直接 OSError），而残锁年龄仍 > stale，
                    # 于是「删不掉 → continue」变成无 sleep 的死循环——实测把一个 eval
                    # 进程烧到 213s CPU 且永不退出，还占着锁让后续所有写命令一起卡死。
                    reclaimed += 1
                    if reclaimed > 3:
                        raise BoardError(
                            "看板锁无法回收（.rsi/board.lock 被其他进程持有且已超龄）："
                            "按 PID 结束该进程后删除该文件再重试",
                            code="LOCKED", field="board",
                        ) from None
                    time.sleep(0.05)
                    continue
                if time.time() >= deadline:
                    raise BoardError(
                        "看板正在被另一个写入方修改（.rsi/board.lock 被占用），请稍后重试",
                        code="LOCKED", field="board",
                    ) from None
                time.sleep(0.05)

    def __exit__(self, *exc):
        p = _lock_path()
        if self.fh is not None:
            try:
                os.close(self.fh)
            finally:
                self.fh = None
        try:
            p.unlink()
        except OSError:
            pass
        return False


def archive_keep() -> int:
    """archived_tasks 在 board.json 内保留的条数（BOARD_ARCHIVE_KEEP，缺省 80，0=不轮转）。"""
    try:
        return max(0, int(os.environ.get("BOARD_ARCHIVE_KEEP", "80")))
    except (TypeError, ValueError):
        return 80


def _trim_archive(board: dict) -> int:
    """归档轮转：archived_tasks 超出保留数的最旧条目追加到 `.rsi/board-archive.jsonl`。

    为什么：board.json 是单文件全量读写，archived 曾达 403 条（1.8MB）——每次 list/save
    都要整份解析与重写，是 hot spot。已归档任务只是冷账，挪到 append-only jsonl 后
    board.json 保持有界；归档账仍可 grep/人工查看（不丢数据）。
    返回移出的条数。
    """
    keep = archive_keep()
    arch = board.get("archived_tasks") or []
    if keep <= 0 or len(arch) <= keep:
        return 0
    cut = len(arch) - keep
    moved, kept = arch[:cut], arch[cut:]
    try:
        p = board_path().parent / "board-archive.jsonl"
        p.parent.mkdir(parents=True, exist_ok=True)
        with p.open("a", encoding="utf-8") as f:
            for t in moved:
                f.write(json.dumps(t, ensure_ascii=False) + "\n")
    except OSError:
        return 0  # 写归档账失败就不动 board.json，避免数据只在一处丢
    board["archived_tasks"] = kept
    return len(moved)


def save(board: dict) -> Path:
    """原子写盘。**调用方必须已持有 board.lock**（见 `BoardLock` / `locked()`）。"""
    p = board_path()
    p.parent.mkdir(parents=True, exist_ok=True)
    _trim_archive(board)
    board["version"] = 1
    board["updated_at"] = now_iso()
    board.pop("corrupt", None)
    tmp = p.parent / (p.name + ".tmp")
    tmp.write_text(json.dumps(board, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    os.replace(tmp, p)  # 原子替换：崩溃不留半截 JSON
    return p


def locked() -> BoardLock:
    """写入口的统一用法：`with locked(): board = load(); …; save(board)`。"""
    return BoardLock()


# ── 校验 ─────────────────────────────────────────────────────────────────────


def _str(v, field: str, limit: int, required: bool = True) -> str:
    if v is None:
        if required:
            raise BoardError(f"{field} 不能为空", field=field)
        return ""
    if not isinstance(v, str):
        raise BoardError(f"{field} 必须是字符串", field=field)
    s = v.strip()
    if required and not s:
        raise BoardError(f"{field} 不能为空", field=field)
    if len(s) > limit:
        raise BoardError(f"{field} 超过 {limit} 字符", field=field)
    return s


def _enum(v, field: str, allowed: tuple, default: str | None = None) -> str:
    if v is None:
        if default is not None:
            return default
        raise BoardError(f"{field} 缺失（可选 {list(allowed)}）", field=field)
    if not isinstance(v, str) or v not in allowed:
        raise BoardError(f"{field} 必须是 {list(allowed)} 之一，收到 {v!r}", field=field)
    return v


def _str_list(v, field: str, limit_item: int, limit_count: int) -> list[str]:
    if v is None:
        return []
    if not isinstance(v, list):
        raise BoardError(f"{field} 必须是数组", field=field)
    if len(v) > limit_count:
        raise BoardError(f"{field} 最多 {limit_count} 项", field=field)
    out = []
    for i, x in enumerate(v):
        out.append(_str(x, f"{field}[{i}]", limit_item))
    return out


def validate_layout(raw: dict) -> dict:
    """受约束的插件化看板（C4）：章节声明式，但**枚举封闭 + 顺序钉死**。

    为什么不是自由排布：用户明确「应该有约束，而不是随意排布」。故这里只允许
    三类章节（tasks/inspirations/metrics）、三种分组维度、三种筛选、四个指标，
    且**章节在文件里的先后不影响渲染顺序**——顺序由 kind 的固定优先级决定
    （tasks → metrics → inspirations），同类内按数组顺序。这样即使配置文件被
    手改成乱序，界面仍稳定可预期。
    """
    if not isinstance(raw, dict):
        raise BoardError("layout 必须是对象", field="layout")
    secs_raw = raw.get("sections")
    if not isinstance(secs_raw, list):
        raise BoardError("layout.sections 必须是数组", field="layout.sections")
    if len(secs_raw) > MAX_SECTIONS:
        raise BoardError(f"layout.sections 最多 {MAX_SECTIONS} 个", field="layout.sections")
    seen: set[str] = set()
    out: list[dict] = []
    for i, s in enumerate(secs_raw):
        if not isinstance(s, dict):
            raise BoardError(f"sections[{i}] 必须是对象", field="sections")
        sid = _str(s.get("id"), f"sections[{i}].id", 24)
        if not SECTION_ID_RE.match(sid):
            raise BoardError(f"sections[{i}].id 形状不合法（小写字母/数字/连字符）", field="sections")
        if sid in seen:
            raise BoardError(f"sections[{i}].id 重复：{sid}", field="sections")
        seen.add(sid)
        kind = _enum(s.get("kind"), f"sections[{i}].kind", LAYOUT_KINDS)
        sec: dict = {"id": sid, "kind": kind,
                     "title": _str(s.get("title"), f"sections[{i}].title", MAX_SECTION_TITLE,
                                   required=False) or sid}
        if kind == "tasks":
            sec["group_by"] = _enum(s.get("group_by"), f"sections[{i}].group_by", GROUP_BYS, default="status")
            sec["filter"] = _enum(s.get("filter"), f"sections[{i}].filter", FILTERS, default="all")
            lim = s.get("limit", 30)
            if isinstance(lim, bool) or not isinstance(lim, int) or not (1 <= lim <= 200):
                raise BoardError(f"sections[{i}].limit 必须是 1..200 的整数", field="sections")
            sec["limit"] = lim
        elif kind == "metrics":
            sec["metrics"] = _str_list(s.get("metrics") or list(METRIC_IDS),
                                      f"sections[{i}].metrics", 16, len(METRIC_IDS))
            bad = [m for m in sec["metrics"] if m not in METRIC_IDS]
            if bad or not sec["metrics"]:
                raise BoardError(f"sections[{i}].metrics 只能是 {list(METRIC_IDS)} 的非空子集，"
                                 f"收到 {bad or '空'}", field="metrics")
        out.append(sec)
    if not out:
        raise BoardError("layout.sections 不能为空（至少一个章节）", field="layout.sections")
    # 顺序钉死：kind 优先级固定，同类内保持声明顺序——配置乱序也不影响渲染。
    rank = {k: n for n, k in enumerate(("tasks", "metrics", "inspirations"))}
    out.sort(key=lambda s: rank[s["kind"]])
    return {"sections": out}


def validate_checks(raw) -> list[dict]:
    """可执行验收（C1）：`cmd`/`file`/`grep` 由 CLI 跑，`manual` 只登记待人判。

    设计取舍：**不在看板里做沙箱**。cmd 走 subprocess 在工作区执行，等于把
    「agent 已经有的 bash 权限」搬到验收环节——问题不是权限，而是**把「我说做完了」
    换成「跑给你看」**。故不做白名单命令，只做：超时、工作区 cwd、输出截断、
    状态机封闭（pending/pass/fail/skip）、结果必须带证据（exit_code/摘录）。
    """
    if raw is None:
        return []
    if not isinstance(raw, list):
        raise BoardError("checks 必须是数组", field="checks")
    if len(raw) > MAX_CHECKS:
        raise BoardError(f"checks 最多 {MAX_CHECKS} 条", field="checks")
    out = []
    for i, c in enumerate(raw):
        if not isinstance(c, dict):
            raise BoardError(f"checks[{i}] 必须是对象", field="checks")
        kind = _enum(c.get("kind") or "cmd", f"checks[{i}].kind", CHECK_KINDS)
        cid = _str(c.get("id") or f"c{i + 1}", f"checks[{i}].id", 24)
        if not SECTION_ID_RE.match(cid):
            raise BoardError(f"checks[{i}].id 形状不合法", field="checks")
        item: dict = {
            "id": cid,
            "kind": kind,
            "name": _str(c.get("name") or cid, f"checks[{i}].name", MAX_STEP),
            "status": _enum(c.get("status"), f"checks[{i}].status", CHECK_STATUSES, default="pending"),
        }
        if kind in ("cmd", "grep", "file"):
            item["target"] = _str(c.get("target"), f"checks[{i}].target", MAX_CMD)
            if kind == "grep":
                # `scope`/`pattern` 必须透传：_run_check 靠它们把扫描收窄到单文件。
                # 丢掉的后果不是「检查变松」而是「扫整个工作区」——实测一次 eval 从
                # 0.01s 涨到 90s+，超过插件 60s deadline 后被打死，锁还留在盘上。
                if c.get("scope"):
                    item["scope"] = _str(c.get("scope"), f"checks[{i}].scope", MAX_CMD)
                if c.get("pattern"):
                    item["pattern"] = _str(c.get("pattern"), f"checks[{i}].pattern", MAX_CMD)
            if kind == "cmd":
                to = c.get("timeout_secs", 60)
                if isinstance(to, bool) or not isinstance(to, int) or not (1 <= to <= 600):
                    raise BoardError(f"checks[{i}].timeout_secs 必须是 1..600 的整数", field="checks")
                item["timeout_secs"] = to
        out.append(item)
    return out


def _next_id(items: list[dict], prefix: str, pattern: re.Pattern) -> str:
    stamp = today()
    used = {str(t.get("id", "")) for t in items}
    for n in range(1, 100):
        cand = f"{prefix}-{stamp}-{n:02d}"
        if cand not in used:
            return cand
    raise BoardError(f"{prefix} 当日 ID 已用尽（>99）", code="ID_EXHAUSTED", field="id")


def validate_task(raw: dict, existing: dict | None) -> dict:
    """把外部 JSON 规整为合法任务；未给字段沿用 existing（更新语义），新任务给缺省。"""
    base = dict(existing or {})
    task = {
        "id": _str(raw.get("id") or base.get("id"), "id", MAX_ID),
        "title": _str(raw.get("title") if "title" in raw else base.get("title"), "title", MAX_TITLE),
        "status": _enum(
            raw.get("status") if "status" in raw else base.get("status"),
            "status", TASK_STATUSES, default="planning",
        ),
        "priority": _enum(
            raw.get("priority") if "priority" in raw else base.get("priority"),
            "priority", PRIORITIES, default="P2",
        ),
        "goal": _str(raw.get("goal") if "goal" in raw else base.get("goal"), "goal", MAX_GOAL, required=False),
    }
    if not TASK_ID_RE.match(task["id"]):
        raise BoardError(f"id 形状不合法（应形如 T-20261107-01），收到 {task['id']!r}", field="id")

    # plan：给了就整表替换（与 todo 工具同款「全量替换」语义，避免增量合并歧义）
    plan_raw = raw.get("plan") if "plan" in raw else base.get("plan")
    plan = []
    if isinstance(plan_raw, list):
        if len(plan_raw) > MAX_PLAN:
            raise BoardError(f"plan 最多 {MAX_PLAN} 步", field="plan")
        for i, st in enumerate(plan_raw):
            if not isinstance(st, dict):
                raise BoardError(f"plan[{i}] 必须是对象", field="plan")
            step = {
                "step": _str(st.get("step"), f"plan[{i}].step", MAX_STEP),
                "status": _enum(st.get("status"), f"plan[{i}].status", PLAN_STATUSES, default="pending"),
                # D5：谁执行这一步。self=本体会做；subagent=该交给子代理（省上下文）；
                # skill=要现造/现装技能或工具（物力自造的入口）。缺省 self 是安全的：
                # 不写 ≠ 委派，避免模型用「没填」隐式放大工作量。
                "owner": _enum(st.get("owner"), f"plan[{i}].owner", PLAN_OWNERS, default="self"),
            }
            note = st.get("note")
            if note is not None:
                step["note"] = _str(note, f"plan[{i}].note", MAX_STEP, required=False)
            plan.append(step)
    elif plan_raw is not None:
        raise BoardError("plan 必须是数组", field="plan")
    task["plan"] = plan

    # resourcing：人财物
    res_raw = raw.get("resourcing") if "resourcing" in raw else base.get("resourcing")
    res_raw = res_raw if isinstance(res_raw, dict) else {}
    prev_res = base.get("resourcing") if isinstance(base.get("resourcing"), dict) else {}
    effort_raw = res_raw.get("effort", prev_res.get("effort"))
    budget_raw = res_raw.get("budget_secs", prev_res.get("budget_secs", 0))
    if isinstance(budget_raw, bool) or not isinstance(budget_raw, int) or budget_raw < 0:
        raise BoardError("resourcing.budget_secs 必须是非负整数（0=不限）", field="resourcing.budget_secs")
    task["resourcing"] = {
        "model": _str(res_raw.get("model", prev_res.get("model", "current")),
                      "resourcing.model", 64, required=False) or "current",
        "effort": _enum(effort_raw, "resourcing.effort", EFFORTS, default="medium"),
        "skills": _str_list(res_raw.get("skills", prev_res.get("skills")), "resourcing.skills", 64, 20),
        "tools": _str_list(res_raw.get("tools", prev_res.get("tools")), "resourcing.tools", 64, 20),
        "budget_secs": budget_raw,
    }

    task["acceptance"] = _str_list(
        raw.get("acceptance", base.get("acceptance")), "acceptance", 300, MAX_ACCEPTANCE
    )
    # v0.2.25 验收契约外置：verify_cmd = 可直接执行的真实命令 + 期望输出摘要；
    # 调度台提示词要求回执附实际输出，不再接受“测试通过”这种自报。
    task["verify_cmd"] = _str(
        raw.get("verify_cmd", base.get("verify_cmd")), "verify_cmd", MAX_CMD, required=False
    )
    # C1 评价体系：人读的标准（acceptance）+ 机跑的证明（checks）+ 跑出来的结论（evaluation）。
    if "checks" in raw:
        task["checks"] = validate_checks(raw.get("checks"))
    else:
        task["checks"] = validate_checks(base.get("checks"))
    evaluation = base.get("evaluation") if isinstance(base.get("evaluation"), dict) else {}
    task["evaluation"] = {
        "verdict": _enum(evaluation.get("verdict"), "evaluation.verdict", VERDICTS, default="none"),
        "ran_at": _str(evaluation.get("ran_at"), "evaluation.ran_at", 40, required=False),
        "pass": int(evaluation.get("pass") or 0) if isinstance(evaluation.get("pass"), (int, float)) else 0,
        "fail": int(evaluation.get("fail") or 0) if isinstance(evaluation.get("fail"), (int, float)) else 0,
        "skip": int(evaluation.get("skip") or 0) if isinstance(evaluation.get("skip"), (int, float)) else 0,
        "note": _str(evaluation.get("note"), "evaluation.note", MAX_NOTE, required=False),
    }
    # I-5：自动收口的留痕键。本函数对 evaluation 是**白名单式重建**，故新键必须在这里
    # 显式放行——否则 cmd_eval 写下的 closed_by/closed_at 会被下一次 task-upsert 抹掉，
    # 表现是「自动收口过一次，后来痕迹就没了」。
    for k in ("closed_by", "closed_at"):
        if evaluation.get(k):
            task["evaluation"][k] = _str(evaluation.get(k), f"evaluation.{k}", 40, required=False)

    # 验收闸：进 verifying/done 时 acceptance 不得为空（提示级——回写 warn 不阻断，
    # 因为「改一个错别字」这类任务写不出有意义验收项，硬闸会逼模型编造）。
    progresses = [s for s in plan if s["status"] in ("completed", "in_progress")]
    done = sum(1 for s in plan if s["status"] == "completed")
    prog_raw = raw.get("progress") if isinstance(raw.get("progress"), dict) else {}
    prev_prog = base.get("progress") if isinstance(base.get("progress"), dict) else {}
    total = prog_raw.get("total", len(plan) if plan else prev_prog.get("total", 0))
    done_n = prog_raw.get("done", done if plan else prev_prog.get("done", 0))
    if isinstance(total, bool) or not isinstance(total, int) or total < 0:
        raise BoardError("progress.total 必须是非负整数", field="progress.total")
    if isinstance(done_n, bool) or not isinstance(done_n, int) or done_n < 0:
        raise BoardError("progress.done 必须是非负整数", field="progress.done")
    task["progress"] = {
        "done": min(done_n, total) if total else done_n,
        "total": total,
        "note": _str(prog_raw.get("note", prev_prog.get("note")), "progress.note", MAX_NOTE, required=False),
    }
    task["inspirations"] = _str_list(
        raw.get("inspirations", base.get("inspirations")), "inspirations", MAX_ID, 20
    )
    # D5 分解：parent = 本任务由哪个任务分解而来（空 = 顶层任务）。只做一层引用，
    # 不做递归树——「分解」的用途是「看这一大坨被拆成了哪几件」，不是另一套层级系统。
    parent = _str(raw.get("parent", base.get("parent")), "parent", MAX_ID, required=False)
    if parent:
        if not TASK_ID_RE.match(parent):
            raise BoardError(f"parent 形状不合法（应形如 T-20261107-01），收到 {parent!r}", field="parent")
        if parent == task["id"]:
            raise BoardError("parent 不能指向自己", field="parent")
    task["parent"] = parent
    task["artifacts"] = _str_list(raw.get("artifacts", base.get("artifacts")), "artifacts", 300, 50)
    # G5（I-20261108-04 第 3 条）：任务完成后**两条线**。
    # 用户原话：「一条是确认任务是否专业的、按照计划、需求完成了。另一条是需要把任务的
    # 结果通俗化的呈现出来，这才是看板的终极意义」。
    #   brief = 给人看的一句话结论（非专业读者能据此决定「接下来要不要管它」）
    #   pro   = 给 agent 自己看的专业结论（做了什么、怎么验证、遗留什么），供后续同类
    #           任务 digest 复用；此前这类内容散在对话里，换个任务就找不回来了。
    # 两个字段都**可选**：没到 done 的任务不该被逼着写结论（逼出来的是套话）。
    # 但 done 且两者皆空 → 给 warning（见 check_acceptance_warning），因为「做完了但
    # 说不清结果」正是用户抱怨的那件事。
    outs = raw.get("outcomes") if isinstance(raw.get("outcomes"), dict) else {
        k: raw.get(k) for k in ("brief", "pro") if k in raw
    }
    prev_outs = base.get("outcomes") if isinstance(base.get("outcomes"), dict) else {}
    task["outcomes"] = {
        "brief": _str(outs.get("brief", prev_outs.get("brief")), "outcomes.brief", MAX_GOAL, required=False),
        "pro": _str(outs.get("pro", prev_outs.get("pro")), "outcomes.pro", MAX_NOTE * 2, required=False),
    }
    # K4：显式 session > 存量原值（在别的会话里更新任务不能改写锚点）> 当前会话
    # （bash 工具注入的 RSI_SESSION；子代理会话 "x#sub-n" 归到其父会话 x）> "main"。
    _sid = (os.environ.get("RSI_SESSION") or "").strip()
    if "#sub-" in _sid:
        _sid = _sid.split("#sub-", 1)[0]
    default_session = _sid or "main"
    # P1-B④：一个 session 拆成**两路**——origin_session（用户↔调度台，即「发布会话」）与
    # dispatch_session（调度台↔任务 agent）。旧 `session` 键保留原值不删，作兼容别名：
    # 读侧缺 origin_session 时回落它（旧账本 / 旧前端都还认这个键）。
    # 优先级：显式 origin_session > 存量 origin_session > 显式 session（老调用方只认旧键）
    #        > 存量 session（旧账）> 当前会话。
    _origin = raw.get("origin_session") if "origin_session" in raw else (
        base.get("origin_session") or raw.get("session") or base.get("session")
    )
    task["origin_session"] = _str(_origin, "origin_session", MAX_SESSION, required=False) or default_session
    # dispatch_session 缺省空串：没派发过就是没有，**不猜**（存量回填同理，只有
    # dispatch-deliveries.jsonl 能唯一推出时才填，见 backfill_sessions）。
    task["dispatch_session"] = _str(
        raw.get("dispatch_session") if "dispatch_session" in raw else base.get("dispatch_session"),
        "dispatch_session", MAX_SESSION, required=False,
    )
    # 旧别名：显式给了就用给的；否则沿用存量原值；新任务跟随 origin_session。
    if "session" in raw or base.get("session"):
        task["session"] = _str(raw.get("session", base.get("session")), "session", MAX_SESSION,
                               required=False) or default_session
    else:
        task["session"] = task["origin_session"]
    # v12：归属工作区标签。规则：
    #   ① 显式给了就用给的（用户/agent 可以纠正归属）；
    #   ② 更新既有任务时**沿用原值**——否则在 A 窗口改一下 B 窗口的任务，归属就被
    #      改写成 A，等于把账搬了家；
    #   ③ 新建且没给 → 当前进程的工作区标签；解析不出就留空（不猜）。
    if "workspace" in raw:
        task["workspace"] = _str(raw.get("workspace"), "workspace", MAX_WORKSPACE, required=False)
    elif base.get("workspace"):
        task["workspace"] = str(base["workspace"])
    else:
        task["workspace"] = workspace_tag()
    task["created_at"] = str(base.get("created_at") or now_iso())
    task["updated_at"] = now_iso()
    del progresses
    return task


def check_acceptance_warning(task: dict) -> str | None:
    """收尾提醒：验收标准 / 机跑证据 / 结论。

    G5：三条都要报，不再「遇到第一条就返回」——以前 acceptance 空就只提 acceptance，
    用户补了验收再跑才看见「还缺结论」，一来一回多两轮。一次说全更省事。
    """
    warns: list[str] = []
    if task["status"] in ("verifying", "done") and not task["acceptance"]:
        warns.append(
            "acceptance 为空却已进入 "
            f"{task['status']}：没有验收标准的「完成」不可核对，请补 1-3 条可判定的验收条目。"
        )
    # C1：登记了可执行检查却没跑（或跑挂了）就宣告完成——这是「自证」而不是「证据」。
    checks = task.get("checks") or []
    verdict = (task.get("evaluation") or {}).get("verdict", "none")
    if checks and task["status"] == "done" and verdict != "pass":
        warns.append(
            f"checks 有 {len(checks)} 条但 evaluation.verdict={verdict} 却已 done："
            "请先跑 `python scripts/board.py eval <ID>`，全 PASS 再收尾。"
        )
    # G5：done 却说不出结果——「做完了但不知道做了啥」正是用户抱怨的那件事。
    # 提示级（不阻断）：检查全过但还没写结论，是常见的中途状态，不该卡住收尾。
    outs = task.get("outcomes") if isinstance(task.get("outcomes"), dict) else {}
    if task["status"] == "done" and not (outs.get("brief") or outs.get("pro")):
        warns.append(
            "任务已 done 但 outcomes 为空：给一句话结论（outcomes.brief，给人看："
            "「这件事现在是什么状态、你还要不要管它」）和专业结论（outcomes.pro，给 agent 看："
            "做了什么 / 怎么验证的 / 遗留什么）。看板的意义不只是「完成了」，而是「结果是什么」。"
        )
    return " ".join(warns) if warns else None


# ── 命令 ─────────────────────────────────────────────────────────────────────


def _evidence_log(log_dir: Path | None, check_id: str, text: str) -> str | None:
    """I-4：把一次检查的完整输出落盘，返回相对 data_root 的路径；失败返回 None。

    为什么要有这条通道：evidence 里只留尾部 2000 字，中段（多行报错、表格、diff）
    事后无法复核——「跑过了」与「跑出了什么」是两件事。

    落盘失败必须返回 None 而不是抛：这是证据便利通道，不是判定前提，绝不能因为
    写不了日志就让一条本来 pass 的检查变成异常（与 bash 工具溢出落盘同一条纪律）。
    """
    if log_dir is None:
        return None
    try:
        log_dir.mkdir(parents=True, exist_ok=True)
        safe = "".join(ch if (ch.isalnum() or ch in "-_") else "_" for ch in str(check_id))[:40] or "check"
        p = log_dir / f"{safe}.log"
        body = text.encode("utf-8")
        if len(body) > _EVIDENCE_MAX_BYTES:
            body = body[:_EVIDENCE_MAX_BYTES] + (
                f"\n…[证据上限 {_EVIDENCE_MAX_BYTES // 1024}KB，其后 "
                f"{len(body) - _EVIDENCE_MAX_BYTES} 字节未写入]…\n"
            ).encode("utf-8")
        p.write_bytes(body)
        try:
            return p.relative_to(data_root()).as_posix()
        except ValueError:
            return str(p)
    except OSError:
        return None


def _run_check(check: dict, ws: Path, log_dir: Path | None = None) -> dict:
    """跑一条可执行验收，返回 {status, evidence}。超过 scope 的条目记 skip 而非 fail：

    - `manual` 永远 skip（待人判，agent 不能自己给自己判过）；
    - `file` 只判存在性（内容判定交给 grep），附带大小与修改时间；
    - `grep` 走纯 Python 扫描（不引第三方、不依赖 PATH 里的 findstr）；
    - `cmd` 走 shell，超时或非零退出即 fail，输出尾部 2000 字进 evidence，
      完整输出落盘到 `log_dir/<check>.log` 并记 `log_path`（I-4）。
    """
    kind = check.get("kind")
    ev: dict = {"at": now_iso()}
    if kind == "manual":
        return {"status": "skip", "evidence": {**ev, "reason": "human-judged"}}
    target = str(check.get("target") or "")
    if kind == "file":
        p = Path(target)
        p = p if p.is_absolute() else ws / p
        try:
            exists = p.exists()
        except OSError:
            exists = False
        info: dict = {}
        try:
            st = p.stat()
            info = {"size": st.st_size,
                    "mtime": datetime.fromtimestamp(st.st_mtime, timezone.utc).isoformat()}
        except OSError:
            info = {}  # 不存在就是没有大小/时间，不留半截字段
        return {"status": "pass" if exists else "fail",
                "evidence": {**ev, "path": target, "exists": exists, **info}}
    if kind == "grep":
        pattern = str(check.get("pattern") or target)
        scope = str(check.get("scope") or ".")
        root = Path(scope)
        root = root if root.is_absolute() else ws / root
        # v0.2.17：scope 路径根本不存在 → **skip 而非 fail**。旧行为把「扫描目标不在这个
        # 工作区（比如安装树里没有 runtime/crates/host/src）」判成 hits=0 → fail，
        # 于是同一条 checks 在主仓库通过、在安装树被误降 doing（假阴性）。不存在 = 没法判。
        if not root.exists():
            return {"status": "skip",
                    "evidence": {**ev, "pattern": pattern, "scope": scope,
                                 "reason": "scope_not_found",
                                 "note": f"scope 路径不存在: {scope}（无法判定，记 skip 而非 fail）"}}
        hits = 0
        sample: list[str] = []
        try:
            # scope 可以是文件也可以目录。写成文件时 rglob("*") 返回空 → 检查永远 fail，
            # 之前靠「scope 被丢掉、退化成全工作区扫描」才偶然通过（假通过）。
            files = [root] if root.is_file() else list(root.rglob("*"))
            for f in files:
                if not f.is_file() or f.stat().st_size > 1_000_000:
                    continue
                # 噪声排除只看「scope 之内」的路径部件。若按绝对路径判，显式把 scope 指到
                # target/ 里面时（验证运行目录 web-dist 的常见做法）整棵树都会被当噪声跳过，
                # hits 恒为 0 → 检查永远 fail。那不是「没做」，是判据自己看不见。
                try:
                    parts = f.relative_to(root).parts
                except ValueError:
                    parts = f.parts
                if any(part in (".git", "node_modules", "target", "target-selfupdate",
                                "__pycache__", ".venv") for part in parts):
                    continue
                try:
                    text = f.read_text(encoding="utf-8", errors="ignore")
                except OSError:
                    continue
                if pattern and pattern in text:
                    hits += 1
                    if len(sample) < 5:
                        sample.append(str(f.relative_to(ws)) if str(f).startswith(str(ws)) else str(f))
                if hits >= 200:
                    break
        except OSError as e:
            return {"status": "fail", "evidence": {**ev, "error": str(e)}}
        return {"status": "pass" if hits else "fail",
                "evidence": {**ev, "pattern": pattern, "scope": scope, "hits": hits, "sample": sample}}
    if kind == "cmd":
        import subprocess
        to = int(check.get("timeout_secs") or 60)
        # v13：**必须剥掉 Windows 的 `\\?\` 长路径前缀**。`WORKSPACE_ROOT` 常常带着它
        # （本机就是 `\\?\D:\ZH\vibe code\WF\1109`），而 `cmd.exe` 不认 UNC 形式的工作目录，
        # 会静默退到 `C:\Windows` 再执行命令——表现是 `python: can't open file
        # 'C:\Windows\.scratch\verify.py'`，或者干脆在错的目录里跑完给个假的 exit=0。
        # 这类假失败最难查：检查内容是对的，结论却是错的。
        cwd = str(ws)
        if cwd.startswith("\\\\?\\"):
            cwd = cwd[4:]
        try:
            r = subprocess.run(target, shell=True, cwd=cwd, capture_output=True,
                               text=True, encoding="utf-8", errors="replace", timeout=to)
        except subprocess.TimeoutExpired:
            return {"status": "fail",
                    "evidence": {**ev, "command": target, "timeout_secs": to}}
        except OSError as e:
            return {"status": "fail",
                    "evidence": {**ev, "command": target, "error": str(e)}}
        raw_out = (r.stdout or "") + (r.stderr or "")
        # I-4：先落盘再截尾——反过来的话落下的就是被截过的那份，等于没留证据。
        log_path = _evidence_log(log_dir, str(check.get("id") or "check"), raw_out)
        evidence = {**ev, "command": target, "exit_code": r.returncode,
                    "tail": raw_out.strip()[-_EVIDENCE_TAIL:]}
        if log_path:
            evidence["log_path"] = log_path
        return {"status": "pass" if r.returncode == 0 else "fail", "evidence": evidence}
    return {"status": "skip", "evidence": {**ev, "reason": f"未实现的 kind: {kind}"}}


def cmd_eval(args: argparse.Namespace) -> dict:
    """C1 评价执行器：把「我说做完了」换成「跑给你看」。"""
    board = load()
    task = next((t for t in board["tasks"] if t.get("id") == args.id), None)
    if task is None:
        raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")
    checks = task.get("checks") if isinstance(task.get("checks"), list) else []
    if not checks:
        raise BoardError(
            "该任务没有可执行检查（checks 为空）：先在 task-upsert 里写 checks，"
            "或用 `task-status` 的 acceptance 走人判路径",
            code="NO_CHECKS", field="checks",
        )
    only = {c.strip() for c in (args.only or "").split(",") if c.strip()}
    ws = workspace_root()
    # I-4：证据根从 `board_path()` 派生（`<数据根>/.rsi/evidence/<task>/`），不从
    # workspace_root() 派生——看板跟着 RSI_HOME 走，证据必须跟着同一本账走，
    # 否则 CLI 跑出来的证据和 UI 展示的位置是两个目录（data_root 的教训）。
    ev_dir = board_path().parent / "evidence" / str(task.get("id") or args.id)
    results, npass, nfail, nskip = [], 0, 0, 0
    for c in checks:
        if only and c.get("id") not in only:
            results.append({"id": c.get("id"), "status": c.get("status", "pending"),
                            "kept": True})
            continue
        r = _run_check(c, ws, ev_dir)
        c["status"] = r["status"]
        c["evidence"] = r["evidence"]
        c["last_run"] = now_iso()
        npass += r["status"] == "pass"
        nfail += r["status"] == "fail"
        nskip += r["status"] == "skip"
        results.append({"id": c.get("id"), "name": c.get("name"), "kind": c.get("kind"),
                        "status": r["status"]})
    verdict = "fail" if nfail else ("pass" if npass else "pending")
    prev = task.get("evaluation") if isinstance(task.get("evaluation"), dict) else {}
    task["evaluation"] = {
        "verdict": verdict, "ran_at": now_iso(),
        "pass": npass, "fail": nfail, "skip": nskip,
        "note": _str(args.note, "evaluation.note", MAX_NOTE, required=False) or prev.get("note", ""),
    }
    task["checks"] = checks
    if verdict == "fail" and task.get("status") in ("verifying", "done"):
        task["status"] = "doing"  # 验收挂了不许停在验收/完成态（把「假完成」退回执行）
    # I-5：过线即发证。三条同时成立才收口——① 全过；② 已在验收态（planning/doing 还在干活，
    # 不替人提前宣告完成）；③ 没有未完成的计划步骤（证据只覆盖 checks，步骤是人的账）。
    # 只写 closed_by/closed_at 留痕，**不写 outcomes**：机器写不出「所以呢」，那仍归代理。
    steps = task.get("plan") if isinstance(task.get("plan"), list) else []
    open_steps = [s for s in steps if isinstance(s, dict)
                  and s.get("status") in ("pending", "in_progress")]
    if verdict == "pass" and task.get("status") == "verifying" and not open_steps:
        task["status"] = "done"
        task["evaluation"]["closed_by"] = "eval"
        task["evaluation"]["closed_at"] = now_iso()
    task["updated_at"] = now_iso()
    save(board)
    out = {"ok": True, "id": args.id, "verdict": verdict,
           "pass": npass, "fail": nfail, "skip": nskip,
           "status": task.get("status"), "checks": results}
    if nfail:
        out["failed"] = [r["id"] for r in results if r["status"] == "fail"]
    return out


def cmd_check_add(args: argparse.Namespace) -> dict:
    """追加一条可执行检查（不必整表重写任务）。"""
    board = load()
    task = next((t for t in board["tasks"] if t.get("id") == args.id), None)
    if task is None:
        raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")
    raw = json.loads(Path(args.file).read_text(encoding="utf-8"))
    if isinstance(raw, dict) and "checks" not in raw:
        raw = {"checks": [raw]}
    checks = validate_checks(task.get("checks"))
    for c in validate_checks(raw.get("checks") if isinstance(raw, dict) else raw):
        if any(x["id"] == c["id"] for x in checks):
            raise BoardError(f"checks id 重复：{c['id']}", field="checks")
        checks.append(c)
    task["checks"] = validate_checks(checks)
    task["updated_at"] = now_iso()
    save(board)
    return {"ok": True, "id": args.id, "checks": len(task["checks"])}


def cmd_layout(args: argparse.Namespace) -> dict:
    """C4 受约束的插件化看板：读 / 写 layout（白名单校验，写盘即规整）。"""
    board = load()
    if args.file:
        raw = json.loads(Path(args.file).read_text(encoding="utf-8"))
        if isinstance(raw, dict) and "sections" not in raw and "layout" in raw:
            raw = raw["layout"]
        board["layout"] = validate_layout(raw)
        save(board)
        return {"ok": True, "layout": board["layout"], "path": str(board_path())}
    secs = (board.get("layout") or {}).get("sections")
    if not isinstance(secs, list):
        secs = json.loads(json.dumps(DEFAULT_LAYOUT))["sections"]
    return {"ok": True, "layout": {"sections": secs}, "path": str(board_path())}


def _task_digest(t: dict, brief: bool = False) -> dict:
    """跨任务聚合的最小信息面（C3）：够判「同类」，不带整块正文。"""
    res = t.get("resourcing") if isinstance(t.get("resourcing"), dict) else {}
    ev = t.get("evaluation") if isinstance(t.get("evaluation"), dict) else {}
    out = {
        "id": t.get("id"), "title": t.get("title"), "status": t.get("status"),
        "priority": t.get("priority"),
        "progress": t.get("progress"), "skills": res.get("skills") or [],
        "model": res.get("model"), "effort": res.get("effort"),
        "verdict": ev.get("verdict", "none"),
        "checks": len(t.get("checks") or []),
        "updated_at": t.get("updated_at"),
    }
    if not brief:
        out["goal"] = t.get("goal", "")
        out["acceptance"] = t.get("acceptance") or []
        out["artifacts"] = t.get("artifacts") or []
        out["note"] = (t.get("progress") or {}).get("note", "") if isinstance(t.get("progress"), dict) else ""
        # G5：同类归纳要带上「上次到底做成了什么」，否则 digest 只回答「做过」而不回答
        # 「结果如何」——那正是用户说「看板的终极意义是呈现结果」时缺的那半块。
        outs = t.get("outcomes") if isinstance(t.get("outcomes"), dict) else {}
        out["outcome_brief"] = outs.get("brief", "")
        out["outcome_pro"] = outs.get("pro", "")
    return out


def cmd_digest(args: argparse.Namespace) -> dict:
    """C3 跨任务聚合：按 skill / 状态 / 时间聚合同类任务，回答「这类事以前怎么做的」。

    为什么在 CLI 而不在每轮 prompt：整块看板塞进上下文是 O(看板) 的每轮开销。
    聚合是**按需检索**——要归纳同类任务时才查一次，结果自己控制粒度（--limit / --brief）。
    """
    board = load()
    tasks = board["tasks"]
    if args.skill:
        tasks = [t for t in tasks
                 if args.skill in ((t.get("resourcing") or {}).get("skills") or [])]
    if args.status:
        _enum(args.status, "status", TASK_STATUSES)
        tasks = [t for t in tasks if t.get("status") == args.status]
    order = {s: i for i, s in enumerate(TASK_STATUSES)}
    tasks = sorted(tasks, key=lambda t: order.get(str(t.get("status")), 99))
    tasks = tasks[: max(1, int(args.limit))]
    by_skill: dict[str, dict] = {}
    for t in all_tasks(board):
        for s in ((t.get("resourcing") or {}).get("skills") or []):
            slot = by_skill.setdefault(s, {"skill": s, "total": 0, "open": 0, "done": 0})
            slot["total"] += 1
            if t.get("status") in ("done",):
                slot["done"] += 1
            elif t.get("status") not in ("cancelled", "blocked"):
                slot["open"] += 1
    out = {"ok": True, "tasks": [_task_digest(t, args.brief) for t in tasks],
           "total": len(tasks)}
    if by_skill:
        out["by_skill"] = sorted(by_skill.values(), key=lambda x: -x["total"])
    if args.with_inspirations:
        out["inspirations"] = [
            {"id": i.get("id"), "text": i.get("text"), "status": i.get("status"),
             "tags": i.get("tags") or []}
            for i in board["inspirations"][:20]
        ]
    return out


RESOLVE_RE = re.compile(r"@([TI]-\d{8}-\d{2,3})")


def cmd_resolve(args: argparse.Namespace) -> dict:
    """C2 @引用装载：把用户文本里的 `@T-…` / `@I-…` 解析成上下文块。

    为什么由 CLI 预解析而不是让模型自己 `show`：引用是**输入的一部分**，不是
    待办事项。让模型先发一次工具调用再回答，会在多引用时变成 N 次往返；这里一次
    调用给全（含任务的目标/计划/验收/检查结论、灵感原文与关联任务）。
    """
    board = load()
    text = args.text or ""
    ids = []
    for m in RESOLVE_RE.finditer(text):
        if m.group(1) not in ids:
            ids.append(m.group(1))
    tasks = {t.get("id"): t for t in all_tasks(board)}
    insps = {i.get("id"): i for i in board["inspirations"]}
    blocks, missing = [], []
    for i in ids:
        if i in tasks:
            t = tasks[i]
            blocks.append({
                "ref": i, "type": "task",
                "title": t.get("title"), "status": t.get("status"), "priority": t.get("priority"),
                "goal": t.get("goal", ""),
                "plan": t.get("plan") or [], "acceptance": t.get("acceptance") or [],
                "checks": [{"id": c.get("id"), "name": c.get("name"), "kind": c.get("kind"),
                            "status": c.get("status")} for c in (t.get("checks") or [])],
                "evaluation": t.get("evaluation") or {},
                "resourcing": t.get("resourcing") or {},
                "progress": t.get("progress") or {},
                "artifacts": t.get("artifacts") or [],
                "inspirations": t.get("inspirations") or [],
            })
        elif i in insps:
            it = insps[i]
            blocks.append({
                "ref": i, "type": "inspiration",
                "text": it.get("text"), "tags": it.get("tags") or [],
                "status": it.get("status"),
                "tasks": [{k: tasks.get(x, {}).get(k) for k in ("id", "title", "status")}
                          for x in (it.get("tasks") or [])],
            })
        else:
            missing.append(i)
    # @引用同现时的排序提示：任务按状态机顺序，灵感在后（任务是账，灵感是料）。
    order = {s: n for n, s in enumerate(TASK_STATUSES)}
    blocks.sort(key=lambda b: (0 if b["type"] == "task" else 1,
                               order.get(b.get("status"), 99)))
    out = {"ok": True, "refs": blocks, "count": len(blocks)}
    if missing:
        out["missing"] = missing
    if not ids:
        out["note"] = "未发现 @T-/@I- 引用；本命令只做解析，不改板"
    return out


def _ws_matches(item: dict, want: str) -> bool:
    """条目是否属于 `want` 这个工作区视图。

    空标签的条目在**任何**视图里都显示——那是「老条目，归属未知」，不是「属于别的
    工作区」。反过来若按等值过滤，28 条既有任务会集体消失，用户以为账丢了一半。
    `want` 为空表示不过滤（全部）。
    """
    if not want:
        return True
    tag = str(item.get("workspace") or "")
    return not tag or tag == want


def _origin_session(t: dict) -> str:
    """任务的「用户↔调度台」会话 id：新字段优先，缺了回落旧 `session`（旧账本 / 旧前端）。"""
    return str(t.get("origin_session") or t.get("session") or "")


def cmd_list(args: argparse.Namespace) -> dict:
    board = load()
    tasks = board["tasks"]
    if args.status:
        _enum(args.status, "status", TASK_STATUSES)
        tasks = [t for t in tasks if t.get("status") == args.status]
    # `--workspace <tag>` 过滤；缺省不过滤（agent 与秘书要的是全部）。
    want = str(getattr(args, "workspace", "") or "")
    if want:
        tasks = [t for t in tasks if _ws_matches(t, want)]
    # P1-B④：`--session <id>` 同时匹配**两路**会话（origin_session / dispatch_session），
    # 旧 `session` 作 origin 的回落——这样「这个会话牵涉到哪些任务」一问就全（发布它的 +
    # 在它里面干活的）。空 = 不过滤。
    want_sid = str(getattr(args, "session", "") or "")
    if want_sid:
        tasks = [t for t in tasks if want_sid in (_origin_session(t), str(t.get("dispatch_session") or ""))]
    tasks = sorted(tasks, key=lambda t: (PRIORITIES.index(t.get("priority", "P2"))
                                         if t.get("priority") in PRIORITIES else 9,
                                         str(t.get("updated_at", ""))), reverse=False)
    order = {s: i for i, s in enumerate(TASK_STATUSES)}
    tasks = sorted(tasks, key=lambda t: order.get(str(t.get("status", "planning")), 99))
    # BUG-3：只标注不改状态——doing 任务超阈值没更新即 stale=True（前端/ agent 据此催进度）。
    for t in tasks:
        t["stale"] = task_is_stale(t)
    # 可选展示：给 doing/verifying 任务卡附带投递侧活性（交接状态 + 回合心跳），
    # 不传 --with-activity 时不读心跳/派发账，保持原输出不变。
    with_activity = bool(getattr(args, "with_activity", False))
    if with_activity:
        now_ms = int(datetime.now(timezone.utc).timestamp() * 1000)
        for t in tasks:
            if str(t.get("status") or "") in ("doing", "verifying"):
                t["activity"] = _activity_summary_for_task(str(t.get("id") or ""), now_ms)
    if args.compact:
        keys = ("id", "title", "status", "priority", "progress", "workspace",
                "stale", "origin_session", "dispatch_session")
        if with_activity:
            keys = keys + ("activity",)
        tasks = [{k: t.get(k) for k in keys} for t in tasks]
    out = {"ok": True, "path": str(board_path()), "tasks": tasks, "total": len(tasks),
           "workspace": want or None, "current_workspace": workspace_tag(),
           "session": want_sid or None, "stale_minutes": stale_minutes()}
    if board.get("corrupt"):
        out["corrupt"] = True
        out["note"] = "board.json 解析失败，已按空板返回；原文件未改动，请人工核对"
    return out


def cmd_show(args: argparse.Namespace) -> dict:
    board = load()
    for t in all_tasks(board):
        if t.get("id") == args.id:
            out = {"ok": True, "task": t, "path": str(board_path())}
            # v0.2.17：带交接单/回执摘要（人话账），show 一眼能看到「派了什么 / 回了什么」。
            tr = _transcript_for(task_id=args.id)
            if tr:
                handoffs = [x for x in tr if x.get("kind") == "handoff"]
                receipts = [x for x in tr if x.get("kind") in ("receipt", "error")]
                out["dispatch"] = {
                    "count": len(tr),
                    "handoff": (handoffs[-1].get("text") if handoffs else None),
                    "receipt": ({"status": receipts[-1].get("status"),
                                 "text": receipts[-1].get("text")} if receipts else None),
                    "note": "全文用 `board.py transcript " + str(args.id) +
                            "`，实时进度用 `board.py activity`",
                }
            return out
    for i in board["inspirations"]:
        if i.get("id") == args.id:
            return {"ok": True, "inspiration": i, "path": str(board_path())}
    raise BoardError(f"未找到 {args.id}", code="NOT_FOUND", field="id")


def cmd_stats(args: argparse.Namespace) -> dict:
    board = load()
    counts = {s: 0 for s in TASK_STATUSES}
    for t in board["tasks"]:
        counts[t.get("status", "planning")] = counts.get(t.get("status", "planning"), 0) + 1
    insp = {s: 0 for s in INSP_STATUSES}
    for i in board["inspirations"]:
        insp[i.get("status", "open")] = insp.get(i.get("status", "open"), 0) + 1
    # v12：按归属工作区切片。这不是另一本账——同一份数据按标签分组，
    # 用户问「我那个项目做了多少」时才答得出来（老条目归在 "" 下，明说不详）。
    by_ws: dict[str, dict] = {}
    for t in board["tasks"]:
        k = str(t.get("workspace") or "")
        slot = by_ws.setdefault(k, {"tasks": 0, "by_status": {}})
        slot["tasks"] += 1
        st = str(t.get("status") or "planning")
        slot["by_status"][st] = slot["by_status"].get(st, 0) + 1
    return {
        "ok": True,
        "path": str(board_path()),
        "tasks": {"total": len(board["tasks"]), "by_status": counts},
        "archived": len(board.get("archived_tasks") or []),
        "inspirations": {"total": len(board["inspirations"]), "by_status": insp},
        "by_workspace": by_ws,
        "current_workspace": workspace_tag(),
        "updated_at": board.get("updated_at"),
    }


def cmd_task_upsert(args: argparse.Namespace) -> dict:
    raw_text = sys.stdin.read() if args.file == "-" else Path(args.file).read_text(encoding="utf-8")
    try:
        raw = json.loads(raw_text)
    except ValueError as e:
        raise BoardError(f"JSON 解析失败: {e}", field="file") from e
    if not isinstance(raw, dict):
        raise BoardError("顶层必须是对象", field="file")
    board = load()
    existing = None
    if not raw.get("id"):
        raw["id"] = _next_id(all_tasks(board), "T", TASK_ID_RE)
    for t in board["tasks"]:
        if t.get("id") == raw["id"]:
            existing = t
            break
    if existing is None and any(t.get("id") == raw["id"] for t in board.get("archived_tasks") or []):
        raise BoardError(f"{raw['id']} 已归档：要继续它请先 task-unarchive {raw['id']}", code="ARCHIVED",
                         field="id")
    task = validate_task(raw, existing)
    if existing is None and len(board["tasks"]) >= MAX_TASKS:
        raise BoardError(f"任务数已达上限 {MAX_TASKS}，请先运行 board.py task-archive --all-done "
                         f"归档已完结任务（归档不删数据、digest 仍可查）", code="LIMIT", field="tasks")
    merged = [t for t in board["tasks"] if t.get("id") != task["id"]] + [task]
    order = {s: i for i, s in enumerate(TASK_STATUSES)}
    board["tasks"] = sorted(merged, key=lambda t: order.get(str(t.get("status")), 99))
    save(board)
    out = {"ok": True, "id": task["id"], "created": existing is None, "path": str(board_path())}
    warn = check_acceptance_warning(task)
    if warn:
        out["warning"] = warn
    return out


def cmd_task_archive(args: argparse.Namespace) -> dict:
    """看板归档（方案 A）：done/cancelled 任务挪到 archived_tasks，不占 MAX_TASKS 额度。

    为什么归档而不是删除或提高上限：上限保护的是每次全量读写与提示词注入的体积，
    「已完结」退出热区即可；数据留在同一文件里，digest/show/resolve/link 仍可查。
    未完结任务拒绝归档——归档不是「先藏起来」。
    """
    board = load()
    if args.all_done:
        keep, moved = [], []
        for t in board["tasks"]:
            (moved if t.get("status") in ("done", "cancelled") else keep).append(t)
        if not moved:
            return {"ok": True, "archived": 0, "ids": [], "path": str(board_path()),
                    "note": "没有可归档的已完结任务"}
    else:
        idx = next((n for n, t in enumerate(board["tasks"]) if t.get("id") == args.id), None)
        if idx is None:
            raise BoardError(f"未找到任务 {args.id}（不在热区；show 可查归档）", code="NOT_FOUND", field="id")
        moved = [board["tasks"].pop(idx)]
        if moved[0].get("status") not in ("done", "cancelled"):
            raise BoardError(f"{args.id} 未完结（status={moved[0].get('status')}）：归档前请先 "
                             f"task-status {args.id} done|cancelled", code="NOT_FINISHED", field="status")
        keep = board["tasks"]
    stamp = now_iso()
    for t in moved:
        t["archived_at"] = stamp
    board["tasks"] = keep
    board["archived_tasks"] = (board.get("archived_tasks") or []) + moved
    save(board)
    return {"ok": True, "archived": len(moved), "ids": [t.get("id") for t in moved],
            "tasks_total": len(board["tasks"]), "path": str(board_path())}


def cmd_task_unarchive(args: argparse.Namespace) -> dict:
    """把归档任务挪回热区（重新占额度）。"""
    board = load()
    arch = board.get("archived_tasks") or []
    idx = next((n for n, t in enumerate(arch) if t.get("id") == args.id), None)
    if idx is None:
        raise BoardError(f"未找到归档任务 {args.id}", code="NOT_FOUND", field="id")
    if len(board["tasks"]) >= MAX_TASKS:
        raise BoardError(f"任务数已达上限 {MAX_TASKS}，先归档其他任务再取回 {args.id}", code="LIMIT",
                         field="tasks")
    t = arch.pop(idx)
    t.pop("archived_at", None)
    board["tasks"] = board["tasks"] + [t]
    board["archived_tasks"] = arch
    save(board)
    return {"ok": True, "id": args.id, "tasks_total": len(board["tasks"]), "path": str(board_path())}


def cmd_task_status(args: argparse.Namespace) -> dict:
    status = _enum(args.status, "status", TASK_STATUSES)
    board = load()
    for t in board["tasks"]:
        if t.get("id") == args.id:
            t["status"] = status
            t["updated_at"] = now_iso()
            if args.note:
                t.setdefault("progress", {})
                if isinstance(t["progress"], dict):
                    t["progress"]["note"] = _str(args.note, "progress.note", MAX_NOTE, required=False)
            save(board)
            out = {"ok": True, "id": args.id, "status": status}
            warn = check_acceptance_warning(t)
            if warn:
                out["warning"] = warn
            return out
    raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")


def cmd_task_progress(args: argparse.Namespace) -> dict:
    if "/" not in args.ratio:
        raise BoardError("进度格式应为 done/total（如 3/5）", field="ratio")
    d, _, t = args.ratio.partition("/")
    try:
        done, total = int(d), int(t)
    except ValueError as e:
        raise BoardError("进度两端必须是整数（如 3/5）", field="ratio") from e
    if done < 0 or total < 0:
        raise BoardError("进度不能为负", field="ratio")
    board = load()
    for task in board["tasks"]:
        if task.get("id") == args.id:
            prev = task.get("progress") if isinstance(task.get("progress"), dict) else {}
            task["progress"] = {
                "done": min(done, total) if total else done,
                "total": total,
                "note": _str(args.note if args.note is not None else prev.get("note"),
                             "progress.note", MAX_NOTE, required=False),
            }
            if task.get("status") in ("planning",) and done > 0:
                task["status"] = "doing"  # 有进展即离开始计划态（省一次显式调用）
            task["updated_at"] = now_iso()
            save(board)
            return {"ok": True, "id": args.id, "progress": task["progress"], "status": task.get("status")}
    raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")


def cmd_task_append(args: argparse.Namespace) -> dict:
    board = load()
    for task in board["tasks"]:
        if task.get("id") == args.id:
            arts = task.get("artifacts") if isinstance(task.get("artifacts"), list) else []
            insps = task.get("inspirations") if isinstance(task.get("inspirations"), list) else []
            if args.artifact:
                for a in args.artifact:
                    _str(a, "artifact", 300)
                    if a not in arts:
                        arts.append(a)
            if args.inspiration:
                for i in args.inspiration:
                    _str(i, "inspiration", MAX_ID)
                    if i not in insps:
                        insps.append(i)
            if len(arts) > 50 or len(insps) > 20:
                raise BoardError("artifacts ≤50 / inspirations ≤20", field="task")
            task["artifacts"], task["inspirations"] = arts, insps
            task["updated_at"] = now_iso()
            save(board)
            return {"ok": True, "id": args.id, "artifacts": arts, "inspirations": insps}
    raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")


def cmd_refresh(args: argparse.Namespace) -> dict:
    """只补缺失字段，不删条目：修手改坏的板子时安全。"""
    board = load()
    fixed = 0
    for t in board["tasks"]:
        for key, default in (("status", "planning"), ("priority", "P2"), ("plan", []),
                             ("acceptance", []), ("inspirations", []), ("artifacts", []),
                             ("checks", []), ("parent", "")):
            if key not in t:
                t[key] = default
                fixed += 1
        # D5：旧板子的 plan 步没有 owner —— 补 self（不写 ≠ 委派，补缺省是保守方向）。
        if isinstance(t.get("plan"), list):
            for st in t["plan"]:
                if isinstance(st, dict) and "owner" not in st:
                    st["owner"] = "self"
                    fixed += 1
        if not isinstance(t.get("evaluation"), dict):
            t["evaluation"] = {"verdict": "none", "ran_at": "", "pass": 0, "fail": 0, "skip": 0, "note": ""}
            fixed += 1
        if not isinstance(t.get("resourcing"), dict):
            t["resourcing"] = {"model": "current", "effort": "medium", "skills": [], "tools": [], "budget_secs": 0}
            fixed += 1
        if not isinstance(t.get("progress"), dict):
            t["progress"] = {"done": 0, "total": 0, "note": ""}
            fixed += 1
        if not isinstance(t.get("outcomes"), dict):
            t["outcomes"] = {"brief": "", "pro": ""}
            fixed += 1
        # v12：归属工作区。旧条目没有这个字段 = 归属未知，**补成当前工作区而不是留空**。
        # 理由：这些条目确实都是在本工作区里产生的（v11 之前账本就落在工作区目录），
        # 留空只是把「其实知道」说成「不知道」。若用户在多窗口下想纠正归属，
        # 显式传 workspace 即可覆盖（见 validate_task 的三条规则）。
        if "workspace" not in t:
            t["workspace"] = workspace_tag()
            fixed += 1
    for i in board["inspirations"]:
        for key, default in (("tags", []), ("tasks", []), ("status", "open")):
            if key not in i:
                i[key] = default
                fixed += 1
        if "workspace" not in i:
            i["workspace"] = workspace_tag()
            fixed += 1
    save(board)
    return {"ok": True, "fixed": fixed, "path": str(board_path())}


def read_dispatch_sessions() -> dict[str, str]:
    """从 `.rsi/dispatch-deliveries.jsonl` 推出「这条任务的对接会话」。

    只认**唯一可判**的情况：同一条 `task_id` 下所有记录的 `session_id` 去重后恰好剩 1 个
    才算「明确推出」；剩 2 个以上（同一步派过多个会话、或混进了探针会话）就留空——
    猜一个只会让前端的第二个 tab 打开一个错会话，比留空更坏。
    """
    p = board_path().parent / "dispatch-deliveries.jsonl"
    try:
        lines = p.read_text(encoding="utf-8").splitlines()
    except OSError:
        return {}
    seen: dict[str, set[str]] = {}
    for line in lines:
        line = line.strip()
        if not line:
            continue
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue
        tid = str(rec.get("task_id") or "").strip()
        sid = str(rec.get("session_id") or "").strip()
        if tid and sid:
            seen.setdefault(tid, set()).add(sid)
    return {tid: next(iter(sids)) for tid, sids in seen.items() if len(sids) == 1}


def backfill_sessions(board: dict, derived: dict[str, str]) -> dict:
    """把旧账本的单个 `session` 拆成 `origin_session` / `dispatch_session`（幂等）。

    只加/补这两个字段，**不动** status/plan/checks/acceptance/progress，也**不删**旧
    `session` 键（旧前端与 Rust 侧还在读它，删了等于单方面改契约）。
    `origin_session` 取 `session`（缺省不猜当前会话——回填的是历史事实，不是新任务）；
    `dispatch_session` 只有 `derived` 能唯一推出时才填，否则留空。
    """
    changed: list[str] = []
    derived_hit: list[str] = []
    for t in all_tasks(board):
        origin = str(t.get("origin_session") or t.get("session") or "")
        dispatch = str(t.get("dispatch_session") or "")
        if not dispatch:
            dispatch = derived.get(str(t.get("id") or ""), "")
            if dispatch:
                derived_hit.append(str(t.get("id") or ""))
        if (t.get("origin_session") == origin and t.get("dispatch_session") == dispatch
                and "origin_session" in t and "dispatch_session" in t):
            continue
        t["origin_session"] = origin
        t["dispatch_session"] = dispatch
        changed.append(str(t.get("id") or ""))
    return {"changed": changed, "derived_dispatch": derived_hit}


def cmd_backfill_sessions(args: argparse.Namespace) -> dict:
    """存量回填（P1-B④）：一个 session → origin_session / dispatch_session。

    为什么是显式命令而不是 load() 自动补：`load()` 被只读命令（list/show/stats）调用，
    在那里写盘会绕开 board.lock 的并发契约（只读命令不取锁）。回填是一次性迁移动作，
    该由人/agent 显式触发，并且**改前留备份**。
    """
    board = load()
    if board.get("corrupt"):
        raise BoardError("board.json 解析失败：先人工修好再回填（不猜、不覆盖坏文件）",
                         code="CORRUPT", field="board")
    derived = {} if args.no_deliveries else read_dispatch_sessions()
    res = backfill_sessions(board, derived)
    changed = res["changed"]
    p = board_path()
    out = {"ok": True, "path": str(p), "changed": len(changed), "ids": changed,
           "dispatch_filled": sorted(set(res["derived_dispatch"])),
           "deliveries": "skipped" if args.no_deliveries else "read"}
    if not changed:
        out["written"] = False
        out["note"] = "无变更（已回填过或账本本就带两个字段）"
        return out
    if args.dry_run:
        out["written"] = False
        out["note"] = "dry-run：未写盘、未生成备份"
        return out
    stamp = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
    backup = p.with_name(p.name + ".bak-" + stamp)
    if p.is_file():
        shutil.copy2(p, backup)   # 改前留整份备份：回填错了能一键退回
        out["backup"] = str(backup)
    else:
        out["backup"] = None
    save(board)
    out["written"] = True
    return out


def cmd_task_rm(args: argparse.Namespace) -> dict:
    """删除任务（D1 可编辑的一部分）。

    为什么需要：用户原话「看板没有可编辑的功能吗，比如可以删除掉」——记错的任务
    若只能靠改状态成 cancelled 滚雪球，看板会越看越脏。删除是真删（不是归档），
    但**保留引用完整性**：被其他任务当 parent 的子任务会被摘掉 parent（不跟着删），
    灵感的 tasks 里指向它的引用一并清掉，避免留下指向空气的 ID。
    """
    board = load()
    idx = next((n for n, t in enumerate(board["tasks"]) if t.get("id") == args.id), None)
    if idx is None:
        raise BoardError(f"未找到任务 {args.id}", code="NOT_FOUND", field="id")
    removed = board["tasks"].pop(idx)
    detached = []
    for t in board["tasks"]:
        if t.get("parent") == args.id:
            t["parent"] = ""
            t["updated_at"] = now_iso()
            detached.append(t.get("id"))
    unlinked = []
    for i in board["inspirations"]:
        tasks = i.get("tasks") if isinstance(i.get("tasks"), list) else []
        if args.id in tasks:
            i["tasks"] = [x for x in tasks if x != args.id]
            i["updated_at"] = now_iso()
            unlinked.append(i.get("id"))
    save(board)
    out = {"ok": True, "id": args.id, "title": removed.get("title"),
           "path": str(board_path()), "detached": detached, "unlinked": unlinked}
    if not args.force and removed.get("status") not in ("done", "cancelled"):
        out["warning"] = f"删除的是未完结任务（status={removed.get('status')}）：若只是暂时不做，考虑 task-status {args.id} blocked"
    return out


def trace_dir() -> Path:
    """记忆插件的 trace 目录。

    判定顺序（次序本身就是结论，改动前先读这段）：
    1. **工作区里真有 trace 目录** → 用它。为什么排第一：`board.py` 是「贴在工作区里
       的工具」，它该描述**这个工作区**的记忆；而 `MEMORY_DATA_DIR` 是宿主进程 env，
       会被子进程继承——实测在宿主里跑 `board.py link` 时，env 指向的是**宿主自己**的
       记忆目录，于是 CLI 读到了另一个工作区的 trace（端到端发现的真实串扰）。
    2. 否则用 `MEMORY_DATA_DIR`（host 对 agent 子进程下发，两者同工作区时无歧义）。
    3. 都没有：回仓库缺省（调用方得到「文件不存在→空结果」，不误报）。
    """
    ws = workspace_root()
    for cand in (ws / "runtime" / "plugins" / "memory" / "data",
                 ws / "memory",
                 ws / "mem",
                 ws / "data" / "memory"):
        if (cand / "traces").is_dir():
            return cand / "traces"
    env = os.environ.get("MEMORY_DATA_DIR", "").strip()
    if env:
        p = Path(env)
        p = p if p.is_absolute() else ws / p
        return p / "traces"
    return ws / "runtime" / "plugins" / "memory" / "data" / "traces"


def scan_ref_turns(ref_id: str, session: str = "main", limit: int = 12) -> list[dict]:
    """D4 任务↔对话绑定：扫 trace 里带 refs 字段的 user 事件，找出引用过 ref_id 的轮次。

    为什么从 trace 反查而不是让模型登记：`@T-…` 是用户**明文**写出来的，天然就是
    关联键；让模型额外登记一次，它忘了就断链，而 trace 是系统写的、跑不掉的。
    `user_index`（第几条 user 事件，0 基）与前端回滚定位口径一致——点进去能直接跳到
    那一轮，不是「大概在这个会话里」。
    """
    f = trace_dir() / f"{session}.jsonl"
    if not f.is_file():
        return []
    out: list[dict] = []
    user_index = -1
    try:
        for line in f.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if not isinstance(ev, dict) or ev.get("type") != "user":
                continue
            user_index += 1
            refs = ev.get("refs")
            if not isinstance(refs, list) or ref_id not in refs:
                continue
            out.append({
                "user_index": user_index,
                "ts": ev.get("ts"),
                "text": (str(ev.get("text") or ""))[:200],
                "refs": refs,
            })
    except OSError:
        return []
    return out[-limit:]


# ── v0.2.17：调度台↔任务 agent 人话视图（transcript / activity，只读）──────────
def _transcript_path() -> Path:
    """人话交接账路径（与 Rust dispatch.rs 同口径：`<工作区>/.rsi/dispatch-transcript.jsonl`）。"""
    for p in (board_path().parent / "dispatch-transcript.jsonl",
              workspace_root() / ".rsi" / "dispatch-transcript.jsonl"):
        if p.is_file():
            return p
    return board_path().parent / "dispatch-transcript.jsonl"


def _read_jsonl(p: Path) -> list[dict]:
    """只读 jsonl：坏行/空行跳过（账本尾部可能有并发追加的半行）。"""
    out: list[dict] = []
    try:
        with p.open(encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    v = json.loads(line)
                except ValueError:
                    continue
                if isinstance(v, dict):
                    out.append(v)
    except OSError:
        return []
    return out


def _match_entry(v: dict, task_id: str, delivery_id: str) -> bool:
    if task_id and str(v.get("task_id") or "") != task_id:
        return False
    if delivery_id and str(v.get("delivery_id") or "") != delivery_id:
        return False
    return True


def _transcript_for(task_id: str = "", delivery_id: str = "") -> list[dict]:
    return [v for v in _read_jsonl(_transcript_path()) if _match_entry(v, task_id, delivery_id)]


def cmd_transcript(args: argparse.Namespace) -> dict:
    """人话交接账：交接单（我派了什么）/ 回执（对面回了什么）正文。"""
    task_id = str(getattr(args, "id", "") or "").strip()
    delivery_id = str(getattr(args, "delivery", "") or "").strip()
    if not task_id and not delivery_id:
        raise BoardError("需要 task_id（位置参数）或 --delivery", code="BAD_ARG", field="id")
    all_items = _transcript_for(task_id, delivery_id)
    lim = max(1, int(getattr(args, "limit", 200) or 200))
    items = all_items[-lim:]
    out = {"ok": True, "task_id": task_id or None, "delivery_id": delivery_id or None,
           "path": str(_transcript_path()), "total": len(all_items),
           "count": len(items), "items": items}
    if not items:
        out["note"] = ("交接账里没有匹配记录：老派单没有落正文，或这单还没受理"
                       "（v0.2.17 起 dispatch.rs 在受理/收尾时写入）")
    return out


def _deliveries_for(task_id: str = "", delivery_id: str = "") -> list[dict]:
    p = board_path().parent / "dispatch-deliveries.jsonl"
    if not p.is_file():
        alt = workspace_root() / ".rsi" / "dispatch-deliveries.jsonl"
        p = alt if alt.is_file() else p
    return [v for v in _read_jsonl(p) if _match_entry(v, task_id, delivery_id)]


def _handoff_state_for(delivery_id: str) -> dict | None:
    """② 交接状态机最新状态（.rsi/handoff-state.jsonl，与 Rust dispatch.rs 同口径）。

    状态集：queued → running → reported → delivered（另有 interrupted = 重启中断）。
    与 `status` 分开：status 是投递结果，state 是「交接链上走到哪一步」。
    """
    if not delivery_id:
        return None
    for p in (board_path().parent / "handoff-state.jsonl",
              workspace_root() / ".rsi" / "handoff-state.jsonl"):
        if not p.is_file():
            continue
        latest = None
        for v in _read_jsonl(p):
            if str(v.get("delivery_id") or "") == delivery_id:
                latest = v
        if latest:
            return latest
    return None


def _heartbeat_for(session_id: str, workspace: str = "") -> dict | None:
    """③ 回合级心跳（.rsi/heartbeat/<session>.json，与 agent-loop heartbeat.rs 同口径）。

    返回最新一份（`updated_ms` 最大）；读不到返回 None（调用方回退 trace mtime 判据）。
    """
    if not session_id:
        return None
    safe = "".join(c if (c.isalnum() or c in "._-") else "_" for c in session_id)
    roots: list[Path] = []
    if workspace:
        roots.append(Path(workspace) / ".rsi" / "heartbeat")
    roots.append(board_path().parent / "heartbeat")
    roots.append(workspace_root() / ".rsi" / "heartbeat")
    roots.append(data_root() / ".rsi" / "heartbeat")
    best: dict | None = None
    for r in roots:
        try:
            v = json.loads((r / f"{safe}.json").read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(v, dict) and int(v.get("updated_ms") or 0) > int((best or {}).get("updated_ms") or 0):
            best = v
    return best


def _instances_roots(handoff: dict | None = None) -> list[Path]:
    """候选实例根：env → 交接单里 host 写的编译期路径 → 常见部署位置（去重、只留存在的）。"""
    cands: list[Path] = []
    env = os.environ.get("RSI_INSTANCES_ROOT", "").strip()
    if env:
        cands.append(Path(env))
    if handoff and handoff.get("instances_root"):
        cands.append(Path(str(handoff["instances_root"])))
    script_root = Path(__file__).resolve().parent.parent
    for base in (data_root(), workspace_root(), script_root):
        cands.append(base / "runtime" / ".instances")
        cands.append(base / ".instances")
    seen: set[str] = set()
    out: list[Path] = []
    for c in cands:
        k = str(c)
        if k in seen:
            continue
        seen.add(k)
        if c.is_dir():
            out.append(c)
    return out


def _trace_candidates(session_id: str, handoff: dict | None = None) -> list[Path]:
    fname = f"{session_id}.jsonl"
    out: list[Path] = []
    env = os.environ.get("MEMORY_DATA_DIR", "").strip()
    if env:
        out.append(Path(env) / "traces" / fname)
    script_root = Path(__file__).resolve().parent.parent
    for base in (data_root(), workspace_root(), script_root):
        out.append(base / "runtime" / "plugins" / "memory" / "data" / "traces" / fname)
    for root in _instances_roots(handoff):
        out.extend(root.glob(f"*/memory/traces/{fname}"))
    return [p for p in out if p.is_file()]


def _tail_lines(p: Path, max_lines: int = 400) -> list[str]:
    """从文件尾读最多 max_lines 行（trace 可能上百 MB，不整文件载入）。"""
    try:
        size = p.stat().st_size
        if size <= 0:
            return []
        window = 64 * 1024
        while True:
            start = max(0, size - window)
            with p.open("rb") as f:
                f.seek(start)
                chunk = f.read(size - start)
            lines = chunk.decode("utf-8", errors="replace").splitlines()
            if start > 0 and lines:
                lines = lines[1:]  # 窗口未到文件头：首行可能是半行
            if len(lines) >= max_lines or start == 0:
                return lines[-max_lines:]
            window *= 2
    except OSError:
        return []


def _tool_brief(name: str, args) -> str:
    if not isinstance(args, dict):
        return ""
    pick = lambda k: str(args.get(k) or "")
    if name == "bash":
        raw = pick("command")
    elif name in ("read_file", "write_file", "edit_file"):
        raw = pick("path")
        if args.get("offset") is not None or args.get("limit") is not None:
            raw += f" (offset {args.get('offset', '?')}, limit {args.get('limit', '?')})"
    elif name in ("grep", "glob"):
        raw = pick("pattern") + (f" @ {pick('path')}" if pick("path") else "")
    else:
        raw = json.dumps(args, ensure_ascii=False)
    return " ".join(raw.split())[:160]


def _summarize_activity(events: list[dict], now_ms: int) -> dict:
    round_no = tool_calls = file_changes = compactions = 0
    last_ts = 0
    last_tool = None
    recent: list[dict] = []
    for ev in events:
        kind = str(ev.get("kind") or ev.get("type") or "")
        try:
            ts = int(ev.get("ts") or 0)
        except (TypeError, ValueError):
            ts = 0
        last_ts = max(last_ts, ts)
        try:
            round_no = max(round_no, int(ev.get("round") or 0))
        except (TypeError, ValueError):
            pass
        if kind == "tool_call":
            tool_calls += 1
            name = str(ev.get("name") or "?")
            brief = _tool_brief(name, ev.get("args"))
            last_tool = {"ts": ts, "name": name, "brief": brief, "round": ev.get("round")}
            recent.append({"ts": ts, "kind": "tool", "name": name, "text": brief})
        elif kind == "file_change":
            file_changes += 1
            recent.append({"ts": ts, "kind": "file",
                           "text": str(ev.get("path") or ev.get("file") or "?")})
        elif kind == "compaction":
            compactions += 1
            recent.append({"ts": ts, "kind": "compaction", "text": "上下文压缩"})
        elif kind == "user":
            recent.append({"ts": ts, "kind": "user", "text": str(ev.get("text") or "")[:120]})
    return {"round": round_no, "tool_calls": tool_calls, "file_changes": file_changes,
            "compactions": compactions, "last_event_ts": last_ts,
            "idle_ms": (now_ms - last_ts) if last_ts else 0,
            "last_tool": last_tool, "recent": recent[-12:]}


def _activity_summary_for_task(task_id: str, now_ms: int) -> dict | None:
    """任务卡附带的投递活性（`list --with-activity` 用）：最新派发 + 交接状态 + 回合心跳。

    任务状态（doing）和投递活性（心跳）是两套数据：这里只做只读汇总，不改任务状态。
    在办批还没落终态账时，从交接账 transcript 的 handoff 兜底。
    """
    task_id = str(task_id or "").strip()
    if not task_id:
        return None
    deliveries = _deliveries_for(task_id=task_id)
    dv = deliveries[-1] if deliveries else None
    if dv is None:
        handoffs = [x for x in _transcript_for(task_id=task_id) if x.get("kind") == "handoff"]
        if not handoffs:
            return None
        h = handoffs[-1]
        dv = {"delivery_id": h.get("delivery_id"), "session_id": h.get("session_id"),
              "workspace": h.get("workspace"), "status": "unknown"}
    delivery_id = str(dv.get("delivery_id") or "")
    session_id = str(dv.get("session_id") or "").strip()
    hs = _handoff_state_for(delivery_id) if delivery_id else None
    hb = _heartbeat_for(session_id, str(dv.get("workspace") or "")) if session_id else None
    out = {
        "delivery_id": delivery_id or None,
        "session_id": session_id or None,
        "status": str(dv.get("status") or "unknown"),
        "handoff_state": hs.get("state") if hs else None,
        "heartbeat": hb,
        "stale": None,
        "progressing": None,
    }
    if hb:
        hb_age = now_ms - int(hb.get("updated_ms") or 0)
        prog_age = now_ms - int(hb.get("progress_ms") or 0)
        out["stale"] = hb_age > 15_000
        out["progressing"] = prog_age <= 180_000
    return out


def cmd_activity(args: argparse.Namespace) -> dict:
    """任务 agent 实时进度：按 task_id 找派发记录 → 会话 trace → 尾读摘要。"""
    task_id = str(getattr(args, "id", "") or "").strip()
    delivery_id = str(getattr(args, "delivery", "") or "").strip()
    if not task_id and not delivery_id:
        raise BoardError("需要 task_id（位置参数）或 --delivery", code="BAD_ARG", field="id")
    now_ms = int(datetime.now(timezone.utc).timestamp() * 1000)
    transcript = _transcript_for(task_id, delivery_id)
    handoffs = [x for x in transcript if x.get("kind") == "handoff"]
    handoff = handoffs[-1] if handoffs else None
    deliveries = _deliveries_for(task_id, delivery_id)
    dv = deliveries[-1] if deliveries else None
    # 同一 task 可能派过多批：终态账里只有已收尾的旧批；在办批还没落终态账，只有交接账
    # 里有 handoff。按时间取更新的一份，否则会拿旧批的会话去读 trace（读到的不是当前在办）。
    h_ts = int((handoff or {}).get("ts") or 0)
    dv_ts = int((dv or {}).get("created_ms") or 0)
    if handoff and (dv is None or h_ts > dv_ts):
        dv = {"delivery_id": handoff.get("delivery_id"), "task_id": handoff.get("task_id"),
              "agent": handoff.get("to"), "session_id": handoff.get("session_id"),
              "workspace": handoff.get("workspace"), "status": "unknown",
              "created_ms": handoff.get("ts")}
    if dv is None:
        return {"ok": True, "found": False, "task_id": task_id or None,
                "delivery_id": delivery_id or None,
                "note": "未找到派发记录（.rsi/dispatch-deliveries.jsonl 与交接账都没有）"}
    session_id = str(dv.get("session_id")
                     or (handoff.get("session_id") if handoff else "") or "").strip()
    status = str(dv.get("status") or "unknown")
    open_ = status in ("pending", "running", "unknown")
    started = int(dv.get("started_ms") or 0)
    created = int(dv.get("created_ms") or 0)
    base = started or created
    end = now_ms if open_ else int(dv.get("finished_ms") or now_ms)
    elapsed_ms = max(0, end - base) if base else 0
    out = {"ok": True, "found": True, "task_id": dv.get("task_id") or task_id or None,
           "delivery_id": dv.get("delivery_id") or delivery_id or None,
           "agent": dv.get("agent"), "session_id": session_id,
           "workspace": dv.get("workspace"), "status": status,
           "elapsed_ms": elapsed_ms, "trace_found": False}
    # ② 交接状态机 + ③ 回合心跳（与 Rust 侧同一账本，读侧不再各算各的）。
    hs = _handoff_state_for(str(out["delivery_id"] or ""))
    out["handoff_state"] = hs.get("state") if hs else None
    out["handoff_detail"] = hs.get("detail") if hs else None
    hb = _heartbeat_for(session_id, str(dv.get("workspace") or ""))
    out["heartbeat"] = hb
    if hb:
        hb_age = now_ms - int(hb.get("updated_ms") or 0)
        prog_age = now_ms - int(hb.get("progress_ms") or 0)
        out["stale"] = hb_age > 15_000
        out["progressing"] = prog_age <= 180_000
    if not session_id:
        out["note"] = "派发记录没有 session_id，无法定位任务会话 trace"
        return out
    cands = _trace_candidates(session_id, handoff)
    if not cands:
        out["note"] = "未找到任务会话 trace（会话还没落盘，或任务尚未开跑）"
        return out
    # 主目录可能只有一条 dispatch_receipt 的 stub（trace.append 建的文件），真 trace 在
    # 实例目录里；按「更大优先、其次更新」选，避免读到 stub。
    trace = max(cands, key=lambda p: (p.stat().st_size, p.stat().st_mtime))
    events: list[dict] = []
    for line in _tail_lines(trace, 400):
        line = line.strip()
        if not line:
            continue
        try:
            v = json.loads(line)
        except ValueError:
            continue
        if isinstance(v, dict):
            events.append(v)
    summary = _summarize_activity(events, now_ms)
    last_ts = summary["last_event_ts"]
    out.update({
        "trace": str(trace),
        "trace_found": True,
        "activity": summary,
    })
    # 有心跳就按心跳判 stale（长 LLM 调用不误报、空转读文件不误报 active）；
    # 没有心跳才回退旧判据（trace 最后事件时间 > 30s）。
    if "stale" not in out:
        out["stale"] = bool(open_ and last_ts and now_ms - last_ts > 30_000)
    return out


def cmd_link(args: argparse.Namespace) -> dict:
    """任务/灵感 ↔ 对话轮次：读 trace 的 refs 字段（D4）。"""
    board = load()
    ids = {t.get("id") for t in board["tasks"]} | {i.get("id") for i in board["inspirations"]}
    if args.id not in ids:
        raise BoardError(f"未找到 {args.id}", code="NOT_FOUND", field="id")
    turns = scan_ref_turns(args.id, args.session, max(1, int(args.limit)))
    out = {"ok": True, "id": args.id, "session": args.session, "turns": turns,
           "total": len(turns), "trace": str(trace_dir() / f"{args.session}.jsonl")}
    if not turns:
        out["note"] = ("没有对话引用过它：只有在消息里写 `@" + str(args.id) +
                       "` 的轮次才会留下关联（@引用同时会把这件的上下文自动装进当轮提示词）")
    return out


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="任务看板 / 灵感看板 CLI（.rsi/board.json）")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("list", help="列出任务")
    p.add_argument("--status", default="")
    p.add_argument("--compact", action="store_true")
    p.add_argument("--with-activity", action="store_true",
                   help="给 doing/verifying 任务卡附带投递心跳/交接状态（可选展示）")
    # v12：按归属工作区过滤。空 = 全部（agent 与秘书要的就是全部）。
    p.add_argument("--workspace", default="")
    # P1-B④：按会话过滤，同时匹配 origin_session 与 dispatch_session（旧 session 作回落）。
    p.add_argument("--session", default="")
    p.set_defaults(fn=cmd_list)

    p = sub.add_parser("show", help="查看任务或灵感详情")
    p.add_argument("id")
    p.set_defaults(fn=cmd_show)

    p = sub.add_parser("stats", help="计数概览")
    p.set_defaults(fn=cmd_stats)

    p = sub.add_parser("task-upsert", help="新建或更新任务（JSON 文件或 - 读 stdin）",
                       description=TASK_UPSERT_HELP,
                       formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--file", required=True)
    p.set_defaults(fn=cmd_task_upsert)

    p = sub.add_parser("task-status", help="改任务状态")
    p.add_argument("id")
    p.add_argument("status")
    p.add_argument("--note", default=None)
    p.set_defaults(fn=cmd_task_status)

    p = sub.add_parser("task-progress", help="改进度 done/total")
    p.add_argument("id")
    p.add_argument("ratio")
    p.add_argument("--note", default=None)
    p.set_defaults(fn=cmd_task_progress)

    p = sub.add_parser("task-append", help="追加产物/关联灵感")
    p.add_argument("id")
    p.add_argument("--artifact", action="append")
    p.add_argument("--inspiration", action="append")
    p.set_defaults(fn=cmd_task_append)

    p = sub.add_parser("task-rm", help="删除任务（子任务摘 parent，灵感引用清空）")
    p.add_argument("id")
    p.add_argument("--force", action="store_true", help="未完结任务也删，不再提示")
    p.set_defaults(fn=cmd_task_rm)

    p = sub.add_parser("task-archive", help="归档已完结任务（done/cancelled）到 archived_tasks，不占上限")
    p.add_argument("id", nargs="?", default="")
    p.add_argument("--all-done", action="store_true", help="归档全部 done/cancelled 任务")
    p.set_defaults(fn=cmd_task_archive)

    p = sub.add_parser("task-unarchive", help="把归档任务挪回热区")
    p.add_argument("id")
    p.set_defaults(fn=cmd_task_unarchive)

    p = sub.add_parser("refresh", help="补齐缺失字段（不删条目）")
    p.set_defaults(fn=cmd_refresh)

    p = sub.add_parser("backfill-sessions",
                       help="存量回填：session → origin_session / dispatch_session（幂等，改前留备份）")
    p.add_argument("--dry-run", action="store_true", help="只看会改多少条，不写盘、不留备份")
    p.add_argument("--no-deliveries", action="store_true",
                   help="不从 dispatch-deliveries.jsonl 推 dispatch_session（一律留空）")
    p.set_defaults(fn=cmd_backfill_sessions)

    p = sub.add_parser("eval", help="跑可执行验收（checks），写回 evaluation")
    p.add_argument("id")
    p.add_argument("--only", default="", help="只跑指定 id，逗号分隔")
    p.add_argument("--note", default=None)
    p.set_defaults(fn=cmd_eval)

    p = sub.add_parser("check-add", help="追加一条可执行检查（JSON 文件）")
    p.add_argument("id")
    p.add_argument("--file", required=True)
    p.set_defaults(fn=cmd_check_add)

    p = sub.add_parser("layout", help="读/写看板布局（受约束的插件化章节）")
    p.add_argument("--file", default=None, help="JSON 文件；省略则只读")
    p.set_defaults(fn=cmd_layout)

    p = sub.add_parser("digest", help="跨任务聚合（同类任务归纳）")
    p.add_argument("--skill", default="", help="只聚合用了该技能的任务")
    p.add_argument("--status", default="")
    p.add_argument("--limit", default=20)
    p.add_argument("--brief", action="store_true", help="只给最小信息面")
    p.add_argument("--with-inspirations", action="store_true")
    p.set_defaults(fn=cmd_digest)

    p = sub.add_parser("resolve", help="解析文本里的 @T-/@I- 引用为上下文块")
    p.add_argument("text", nargs="?", default="")
    p.set_defaults(fn=cmd_resolve)

    p = sub.add_parser("link", help="反查引用过该任务/灵感的对话轮次（读 trace 的 refs 字段）")
    p.add_argument("id")
    p.add_argument("--session", default="main")
    p.add_argument("--limit", default=12)
    p.set_defaults(fn=cmd_link)

    # v0.2.17：调度台↔任务 agent 人话视图（只读）。transcript = 交接单/回执正文；
    # activity = 任务会话 trace 尾读派生的实时进度（轮次/最近工具/最后活动）。
    p = sub.add_parser("transcript", help="交接单/回执正文（读 .rsi/dispatch-transcript.jsonl）")
    p.add_argument("id", nargs="?", default="", help="任务 id（如 T-20261220-23）")
    p.add_argument("--delivery", default="", help="按 delivery_id 过滤")
    p.add_argument("--limit", default=200)
    p.set_defaults(fn=cmd_transcript)

    p = sub.add_parser("activity", help="任务 agent 实时进度（尾读任务会话 trace）")
    p.add_argument("id", nargs="?", default="", help="任务 id（如 T-20261220-23）")
    p.add_argument("--delivery", default="", help="按 delivery_id 过滤")
    p.add_argument("--limit", default=40)
    p.set_defaults(fn=cmd_activity)
    return ap


# 只读命令：不取锁（读不互斥，取锁只会让看板刷新互相排队）。
READ_ONLY_CMDS = frozenset({
    "list", "show", "stats", "digest", "resolve", "link", "transcript", "activity",
})


def main(argv: list[str] | None = None) -> int:
    ns = build_parser().parse_args(argv)
    # G4a：写命令整段持 board.lock（读→改→写互斥），只读命令不加锁。
    # 加在 main 而不是每个 cmd_* 里：写命令有九个，逐个包 `with` 只要漏一个就是
    # 「并行时偶发丢更新」——那种 bug 极难复现、极难归因。集中在一处判定，
    # 新增写命令忘记加锁的唯一后果是「没锁」，而不是「锁了但写错位置」。
    ctx = nullcontext() if ns.cmd in READ_ONLY_CMDS else locked()
    try:
        with ctx:
            out = ns.fn(ns)
    except BoardError as e:
        err = {"code": e.code, "message": str(e)}
        if e.field:
            err["field"] = e.field
        print(json.dumps({"ok": False, "error": err}, ensure_ascii=False))
        return 1
    except OSError as e:
        print(json.dumps({"ok": False, "error": {"code": "IO_ERROR", "message": str(e)}}, ensure_ascii=False))
        return 1
    print(json.dumps(out, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
if __name__ == "__main__":
    sys.exit(main())
