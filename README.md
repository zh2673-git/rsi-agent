# rsi-agent

**内核 + 产品**两层形态：内核是 [agent-kernel](https://github.com/zh2673-git/agent-kernel)（外部 git 依赖，锁 tag）；
产品就是本仓（运行时源码 + 调度台 + 技能 + 技能生产线 + 评测/证据 + 晋升策略）。

## 宣传片

[![《它生产的是可靠性》宣传片](docs/media/rsi-agent-poster.jpg)](https://zh2673-git.github.io/rsi-agent/showcase.html)

《它生产的是可靠性》——2 分 02 秒，21 镜，**亮调纸感**（米白纸面 + 墨蓝结构 + 青×琥珀强调），
主讲人是你的卡通形象（右下角悬浮小头像，全程在场不遮挡画面），
**旁白是真人声音克隆**（Qwen3-TTS 零样本，非合成音库）；
画面 17 镜代码逐镜绘制，4 镜插入**真实素材**（真实机房照片、仓库真实源码、真实测试与渲染日志）。
讲一条十阶段的技能生产线：进场 → 回放 → 裁决 → 写 → 验 → 评 → 跑 → 复验 → 复盘 → 晋升。
[▶ 在线观看](https://zh2673-git.github.io/rsi-agent/showcase.html) · [MP4](docs/media/rsi-agent.mp4)

## 内核 + 产品

| 层 | 项目 | 职责 | 边界规则 |
|---|---|---|---|
| **内核** | [agent-kernel](https://github.com/zh2673-git/agent-kernel) | 通用插件宿主机：生命周期、manifest、依赖解析、能力门控、热替换、域（InProcess/Process/WASM）、可选事件总线 | 内核不认识产品概念（任务/回执/看板/交接）；产品不改内核内部，需要通用能力才去内核仓改、打 tag 后改依赖版本 |
| **产品** | **rsi-agent**（本仓） | `runtime/crates/host`（调度台/dispatch/agents/看板 API/Web/heal/assemble）+ `runtime/crates/agent-loop`（ReAct 循环/queue/chat/turn/trace/工具）+ `runtime/plugins` + `skills/` + `scripts/` + `ledger/` | `runtime/` 是唯一真源，修复直接改源码；`agent-loop` 是产品内部 crate，不是独立层 |
| 参考来源 | [react-agent](https://github.com/zh2673-git/react-agent) | 历史来源，只读参考 / 选择性拿 | **donor**，不是一层，不承担回灌义务 |

```text
用户 / Web
   ↓
rsi-agent 产品（host 调度台 + agent-loop 执行引擎 + plugins + skills/scripts/ledger）
   ↓ 插件契约（kernel.proto / HostApi）
agent-kernel 内核（通用插件宿主机：空间 / 时间 / 规则）
```

**四条规则**：

1. 内核只做通用插件宿主机；协调机制（回执、交接状态机、回合心跳）依赖产品概念，全部留在产品层。
2. 开发直接改 `runtime/` 源码；`scripts/patches/` 从「开发主通道」降级为发行树热修 / 历史归档，不再新增补丁 json 来改运行时。
3. `react-agent` 是 donor：只读参考或选择性拿，不再走「回灌上游」流程。
4. 内核事件总线是可选通道，当前不启用（不 `run()` 时 `emit` 按 K505 拒绝，Process/WASM guest 也无 emit 通道）；以后要用，按「用事件替换某处轮询」的具体目标单独接。

**内核升级流程**：在 agent-kernel 仓改 → 跑其 conformance → 打 tag → 改本仓 `runtime/Cargo.toml` 的依赖 tag（并同步 `runtime/kernel/` 的 bindings/schema）→ 跑本仓 `cargo test`。

## 双模式（0.3.0+）

`agent.mode` 二选一，按任务特点切换（**保存即下轮对话生效**，无需重启）：

| 模式 | 行为 | 适用 |
|---|---|---|
| `dispatch`（默认） | 调度台（Dispatch Chief）+ 任务 agent：主窗只派活/验收，工具与 bash 收窄；任务窗全工具干活；看板/交接/回执生效 | 多任务并行、长任务、需要看板跟踪 |
| `solo` | 单 agent 直接干活：完整工具集（`read_file/write_file/edit_file/list_dir/grep/symbols_search/bash/web_search/web_read/todo/task/ask_user/call_agent/load_skill/load_tools/run_tests`），无 `dispatch_agent`、无 bash 前缀白名单、走内置默认提示词；隐藏左栏「在办」 | 单件任务、快速问答、想少一层调度延迟 |

切换方式：
- 设置 → Agent → **工作模式** 下拉（推荐；`PUT /api/config {"agent":{"mode":"solo"}}` 等价）。
- 或直接改 `config.json`：`"agent": {"mode": "solo"}`，重启 host 生效。

切换时 host 会把预设写进 `prompt` / `tools_allow` / `bash_allow`（solo 会清掉 `prompt` 与 `bash_allow`）；显式 `mode` 存在时以预设为准。子实例（任务 agent）的 config 由 `copy_config_without_persona` 摘掉 `mode` 与收窄清单，始终全工具干活，不会继承调度台人格。若要手写自定义白名单，请去掉 `mode` 键（host 按 `prompt` / `tools_allow` 特征自动推断）。

## 文档

| 文档 | 内容 |
|---|---|
| [program.md](program.md) | 开发契约（生产模式），决策记录 |
| [docs/00-项目简介与架构图.md](docs/00-项目简介与架构图.md) | 理念、三层关系、RSI 闭环、评估三角色、分层矩阵 |
| [docs/01-项目方案.md](docs/01-项目方案.md) | 本质定义、时空契约、第0级映射、愿景 |
| [docs/02-架构设计.md](docs/02-架构设计.md) | 三层关系、被否决方案、目录与技术选型 |
| [docs/03-模块设计.md](docs/03-模块设计.md) | 生产线、校验、评测、账本、晋升、预置技能包 |
| [docs/04-技能生产线四层设计.md](docs/04-技能生产线四层设计.md) | 契约/案例/状态机/晋升的详细设计 |
| [docs/05-评测与记忆四层设计.md](docs/05-评测与记忆四层设计.md) | run_evals、判分、账本、复盘、记忆边界 |
| [docs/06-重构与技能优化清单.md](docs/06-重构与技能优化清单.md) | agent-kernel / react-agent / 两个 skill 的改法 |
| [docs/07-实施路线与验收.md](docs/07-实施路线与验收.md) | Phase 0-4、交付物、P/Q/I、风险 |

## 目录规划

```text
rsi-agent/
├── program.md
├── README.md
├── run.cmd                # 一键启动（默认 Web）
├── SYSTEM.md              # 工作区系统提示词（WORKSPACE_ROOT/SYSTEM.md）
├── config.example.json    # 配置样例（无密钥）
├── config.magpie.json     # 可选：magpie 免费模型上游档（retry_attempts=1）
├── docs/
├── specs/                 # 规格与任务记录
├── policies/              # skill-contract / eval-case / ledger schema + lifecycle + promotion
├── config/                # rsi.toml、skills.lock.json
├── skills/                # 内置技能（origin: preset，即 SKILLS_DIR）
│   ├── rsi-steward/       # 十阶段生产线编排
│   ├── skill-eval/        # 案例 / rubric / 基线
│   ├── creat-skill/       # vendored：技能编译器
│   ├── project-dev/       # vendored：项目方法论编排
│   ├── repo-explorer/     # project-dev 依赖
│   ├── tdd/               # project-dev 依赖（含 run_tests 工具）
│   └── media-gen/         # 生图 / 生视频（image_gen、video_submit）
├── ledger/                # 工作账本（运行时生成，不进 git；evidence/proposals/reports/review 同）
├── scripts/               # skill_validate / run_evals / ledger / skill_state / conformance_gate /
│                          # import_skill / skill_ab / usage_report / dashboard / rsi_routine / health_report
└── runtime/               # 产品运行时源码（唯一真源：host + agent-loop + plugins + kernel 绑定）
    ├── crates/            # host + agent-loop（Rust）
    ├── plugins/           # memory / llm-adapter / tools / assets
    ├── kernel/            # agent-kernel guest bindings（Python/TS）+ schema/kernel.proto
    ├── Cargo.toml
    └── Cargo.lock
```

## 技能总仓库（全部技能的唯一事实源）

本仓 `skills/` 只是**内置子集**（`origin: preset`，随发行装载即启用），且**只有 7 个**（`rsi-steward`
`skill-eval` `creat-skill` `project-dev` `repo-explorer` `tdd` `media-gen`）。第 8 个内置技能
`web-research` 走 `runtime/plugins/assets/skills/`，不在这棵树下。全部技能——内置 8 个 + 用户 42 个——
的单一事实源是独立仓库 **[zh2673-git/skills](https://github.com/zh2673-git/skills)**，
`rsi-agent/skills/` 由它单向同步而来（`scripts/sync_skills.py --check` 报漂移即红）。

用户技能（`origin: user`）**不随本仓分发**，按需安装：

```bash
git clone https://github.com/zh2673-git/skills.git
cd skills

python install.py --all              # 一次装全部 50 个
python install.py git-ops rsi-board  # 只装某几个
python install.py --check            # 看装了哪些 / 有没有落后
python install.py --reindex          # 装完后重建 registry.json
```

安装目标目录解析顺序：`--to <dir>` → 环境变量 `SKILLS_DIR` → 本仓默认位置。技能目录就是 `SKILLS_DIR`
下的一级子目录，所以「安装」= 复制目录，没有别的约定。

> 建议把用户技能装到 `SKILLS_DIR` **之外**的目录：安装包的卸载流程会 `RMDir /r "$INSTDIR\skills"`，
> 装在里面的用户件会一起被删。

## 安装方式总览（先读这里）

rsi-agent 可**源码运行**（需 Rust 工具链），也可**下载安装包直接运行**（免一切：无需 Rust / Python / Node）。四种上手方式，前置条件依次递增：

| 方式 | 适合谁 | 前置依赖 | 说明 |
|---|---|---|---|
| **0. 一键安装包（最省事）** | 只想双击装好 | **无**（不装 Python/Node/Rust，也不改系统 PATH） | Releases 下载 `rsi-agent-<版本>-setup.exe` → 双击 → 装到 `%LOCALAPPDATA%\Programs\rsi-agent`（免管理员）→ 启动。便携 Python 3.11 + Node 22 全在包内。详见下方「方式 0」。 |
| A. Web 端（推荐起步） | 想改代码/开发 | Rust stable + Node.js 22.6+ + Python 3.10+ + npm，首次联网 | 克隆仓库 → 配 `config.json`（可选）→ 双击 `run.cmd`，自动开 `http://127.0.0.1:8710`。详见下方「快速开始」。 |
| B. 桌面壳 exe | 想要托盘/无黑窗体验 | 同 A 全套工具链 + 整个仓库（exe 不是独立包） | 桌面壳只是薄壳，自身不含 host；它调用 `run.cmd` 拉起服务，仍需仓库与工具链。Release 附带的 exe 仅省去你自己编译壳这一步。详见「桌面壳」。 |
| C. 交给 agent 自动装 | 想一句话装好 | 能运行本仓库 agent 的环境 | `run.cmd` 已自动化依赖检查、npm/pip 安装、网关拉起与浏览器打开；Web UI 里可完成全部模型配置。真正的"全自动 bootstrap"目前不是一键功能，需按 A/B 准备一次环境。 |
| D. 下载 zip 包 | 不想装 Rust | Python 3.10+ + Node.js 22.6+ + npm（**不需要 Rust/cargo**） | Releases 下载 `rsi-agent-<版本>-win.zip` → 解压 → 双击 `run.cmd`。host 与 `sandbox-run.exe` 已编译好；首次仍需联网装 pip/npm 依赖。详见下方「方式 D」。 |

> 重要：A/B/D **首次运行都要联网**（cargo 拉 git 依赖、`npm install`、`pip install grpcio httpx`）。方式 0 装完即可离线启动，联网只在用模型时才有必要。

### 方式 0. 一键安装包（免 Python / Node / Rust）

从 Releases 下载 `rsi-agent-<版本>-setup.exe`（约 65MB），双击安装。**用户机器上不需要任何运行时**：

- 安装位置 `%LOCALAPPDATA%\Programs\rsi-agent`，per-user，不弹 UAC、不写系统 PATH、不写系统注册表（只有 HKCU 的卸载项与安装目录）。
- 包内自带便携 CPython 3.11（含 grpcio/protobuf/httpx）与 Node 22（单 exe），`run.cmd` 只把它们前置到**本进程** PATH，用完即弃。
- 装完桌面/开始菜单有快捷方式，双击即启动；卸载走「应用和功能」，只删生成的目录树，`config.json` / `.rsi` / `ledger` / `outputs` 这些用户数据保留。

更新也是双击级的：Web UI 顶部出现「新版本 vX 可用」时点「立即更新」，host 会自动下载新包、校验 sha256、换血重启（见下节）。

### 方式 D. 下载 zip 包（免 Rust 工具链）

从 Releases 下载 `rsi-agent-<版本>-win.zip`，解压到任意目录，双击 `run.cmd`。**不需要 Rust / cargo**，因为 host 与 `sandbox-run.exe` 已随包编译好。

zip 版前置：

| 依赖 | 要求 | 用途 |
|---|---|---|
| Python | 3.10+，在 PATH 里（`python` 或 `python3`） | 插件层、技能、内核 Python 绑定、`update_check.py` |
| pip 包 | `grpcio`、`httpx` | gRPC 通信与 HTTP 工具（`run.cmd` 首次自动安装） |
| Node.js | ≥ 22.6，在 PATH 里 | `memory` 插件（`memory_plugin.ts`）与 TypeScript 内核绑定；缺失会直接启动失败 |
| npm | 随 Node 安装 | 首次在 `runtime/kernel/bindings/typescript` 装依赖 |

即：**Python + Node 两套运行时必须在机器上**，其余（Rust 工具链、cargo、编译产物）由 zip 提供。首次运行仍需联网装 pip/npm 依赖。

> 不想在机器上装 Python/Node？两条路：①直接用**方式 0** 的 `setup.exe`；②仍用 zip，但额外下载 `runtime-env.zip` 解包成解压目录下的 `runtime-env/`，`run.cmd` 发现它就会前置到本进程 PATH，等同方式 0 的免依赖效果。

zip 用户自带更新：Web UI 顶部出现「新版本 vX 可用」横幅时点「立即更新」，会自动下载、校验 sha256、替换文件并从新 exe 重启（替换的是 host 与 `sandbox-run.exe`，其余文件直接落位）。

### 更新是怎么发的（两个包，不能混）

| 产物 | 体积 | 什么时候下发 | 谁解包 |
|---|---|---|---|
| `rsi-agent-<ver>-win.zip` | ~8MB | 每次发版都有 | `update_check.py download`（运行中，除 exe 外直接覆盖） |
| `runtime-env.zip` + `runtime-env.json` | ~53MB | **只有**运行时指纹（`files.sha256`）变了才发 | `run.cmd` 下次启动时，用 `scripts/apply-env-update.ps1` 解包 |
| `rsi-agent-<ver>-setup.exe` | ~65MB | 给新用户装 | 用户双击 |

运行时包必须在「没有任何 python/node 在跑」的时刻解包，因为替换 `python.exe` / `node.exe` 时它们不能是运行中的镜像——所以更新流程是：host 发现运行时指纹变了 → 只把 zip 落到 `.rsi/update-staging/` → 用户下次双击启动时 `run.cmd` 先解包、再前置 PATH、再启动 host。app 更新不重下运行时。

## 快速开始（独立运行）

本仓库已内嵌运行时快照（`runtime/`），单独克隆即可启动 agent，无需本地 react-agent / agent-kernel 检出。

前置依赖（源码版）：Rust stable、Node.js 22.6+、Python 3.10+、npm。**zip 版不需要 Rust/cargo**，只要 Node.js 22.6+、Python 3.10+、npm（见上方「方式 D」）。
首次构建需要联网：cargo 拉取 agent-kernel 的 git 依赖，`run.cmd` 自动在 `runtime/kernel/bindings/typescript` 执行 `npm install`，并自动安装 Python 依赖 `grpcio httpx`。

```powershell
# 1) 配置（可选；不配置时默认 mock provider）
Copy-Item config.example.json config.json
# 编辑 config.json 填 provider / model / base_url / api_key

# 2) 一键启动 Web 端（双击 run.cmd 亦可；4 秒后自动打开浏览器）
.\run.cmd
# → http://127.0.0.1:8710（端口可用 WEB_ADDR 覆盖）

# 若 config.json 的 base_url 指向本机 magpie（127.0.0.1:3425）：
# run.cmd 检测到网关未运行会自动拉起 magpie serve（最小化窗口），无需手动执行。

# REPL
set REACT_FRONTEND=repl; .\run.cmd

# 单轮
.\run.cmd "你好"
```

启动后在网页里完成全部配置（无需改文件）：

1. 右上角 **⚙ 设置 → LLM**：`provider` 选 `openai 兼容`，「站点」选 **magpie 本地网关（免费额度）** → base_url / 令牌自动预填 → 点 **保存**（热生效，零重启）。
2. 若网关未运行，LLM 卡片里会出现 **一键启动**（等同 `magpie serve`），点一下即可。
3. 点 **拉取模型** 列表里选模型（如 `workbuddy/glm-5.3-flash`），再 **保存**。
4. 积分：LLM 卡片下方按账户显示 WorkBuddy / Trae CN 各窗口剩余额度与重置日期。
5. 同一页可切换「工具 / 技能 / Agent」标签配置白名单、技能与运行参数，保存即热生效。

`run.cmd` 会设置 `SKILLS_DIR` / `WORKSPACE_ROOT` / `RSI_LEDGER_DIR` / `AGENT_KERNEL_REPO` / `PLUGINS_DIR` / `CONFIG_FILE`，并把 `WORKSPACE_ROOT` 锚定到本仓库根目录（技能目录因此可被 agent 自扩展写入）。

**也可以不用脚本，直接像 react-agent 那样裸跑**（host 启动时检测到内嵌布局会自动补齐上面 6 个锚点，显式 env 仍最优先）：

```powershell
cd runtime
$env:REACT_FRONTEND="web"; cargo run -p react-agent-host   # → http://127.0.0.1:8710
```

裸跑与 `run.cmd` 的差别只在便利性：`run.cmd` 额外做依赖检查、自动拉起 magpie 网关、自动开浏览器。

## 桌面壳（可选，Windows）

`desktop/` 是一个 Tauri 薄壳，把 Web UI 装进原生窗口：赛博启动页、系统托盘、关闭按钮最小化到托盘（右键托盘「完全退出」才真正退出）、退出无黑窗闪烁。**它不含 host 本身**——启动时若 `127.0.0.1:8710` 没有服务，壳会静默执行 `cmd /C run.cmd` 拉起（因此仍需上一节的全套工具链与仓库）。

构建与运行：

```powershell
# 1) 编译桌面壳（需要 Rust stable + WebView2；产物被 .gitignore 忽略，不入库）
cargo build --manifest-path desktop/Cargo.toml

# 2) 运行（任选其一）
#   a. 直接跑 exe：
.\desktop\target\debug\rsi-agent-desktop.exe
#   b. 静默启动器（pythonw 调起，无控制台；exe 缺失时会自动 cargo build）：
pythonw desktop\start-desktop-silent.pyw
```

行为说明：

- 首次启动会先显示至少 2 秒赛博启动页，再切到 Web UI；host 已在运行时也一样。
- 点窗口 X 是**隐藏到托盘**，不是退出；要彻底退出请右键托盘图标 →「完全退出」。
- Release 页的 `rsi-agent-desktop.exe` 是**预编译的壳**，放到本仓库 `desktop/target/debug/` 下即可用；单独拿走它无法运行。
- 需要 WebView2 Runtime（Win11 自带；Win10 可能需另装）。

脚本工具（校验 / 评测 / 账本）不依赖 host，可直接运行：

```powershell
python scripts/skill_validate.py --all --mode full
python scripts/run_evals.py --skill rsi-steward --set-baseline
python scripts/skill_ab.py --skill rsi-steward --a 0.1.0 --b 0.2.0
python scripts/ledger.py query --skill rsi-steward --keyword 周报
python scripts/skill_state.py show --name rsi-steward
python scripts/usage_report.py                     # 使用率 + 退役候选（--apply --yes 执行）
python scripts/rsi_routine.py scan --auto-propose  # 外部信号 → 复盘提案
python scripts/rsi_routine.py queue
python scripts/health_report.py                    # 月度健康报告
python scripts/dashboard.py                        # dashboard/index.html
```

自测：

```powershell
python -m unittest discover -s tests -v
```

## 运行时与内核边界

`runtime/` 是**产品自有源码**（唯一真源，自 v0.1.26 起）：`crates/agent-loop`、`crates/host`（含 web-dist）、`plugins`（memory / llm-adapter / tools / assets）、`kernel/`（guest bindings + `schema/kernel.proto`）。修复直接改这里，不再走「改补丁 json → 回灌上游」。

- 内核 [agent-kernel](https://github.com/zh2673-git/agent-kernel) 是 `runtime/Cargo.toml` 的 git 依赖（锁 tag `v0.1.9`）；升级只改依赖 tag 并同步 `runtime/kernel/` 的 bindings/schema，不改内核源码。
- `react-agent` 是历史来源（donor），只读参考 / 选择性拿，不承担回灌义务；`scripts/sync_runtime.py` 默认只报告差异（pull-only），不会覆盖本仓源码。
- `scripts/patches/` 保留为历史追溯与发行树热修（`apply-tool-patches.py`），不再作为开发主通道；新增修复直接进 `runtime/` 源码。
- 插件装配支持加载期自发现：`runtime/plugins/<dir>/plugin.json` 可 `disabled` 启停、同 `id` 覆盖字段、新 `id` 追加（`order` 排序），加插件不用改 `assemble.rs`。
- `runtime/plugins/tools/tools/files.py` 的 `_CORE_BLOCKLIST` 仍含 `runtime`（运行中的 agent 不能自改运行体）；开发者在仓里直接改源码不受此限。

随仓布局适配（保留在源码里，升级内核 bindings 时注意）：

1. `runtime/plugins/memory/guest_sdk.ts` 导入路径指向 `../../kernel/bindings/typescript/src/index.ts`；
2. `runtime/crates/host/src/config.rs` 的 `apply_rsi_layout_defaults()`：检测内嵌布局时补齐 `AGENT_KERNEL_REPO` / `PLUGINS_DIR` / `SKILLS_DIR` / `WORKSPACE_ROOT` / `CONFIG_FILE` / `RSI_LEDGER_DIR`；
3. `runtime/plugins/tools/tools/bash.py` 的 `_shell_cwd()` 剥 `\\?\` 前缀（Windows `cmd.exe` 拒绝 UNC 形态会静默改在 `C:\Windows` 执行）；
4. `runtime/plugins/tools/tools/files.py` + `host/src/config.rs` 的核心写保护前缀闸（`tools.allow_core_write`，缺省全禁，config.json / plugins/memory / .git 永不豁免）。

## 可选：magpie 免费模型上游

> [magpie](https://github.com/yetone/magpie) 是"路由层"，**不是免费模型来源**；免费额度来自 magpie 里配置的 provider（API key 型）。接入后获得多源故障转移，长评测不再被单供应商 429 打断。
>
> 这是**可选增强**：不进 `runtime/` 依赖链，不内嵌二进制，默认 mock/直连仍可独立运行。

账户边界（R6 硬门）：

```text
账户 A（magpie-run，标准用户，计划任务常驻）
  magpie serve                                 # 只有网关，不暴露 /api；默认就在 127.0.0.1:3425
  %USERPROFILE%\.config\magpie\providers.json  # 免费额度 key

账户 B（日常账户，rsi-agent）
  run.cmd → LLM_BASE_URL=http://127.0.0.1:3425/v1
  读不到 A 的 profile，只能经回环 HTTP 消费
```

接入三步：

```powershell
# 1) 账户 A：创建本地用户、安装 magpie、配置免费额度 provider，然后常驻 serve
schtasks /create /tn "magpie-gateway" /tr "<magpie>\magpie.exe serve" /ru magpie-run /sc onstart /rl limited

# 2) 账户 B：确认 Phase 0 硬门（端点 / 只回环 / 管理面不可达 / 密钥隔离）
python scripts/magpie_check.py --magpie-user magpie-run --skip-smoke

# 3) 账户 B：复制 magpie 档，把模型 id 换成 /v1/models 里的真实 id，再启动
Copy-Item config.magpie.json config.json
.\run.cmd "你好"
```

全量冒烟（chat / stream / tool_calls / usage / abort），网关不可达时返回 blocked（退出码 2）：

```powershell
python scripts/magpie_check.py
```

必须遵守：

- 只用 `magpie serve`，**不要用 `magpie web`**——`web` 会把管理面 `/api/*` 暴露给本机任何进程，agent 有 bash 时可反写 magpie 配置。
- 不要启用 LAN / `0.0.0.0`；回环即边界（回环下 token 任意值都收，`api_key` 只是占位）。
- 不要接"内置订阅"——magpie 已把订阅类内置退役（触供应商条款），这类只能走社区插件。
- `retry_attempts` 用 1：故障转移交给 magpie，避免重试叠加造成重复计费。

### 额度来源：CodeBuddy / Trae / opencode

三个来源在 magpie 里的形态不同，provider id 与模型 id（`provider/model`）在 `magpie models` 里查实：

| 来源 | provider id | 谁提供 | 说明 |
| --- | --- | --- | --- |
| opencode Zen | `opencode-zen` | magpie 内置 relay（`NoKey`） | 免费模型（`-free`、`big-pickle`）免密钥；也可用社区插件 `opencode-zen-free` |
| Trae CN | `trae-cn` | 社区插件 `@magpie-community/opencode-trae-auth`（无内置、无 mover） | 每日签到 100 credits；9074/9095 当日即终局，不重试 |
| CodeBuddy 套餐 | `workbuddy` / `workbuddy-ai` | 社区插件 `@magpie-community/opencode-workbuddy-auth` | 国内 codebuddy.cn（WorkBuddy 国内版 = CodeBuddy 套餐）、国际 codebuddy.ai |

账户 A（`magpie-run`）里安装与登录：

```powershell
magpie provider add opencode-zen                              # 免密钥，无需登录
magpie plugin add workbuddy                                   # 或全名 @magpie-community/opencode-workbuddy-auth
magpie plugin login workbuddy                                 # 浏览器登 codebuddy.cn / workbuddy.cn
magpie plugin add @magpie-community/opencode-trae-auth         # Trae 不在 market 清单里，必须给全名
magpie plugin login trae-cn                                   # 用本机 Trae CN 客户端的 device id 签到
magpie plugin list
magpie models
```

坑：WorkBuddy/CodeBuddy 本机登录态在 `%LOCALAPPDATA%\CodeBuddyExtension\Data\Public\auth\workbuddy-desktop.info`，若 `accessToken` 是 `$wbEncrypted` 对象（凭据保护开启），magpie 读不了（`wbString` 只认纯字符串），必须用 `magpie plugin login` 自己登一次。

本机实测（2026-11-02）：三条免费链路全部跑通，登录态就绪：

- **Trae CN**：装插件后 `magpie plugin login trae-cn` 走本机客户端本地授权，自动完成（账户 行知日记，每日签到 100 积分，`magpie quota` 可查）。模型 `trae-cn/glm-5.3-flash` 等 90 个，`tool_calls` 正常。
- **WorkBuddy（CodeBuddy 套餐）**：桌面凭据 5.6+ 加密读不了，必须浏览器登录。CLI 交互式选项需保持 stdin 打开（管道 `echo 1 |` 会 EOF 退出）。登录后 `workbuddy/glm-5.3-flash` 等 16 个模型可用（账户 zh2673，免费档 500 订阅积分 + 5000 附加积分，11-30 重置）。
- **插件宿主 Bun**：插件运行依赖 Bun 1.4.2，GitHub 直连失败时 magpie 不会自动走镜像——预下载 `registry.npmmirror.com/-/binary/bun/bun-v1.4.2/bun-windows-x64-baseline.zip`（sha256 校验清单见 magpie 源码 `internal/plugin/bun.go`），解压出 `bun.exe` 放到 `~\.cache\magpie\bun\1.4.2\magpie-bun.exe` 即可（名字必须带 `magpie-` 前缀）。
- 未登录可选：`workbuddy-ai`（国际版）、`trae-global`

### Web 界面里的 magpie（自带前端集成，无需独立控制台）

rsi-agent 自带 web 前端（`REACT_FRONTEND=web`，默认 `http://127.0.0.1:8710`）已直接集成 magpie：

- **站点预设**：⚙ 设置 → LLM → 「站点」下拉选 **magpie 本地网关（免费额度）**，base_url / api_key（任意令牌）自动预填，保存即热生效；「拉取模型」列出全部 84 个模型，model 下拉直接切换。
- **本地网关卡片**：base_url 为本机回环时出现——状态灯（`运行中 · N 个模型` / `未运行`）+ **一键启动**（幂等 spawn `magpie serve`，日志落 config 同目录 `.magpie-serve.log`，找不到 magpie.exe 时提示设 `MAGPIE_EXE` 或装到 `%USERPROFILE%\.local\bin`）。
- **积分行**：按账户显示各窗口剩余百分比 + display 额度 + 重置日（WorkBuddy zh2673 / Trae CN 行知日记）。积分按账户计不按模型计——同账户所有模型共享积分池。

实现：站点清单在 [presets.py](runtime/plugins/llm_adapter/presets.py)；网关端点 `GET /api/upstream/status`（探活 + `/v1/magpie/quotas`、`/v1/magpie/usage?period=30d`）与 `POST /api/upstream/start`（幂等）由 llm-adapter `upstream.status` op + host 转发提供，仅放行回环 base_url。

安全边界：前端只读网关三个端点（`/v1/models`、`/v1/magpie/quotas`、`/v1/magpie/usage`），不碰 magpie 管理面 `/api/*`；启动端点只对 127.0.0.1/localhost 的 base_url 生效。WorkBuddy「Extra credits」窗口的 `remaining` 是 magpie 按插件上报的 amount/limit 折算的（读数 0），以窗口里的 display 文本和账户后台为准。

评测溯源（R1）：`scripts/run_evals.py` 从产物每行的 `llm.model` 收集回答模型；同一轮出现多个模型即判定漂移，`ok=false` 且 `--set-baseline` 拒绝写基线（`E_LLM_DRIFT`）。建议以 `assert`/`test` 断言类案例为主裁判，LLM judge 只做主观补充并固定单一模型。

策略钩子默认关闭；需要时显式开启：

```powershell
$env:RSI_CONTRACT_FIRST = "1"        # 首个工具调用前先写验收清单
$env:RSI_VERIFY_BEFORE_FINAL = "1"   # 最终答复前逐条核对
```

## 当前状态

- [x] 生产模式契约（关键决策已确认）
- [x] 架构与模块方案
- [x] Phase 1：react-agent 三个 Rust 接缝（HostSpec / skills.validate+state / LoopPolicy）
- [x] Phase 2：预置技能 + 校验/评测/账本/状态机 + schema/阈值闭环
- [x] Phase 3：A/B 对比、使用率/退役、静态看板（`dashboard/index.html`）
- [x] Phase 4：外部信号驱动的例行复盘、提案审批队列、月度健康报告、技能库配额告警（只告警不自动删）
- [x] 独立运行：内嵌 `runtime/` 快照（react-agent v0.1.22 + agent-kernel v0.1.8 bindings/schema）+ `run.cmd`
- [x] magpie 可选上游：Phase 0 门脚本（端点/回环/管理面/隔离）、评测溯源（`llm` 段 + 漂移拒基线）、`retry_attempts=1` 档（本机已用 Kilo 免密钥免费模型跑通端到端；独立账户隔离待人工）

生成的看板是 [dashboard/index.html](dashboard/index.html)，每次运行 `python scripts/dashboard.py` 覆盖更新。

