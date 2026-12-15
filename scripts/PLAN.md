# scripts/ 改造计划（I 轮：I-1 技能校验闸 / I-4 证据落盘 / I-5 过线自动收口）

> 范围：`scripts/board.py`、`scripts/release.py`、`scripts/skill_validate.py`、
> `scripts/vendor/skillkit.py`、`tests/test_board_c_round.py`。
> 本文件记录**已落地**的改动、判断依据、以及**明确不做**的范围外问题。
> `runtime/` 核心区仍按仓库约定走 `scripts/patches/*.json`，不在本文件范围。

## I-4 验收证据落盘（`scripts/board.py`）

- 现状（改前）：`_run_check` 只把 `cmd` 输出的**尾部 2000 字**塞进 `evidence.tail`，
  `file` 分支只记 `exists`。于是「跑过了」与「跑出了什么」是两件事——多行报错、表格、
  diff 的中段事后无法复核。
- 改后：
  - 常量 `_EVIDENCE_MAX_BYTES = 512*1024`、`_EVIDENCE_TAIL = 2000`（`board.py:74-75`，
    紧跟 `MAX_CHECKS = 30` 之后）。
  - `_evidence_log(log_dir, check_id, text)`（`:704-731`）：把一次检查的**完整输出**写成
    `log_dir/<check_id>.log`，返回相对 `data_root()` 的路径（`relative_to` 失败时退
    `str(p)`）；超 512 KB 截断并追加「其后 N 字节未写入」标记；`OSError` 静默返回 `None`。
    check_id 做字符白名单（`isalnum() or -_`）并截 40 字，避免 id 里带路径分隔符写到别处。
  - `_run_check(check, ws, log_dir=None)`（`:734`）：`file` 分支补 `size` + UTC `mtime`
    （`:755-763`，`p.stat()` 失败就整个 `info` 留空，不留半截字段）；`cmd` 分支
    （`:802-829`）在两条失败路径上也记 `command`，正常路径**先落盘再截尾**
    （`log_path = _evidence_log(...)` 在 `tail` 之前，`:824`），`tail` 取
    `raw_out.strip()[-_EVIDENCE_TAIL:]`（`:826`），有 `log_path` 才写该键（`:827-828`）。
- 为什么先落盘再截尾：反过来的话落下的就是被截过的那份，等于没留证据（与
  `runtime/plugins/tools/tools/bash.py` 的 I-2 溢出落盘同一条纪律）。
- 为什么落盘失败必须返回 `None` 而不是抛：这是证据便利通道，不是判定前提——写不了日志
  不能让一条本来 pass 的检查变成异常。
- **证据根从哪来（关键决定）**：`cmd_eval` 里 `ev_dir = board_path().parent / "evidence" /
  <task>`（`:851`），**从 `board_path()` 派生，不从 `workspace_root()` 派生**。理由写在
  `:848-850` 的注释里：看板跟着 `RSI_HOME` 走（`data_root()` `:188-203` 的教训——v10 把
  「能力在哪」和「数据在哪」分开，结果每个窗口各有一块板），证据必须跟着同一本账走，
  否则 CLI 跑出来的证据和 UI 展示的位置是两个目录。
- 测试：`tests/test_board_c_round.py::EvaluationTest`（`:69`）新增 3 例——
  `test_cmd_evidence_records_command_and_log_file`（`:180`，断言 `command` 在、
  `log_path` 指向的文件存在且内容含输出）、`test_file_evidence_records_size_and_mtime`
  （`:198`，`mtime` 带 `+00:00`）、`test_manual_check_writes_no_evidence_file`
  （`:214`，`manual` 仍 `skip` 且不落 `.log`）。

## I-5 过线自动收口（`scripts/board.py`）

- 现状（改前）：`cmd_eval` 只在 `fail` 时把 `verifying`/`done` 退回 `doing`（`:875-876`），
  `pass` 之后任务仍停在 `verifying`，等人再敲一次 `task-status done`——「证据齐了但状态
  没动」，是看板上最常见的假停顿。
- 改后（`:877-887`）：三个条件**同时**成立才收口——① `verdict == "pass"`；② 当前状态是
  `verifying`（`planning`/`doing` 还在干活，不替人提前宣告完成）；③ `plan` 里没有
  `pending`/`in_progress` 的步骤（证据只覆盖 `checks`，步骤是人的账）。满足则
  `status = "done"` 并写 `evaluation.closed_by = "eval"` / `closed_at`。
- **只留痕，不写 `outcomes`**（`:879` 的注释）：机器写不出「所以呢」——`brief`/`pro` 仍归
  代理，自动收口不许伪造这两句。
- 白名单陷阱（必须一起改，否则白做）：`validate_task` 对 `evaluation` 是**白名单式重建**
  （`:588-596` 逐个键 `_enum`/`_str`），新键不加就在这里被丢掉——表现是「自动收口过一次，
  后来痕迹就没了」。故 `:597-602` 显式放行 `closed_by`/`closed_at`（`_str` 截 40）。
- 测试：同文件新增 4 例——`test_eval_pass_auto_closes_verifying_task`（`:228`，
  收口后 `status=="done"` 且 `outcomes` 仍为空）、`test_done_task_pass_eval_keeps_status_and_no_close_marker`
  （`:260`，已 `done` 的加不了 `closed_by`）、`test_auto_close_marker_survives_next_upsert`
  （`:273`，随后一次 `task-upsert` 不抹掉留痕），另有「有 `in_progress` 步骤时不收口」一例。
- 结果：`python -m unittest discover -s tests -t . -p "test_board_c_round.py"` →
  **27 tests OK（4.20 s）**，原为 20。

## I-1 技能校验闸（`scripts/release.py` + `scripts/vendor/skillkit.py`）

- 计划文档原本写「新增 `scripts/skills_check.py` 约 80 行」。**实施时改判：不新增脚本。**
  依据：`scripts/skill_validate.py:1-52` 已经覆盖全部三件事——`--mode full` 走
  `skillkit.validate_skill`，frontmatter 不可解析、`name` 与目录名不一致
  （`E_DIR_NAME_MISMATCH`，`skillkit.py:195-196`）、description 超预算
  （`E_DESCRIPTION_LONG`，`:200-207`）都报 `E_*`；`--all` 逐个目录跑
  （`skill_validate.py:36-41`）并 `return 0 if ok else 1`。缺的只有「阈值」和「有人调用」。
- 阈值对齐：`skillkit.py:42` `DEFAULT_MAX_DESC_CHARS = 120`（旧代码在 `> 200` 才告警），
  `:200-207` 在 `full` 档记 `E_DESCRIPTION_LONG`、`install` 档降为 `W_DESCRIPTION_LONG`
  （存量技能不能被安装门卡死）。
- 三份副本必须哈希一致（`md5 8269c18fef218bf88b8926c5a6a0de37`，各 13,795 B）：
  `runtime/plugins/assets/skillkit.py`（内核侧真正跑的那份）、`scripts/vendor/skillkit.py`
  （CLI 侧）、安装副本 `<安装根>/scripts/vendor/skillkit.py`。
- 闸门位置：`release.py:108-112`，`main()` 里 `title = ...` 之后、`# 1. commit` 之前插
  `run([sys.executable, "scripts/skill_validate.py", "--all", "--mode", "full"])`。
  **为什么在 commit 之前**：坏技能不该先被提交、打 tag，再在发版中途失败——那时 tag
  已经动了。**为什么走 full 档**：install 档只查结构不查长度预算。
- 实测：`skill_validate.py --all --mode full` 对 `<repo>/skills` → `ok: true`，25 个技能
  0 失败；对安装根 `skills/` → 44 个技能、description 合计 4,291 字符、单条最大 ≤120、
  0 失败。反向验证：临时塞一个 300 字符 description 的技能 → **exit 1**，
  `E_DESCRIPTION_LONG`「description 300 字符，超过预算 120（目录页只留一句摘要）」。

## 200 → 120 的口径对账（一处预算，三个执行点）

- 旧口径：`skillkit.validate_skill` 只在 `len(desc) > 200` 时告警，且 install 档只是 warning。
- 新口径：`DEFAULT_MAX_DESC_CHARS = 120`，与 `runtime/crates/agent-loop/src/skills.rs:22`
  的 `DESC_MAX_CHARS = 120` 是**同一个预算**的两端——Rust 侧在组装提示词时截断（I-0，
  目录页只留一句摘要），Python 侧在发版前拦住「本来就超预算」的源文件。
- 为什么不直接让 Rust 截断就够了：截断只保证提示词不爆，源文件仍会越写越长，且
  `E_ACCEPTANCE_MISSING`（`skillkit.py:229`）这类结构问题截断管不了。
- 三份 `skillkit.py` 是复制关系不是引用关系，改阈值必须三份同改——这是既有债，本轮只保证
  哈希一致，不重构。

## 本轮验证

- `python -m unittest discover -s tests -t . -p "test_board_c_round.py"`：**27 passed**。
- `python -m unittest discover -s tests -t . -p "test_bash_overflow.py"`：**5 passed**。
- `python scripts/skill_validate.py --all --mode full`（repo 与安装根各一次）：均 `ok: true`。
- `python scripts/apply-tool-patches.py --dry-run`（真仓库口径，2026-12-15）：**512 行 / 21 FAIL / 11 DRY / 460 OK**（详见下节）。

## 范围外：既有的 21 条补丁 FAIL（只记录，本轮不修）

`--dry-run`（真仓库口径，2026-12-15）：**512 行 / 21 FAIL / 11 DRY / 460 OK**。这 21 条全部落在
`runtime/crates/host/web-dist/`、`host/src/web/api/misc.rs`、`runtime/plugins/llm_adapter/presets.py`
与 `runtime/Cargo.toml`，与本轮（多智能体编排层 P0–P4 + 群面板前端）的改动无交集：

```
D14-INDEX-HEAD, D16-INDEX-SCRIPTS, D20-INDEX-QHEAD, D8-INSP-ROW-ED, F3-CAP-CSS, F3-MEM-JS,
F3-MEM-TAB, F4-TREND-CSS, G5-OUTCOME-CSS, IMUI3-TOGGLE, MAGPIE-CHECKIN-F9, P1B-A,
Q2-PRESET-ASCII-KEY, T13-GIT-AUTH-HTML, T13-GIT-AUTH-JS, UPD-BANNER-JS, UPD-ZIP-SKIPBUILD,
V14-FE-CSS-WIN-FOLD, k7m-version-bump, P7B, P7K
```

- 20 条是「锚点未命中（源码已漂移）」，`UPD-BANNER-JS` 是「目标文件已存在且内容不同（不覆盖）」：
  逐条比对 HEAD 与工作区（`.scratch/chk22.py` 口径：anchor / patch / marker 三者在两处**都不命中**），
  全是既有漂移。修法只有一个方向：按**当前**源码重新切片取锚点（`PLAN.md:60` 的纪律），
  属于独立的一轮工作，本轮不做。
- 本轮确实改过 `web-dist/` 的 `index.html`、`style.css`、`vendor/app-settings.js`（群面板），
  其中 15 条 FAIL 落在这三个文件上（index.html 6：`D14-INDEX-HEAD`、`D16-INDEX-SCRIPTS`、
  `D20-INDEX-QHEAD`、`F3-MEM-TAB`、`T13-GIT-AUTH-HTML`、`P7B`；style.css：`F3-CAP-CSS`、
  `F4-TREND-CSS`、`G5-OUTCOME-CSS`、`V14-FE-CSS-WIN-FOLD`；app-settings.js：`F3-MEM-JS`、
  `T13-GIT-AUTH-JS`、`P7K`、`IMUI3-TOGGLE`、`MAGPIE-CHECKIN-F9`）。按 HEAD 比对它们**在改动前
  就已不命中** → 不是本轮引入的回归，也不是「已应用型」（patch 不在源码里）。
- `D8-INSP-ROW-ED`（`vendor/app-board.js`）、`Q2-PRESET-ASCII-KEY`（`plugins/llm_adapter/presets.py`）、
  `k7m-version-bump`（`runtime/Cargo.toml`）三条的目标文件本轮 `git status` 干净（未改），
  更直接地说明是既有漂移。
- 上轮（I 轮）记在这里的两条补丁配置（`NW7d` 补 `applied_marker`、`p6-tools-plan-doc-1` 改
  `create_marker`）仍有效，本轮未再动；`I07-UI-TAB` 本轮实测已转 `OK 已应用过（幂等跳过）`
  （旧 19 条清单里的这一条消失）。
- **P4B 五条已退役（2026-12-15，本轮）**：`p4b-chat-snap.json`（`P4B-CHAT-FAIRSHARE-1`）、
  `p4b-texec-sig.json`（`P4B-TEXEC-SIG-1`）、`p4b-sub-sig.json`（`P4B-SUB-SIG-1`）、
  `p4b-sub-payload.json`（`P4B-SUB-PAYLOAD-1`）、`p4b-sub-deadline.json`（`P4B-SUB-DEADLINE-1`）
  已移入 `scripts/patches/retired/*.json.retired`（退役 ≠ 删除，见
  `tests/test_board_f_round.py::test_retired_patches_are_archived_not_deleted`）。
  取证：这五条的 anchor / patch / applied_marker 在现源码**全不命中**，而语义已由新代码兑现——
  - `agent-loop/src/chat.rs:1303` `let budget_snaps: std::collections::HashMap<String, BudgetSnap> = {`、
    `:1336` `BudgetSnap { ms_left, tokens_left: toks, root: budget_root.clone(), parent_left }`
    （旧补丁要改的 `(ms, tokens)` 元组已不存在）
  - `agent-loop/src/subagent.rs:101/109` `pub(super) struct BudgetSnap { … pub parent_left: Option<u64> }`、
    `:197` `clamp_tokens(snap.tokens_left, snap.parent_left)`（旧签名 `run_subagent(…, ms, tokens)`
    已被 `budget_snap: Option<BudgetSnap>` 取代）
  - `agent-loop/src/subagent.rs:201` `payload["budget_root"] = json!(snap.root);`、
    `:211` `if let Some(Some(ms)) = budget_snap.as_ref().map(|s| s.ms_left)`
  - `agent-loop/src/tools_exec.rs:153` `budget_snap: Option<super::subagent::BudgetSnap>,`
  即「意图已兑现、补丁已吸收」：留着等于下次 `apply-tool-patches.py` 试图往回改。
  退役后 dry-run 由 30 FAIL → 25 FAIL（526 行 → 516 行）。
- **四条「已应用但缺 `applied_marker`」本轮补齐（同属意图已兑现，不是源码漂移）**：
  补后 25 FAIL → 21 FAIL、516 行 → 512 行（`dry6.log` → `dry7.log` 实测这四条由 FAIL 转 OK，
  且无新增 FAIL）。四条都是 HEAD 里 patch 本体已在、本轮因锚点/终态文本变化而报 FAIL：
  - `G17-CHAT-MEMORY-CTX-WIRE`：patch 本体早在 `36b3fd5` 已落；本轮把该分支改成
    `persona_pinned()` 形态（`chat.rs:729` `let override_on = cfg.persona_pinned();`、
    `:746` `super::memory_ctx::memory_context(),`、`:749-755` `format!("{}{}{}{}{}", … memory_ctx)`
    无尾逗号），旧 `applied_marker` `"memory_ctx,\n        );"` 不再是终态 → 改写为
    `"super::memory_ctx::memory_context(),"`（现源码命中 1 次）。
  - `P0C-TRIM-TESTS-3`：三个 `fn trim_workset_*` 已在 `agent-loop/src/lib.rs:1322-1389`；
    锚点因上一测试的收尾漂移 → 补 `"applied_marker":
    "fn trim_workset_bounds_tokens_and_keeps_system_head() {"`（实测 1 次）。
  - `P0E-NUMCTX-FIXTURE-1`：`agent-loop/tests/react_mocks.rs:2198-2217` 已有 SYS 钉死段
    （`AGENT_SYSTEM_PROMPT`、`AGENT_SKILLS_APPENDIX` 入 `EnvGuard` + `set_var("AGENT_SYSTEM_PROMPT","SYS")`）；
    锚点是 3 行 `EnvGuard`、因多出两行漂移 → 补 `applied_marker` 取 `react_mocks.rs:2208-2213`
    那段五行 `EnvGuard`（实测 1 次）。
  - `NW2-INSTANCES-RSI-HOME`：意图已在 `host/src/instances.rs:254`
    `.env("RSI_HOME", crate::config::rsi_home());`；anchor 是
    `.env("REACT_INSTANCE_NAME", name)\n        .spawn()`（中间已插行）→
    `blocks/nw2-spawn-absorbed-marker.txt` 原文少了结尾分号
    （`.env("RSI_HOME", crate::config::rsi_home())\n` ≠ 源码 `…rsi_home());`）→ 补上分号（实测 1 次）。

## 已知不一致：仓库与安装副本的字节不同（不是漂移，是「仓库在前」）

运行的是**安装副本**（`<安装根>/scripts/board.py`、`<安装根>/runtime/plugins/tools/tools/bash.py`），
而 I 轮改的是**仓库**。两边现在不同字节，这是有意的：

| 文件 | 仓库 | 安装副本 |
|---|---|---|
| `runtime/plugins/tools/tools/bash.py` | 31,476 B `0ee6b81e53f223cf2ff14be08ce87c77` | 28,087 B `b36a1e9810e77f5a80d25e15fd5479bb` |
| `scripts/board.py` | 81,664 B `3ac0ab291a12309dbfdf752abfba3aff` | 77,449 B `af8d8e8e3cb423915ecc1858b4bebef4` |

下次会话不要把这读成「安装副本被改坏了」：I 轮的新能力要等下一次同步/发版才进安装根。
判断方向只有一个——**仓库是真相源，安装副本是产物**（与 `PLAN.md` §0「rsi-agent 是
runtime 的唯一真相源」一致）。

## 已知不一致：`law-application` 技能同步漂移（需决策，本轮不动）

`tests/test_skill_sync.py:166` 断言所有注册技能与源目录一致，实测报 `E_DRIFT`：

- 源 `D:\ZH\vibe code\skills\tool\law-application`：`files_src 17`
- 目标 `<repo>/skills/law-application`：`files_dest 16`
- `only_in_source: ["outputs/受贿-退休后收受财物-法条适用分析.md"]`

即源目录里多了一份 `outputs/*.md` 产物（技能的运行输出混进了技能目录）。两条路，需人定：
① 删源目录的 `outputs/` 后重新 `sync_skills.py`；② 把 `outputs` 加进
`sync_skills.py:53` 的 `DEPLOY_EXCLUDE`（现为 `{".gitignore","LICENSE","README.md","docs"}`）。
本轮不动，因为两种改法都改变技能分发语义，不是「顺手修」的事。
