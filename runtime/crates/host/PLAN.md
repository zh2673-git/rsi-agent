# host · PLAN

> 组合根模块。本文是**方案与演进轨迹**的唯一落点（不新增 docs/ 编号文档），
> 结论随代码走：改 host 前先读这里，改完把「为什么」补进来。

## 1. 定位与边界

host 是**组合根**，不是 guest 能力：

- 装配内核（`assemble.rs`）→ 挂 5 个插件（4 guest + `agent-loop` InProcess）→ 起前端。
- 前端是**入口组件**：网关要调 `agent.chat` + `session.trace`，而 guest 不可互调（内核物理约束）
  → 前端切换必伴随重启（`web/mod.rs` 模块注释自证）。
- HTTP 出口集中在本模块：`web/api/{board,config,git_auth,misc,profile,publish,routegroups,skills}.rs`，
  路由表在 `web/mod.rs` 的 `match (method, route)` 一处。

**分层纪律（不要再讨论）**：kernel 插件层保持 5 个不动（gRPC `127.0.0.1:0`、`api_version` 必须 `0.1`、
`Semantics::Serial`）。技能 / MCP / 环境是**数据**，不是插件代码——塞进 kernel 插件体系会把
「热生效」变成「冷生效」。

## 2. 现状（v0.2.0）

| 文件 | 行数 | 备注 |
|---|---|---|
| `web/api/routegroups.rs` | 3096 | 最大；每个 handler 调 Magpie CLI（机器可读出口只有 CLI） |
| `board.rs` | 1151 | 看板 + 灵感 |
| `misc.rs` | 897 | 上游账号 / 自更新 / 实例 |
| `web/mod.rs` | 781 | 路由表 + 静态文件白名单 |
| `config.rs` | 751 | config.json ↔ env 映射（`ALLOW_CORE_WRITE` 等） |
| `assemble.rs` | 431 | 插件装配 |
| `skills.rs` | 554 | 技能 CRUD + **总仓库安装通道**（0.2.0；自身零网络代码，转发 python 子进程） |
| `heal.rs` | 152 | 自愈 |
| `web/api/mod.rs` | 142 | re-export + 附件校验 |

结构性事实：

- **`runtime/` 整树在 agent 写闸的 `_CORE_BLOCKLIST` 里**（`files.py`，第一项就是 `runtime`）→
  改 host 源码/前端**只能**走 `scripts/apply-tool-patches.py`（幂等、可预演、可回滚），
  或由用户显式授权 `tools.allow_core_write` 前缀。**agent 直写 = `CORE_PROTECTED`。**
- 静态前端 `web-dist/` 是运行时 serve 的白名单文件（`index.html` / `style.css` / `app.js`
  + `vendor/<rel>` 段级校验），**改前端不需要重编 Rust**，重启/刷新即生效。
- `web/api/mod.rs` L30-31 有硬约束：`routegroups` 的 re-export **不能**按字母序插到
  `publish`/`skills` 之间，否则补丁 `I07-REEXPORT` 永久 FAIL。同理 0.2.0 的两个新导出
  另起一行（`pub(super) use skills::{get_skills_catalog, post_skill_install};`），
  不合并进既有 skills 行。
- **路由顺序是行为**：`match (method, route)` 首个命中即生效，`GET /api/skills/catalog`
  必须排在泛化的 `GET /api/skills/<name>` **之前**，否则 `catalog` 被当成技能名读成 404。
  `tests/test_skill_install_channel.py::RouteOrderTest` 按 index 守这条。

## 3. 迭代轨迹

### H 轮（T-20261202-08 / T-20261202-04）
水印第八版 + 桌面壳启动页 + 四条 UI 反馈。此轮的教训已进 `.rsi/profile.json`：
**「div 收支平衡」不能作为结构正确的判据**。

### H2 轮（本条，2026-12-03）· 页签契约修复

**症状**：用户报「记忆和 agent 模块都是一样的，没什么其他内容」。

**真因**（`html.parser` 逐行喂入记录祖先链，实测；不是猜）：

| 位置 | 事实 |
|---|---|
| `#tab-publish` | 从 L306 一直开到 L357 —— L319 的 `</div>` 关的是它内部 `.row`，不是面板本身 |
| 第二份 `#tab-memory` | 祖先链 `[aside#drawer, div.body, div#tab-publish]` → **嵌在 hidden 的 publish 里，永不显示** |
| agent 的 14 个输入框 | 物理上也在 `#tab-publish` 子树里，且**全文档没有 `#tab-agent` 容器** |
| `#board-win` | 整块重复两份（第二份关闭按钮是纯文本 `✕` 而非 svg） |

**为什么测试没抓到**：全文档 div 收支平衡 = 0。配对没错，错的是**兄弟关系**与 **id 唯一性**。
`X3-SKILLS-CLOSE` 修好过一次同类问题（skills 未闭合导致 memory/agent 嵌进 skills），
`F3-MEM-TAB` 加「记忆」页时又把整块 memory 面板复制了一份而不是插到正确位置。

**修法**：三条外挂补丁（`scripts/patches/`），不改 Rust、不动其它面板：

| 补丁 | 类型 | 语义 |
|---|---|---|
| `z-h2a-dup-memory.json` | repair | 删掉第二份 `#tab-memory`（内容与第一份同源，保留第一份） |
| `z-h2b-agent-panel.json` | 锚点替换 | 在 agent 参数段之前补 `</div>`（收 publish）+ `<div id="tab-agent" hidden>` |
| `z-h2c-dup-boardwin.json` | repair | 删掉第二份 `#board-win`（保留带 svg 关闭按钮的那份） |

**为什么用 repair**：删除型修复用 `anchor/patch` 判据天然不可表达——修好后锚点消失，
`patch in src` 为假、`anchor in src` 也为假，只能永久 FAIL。`repair: true` 的语义正是
「锚点不存在 = 已修好」。`z-h2b` 是**插入型**，`patch` 包含 `anchor`，靠 `patch in src` 天然幂等，
所以不用 repair（锚点漂移时会 FAIL 报出来，这是我们要的）。

**回归防线**：`tests/test_static_structure.py::test_no_duplicate_id`（id 唯一）与
`::test_tabs_are_siblings`（页签互为兄弟）——这两条正是本轮从红转绿的判据；
`tests/test_board_f_round.py::MemoryPageContractTest::test_all_tab_containers_intact`
遍历六个 tab 容器必须都在位。

### I 轮（0.2.0）· 技能总仓库安装通道

**问题**：技能页只能「新建 / 编辑 / 删除」本地已有技能。用户拿到的安装包里只有 7 个 preset，
想用 hub 上那 50 个得自己 `git clone` 再拷目录——这是产品最大的能力缺口。

**做法**：host 只做三件事——校验入参、转发子进程、翻错误文案。下载/哈希/落盘全在
`scripts/skill_install.py`（14349 B，hub 侧同一份）。**不引 reqwest/zip/tar**：宿主依赖表里
没有任何 HTTP 客户端，为一个安装通道引 `reqwest + rustls` 是整棵依赖树 + 交叉编译面。
`tests/test_skill_install_channel.py::NoNewDependencyTest` 按依赖名守这条（不按子串——
`target`/`start` 里都含 `tar`）。

| 端点 | 语义 |
|---|---|
| `GET /api/skills/catalog` | `skill_install.py --list --json --to <skills_dir>`，60s 超时；返回 `{ok,commit,dest,skills[{name,origin,state,sha256}]}` |
| `POST /api/skills/install` | `{name}` 或 `{names[]}`（≤32）+ `dry_run`，180s 超时；目标根**固定** `config::skills_dir()`，不由请求体指定 |

**三条不降级**（任何一条放宽，这个端点就成了远程任意写盘）：
1. 技能名先过 `valid_skill_name`（与 PUT/DELETE 同一把尺，不含分隔符即无法越出根）；
2. 目标根固定 `config::skills_dir()`，body 里不收 `to`/`dest`；
3. 哈希校验在安装器里做（`tree-v1`），host 只转发结论——不回退成「跳过校验」。
   找不到安装器时**报 500 并说清放哪**，不降级成裸写。

**两态卡片**（`app-settings.js`，不新增页签）：`state=same` 已装 / `differs` 已改（安装=用
仓库版本覆盖，前端 `confirm` 挡一道）/ `missing` 未装。清单默认收起（要访问 GitHub 约 4-12s，
不该拖慢设置面板），装完只重拉清单 + 已装列表，**不整页 reload**（会丢正在编辑的草稿）。

**实测**（release exe，独立端口 + 一次性 `SKILLS_DIR`）：catalog 3.7s / 50 个技能
（missing 43 · differs 4 · same 3）；`install tdd` 23.0s → `INSTALLED files 5 bytes 13511`；
再查 catalog `tdd: same`；重装已装 preset → `E_PRESET_PROTECTED`（与 `delete_skill` 的
fail-closed 同一取向）；`../../etc/passwd` → `K400 非法技能名`。

**为什么不用整包 tarball**：8.0 MB / >55 s 撞 HTTP 层 deadline。改走 trees API（161 KB /
2.2-3.5 s / 672 条）+ 并发 raw（12 线程），registry 自报 `commit` 只作展示，下载锚点用 HEAD
拿到的 sha。

**回归防线**：`tests/test_skill_install_channel.py`（路由顺序 / 零新依赖 / 前端 id 接线 /
安装器 CLI 契约 / 拒绝路径）+ `tests/test_static_structure.py` 的 id 唯一与页签兄弟
（本轮只加按钮+收起面板，`TABS` 五元组不动）。

## 4. 回退点

- 每个被补丁改过的文件都有 `<file>.patchbak`（首次应用时创建，**不覆盖**）。
- **`--revert` 不能用来回退本轮**：`index.html.patchbak` 是 29004 B 的**更早期**备份
  （不含 `tab-agent`，`board-win` 只有 3 处），比 HEAD 的 41069 B 还老。
  跑 `--revert` 会把 index.html 退到几轮之前，连带丢掉已提交的 board-win / 记忆面板。
  同一文件被多条补丁改过时，`--revert` 退到**最早那次备份**，这是既有语义，不要指望逐条退。
- **本轮真正的回退点**是 git：修复前的 `index.html` 与
  `git show HEAD:runtime/crates/host/web-dist/index.html`（41069 B / 423 行）**逐字相同**，
  回退 = `git checkout -- runtime/crates/host/web-dist/index.html`。
  PLAN.md 是新建文件，删掉即回退（或 `apply-tool-patches.py --only Z-H2D-HOST-PLAN --revert`）。
- 本轮的三个补丁全部只碰 `web-dist/index.html` → revert 只影响这一个文件。
- **0.2.0 那六个补丁**（`I08-*`）的回退点同样是 git：`git checkout -- runtime/crates/host/`
  + `scripts/skill_install.py` 单独删。`--revert` 会把 `skills.rs` 退到 `skills.rs.patchbak`
  （0.1.x 的 269 行版本），连带丢掉 0.2.0 之前的改动，别用它退这一轮。
- 想临时绕过契约问题而不回退：`app-settings.js` 的 `if (el) el.hidden = …` 会空判兜住
  缺失面板（不报错、只是点了没内容）——**它是掩盖症状的兜底，不是修复**。

## 5. 已评估不做

| 想法 | 不做的理由 |
|---|---|
| 把「插件/技能/MCP 市场」做成侧栏再加一个 tab | 页签条已挤在 419px（`index.html` L86-88 注释自证；2026-12-15 起共 8 个页签，第 8 个就是 groups）。改用全屏弹窗（照 `#board-win` 先例） |
| 把技能/MCP/环境注册成 kernel 插件 | 会把热生效变冷生效；它们是数据不是插件代码 |
| 在 UI 里直接写任务 | 任务归 agent（`board.py`），UI 只读任务 + 写灵感，`app-board.js` 有断言守着 |
| 给 `index.html` 引新脚本文件 | `web_dist_file` 白名单只有 `index.html/style.css/app.js` + `vendor/*`，新增顶层 js 必须改 Rust |
| 修 `h2b-boot-field-js.json 缺 create_marker` | 既有补丁层失败，与前端契约无关，单独记账（2026-12-15 已处置：H2A–H2D 四条随特性下线移入 `scripts/patches/retired/`，见 `scripts/PLAN.md`） |

## 6. 验收（P / Q / I）

- **P（能跑）**：`python scripts/apply-tool-patches.py --dry-run` 三条补丁 `DRY` 且无 FAIL；
  实跑后 `--dry-run` 再跑一遍应全部 `OK 已应用过/已修复`（幂等）。
- **Q（对）**：`pytest tests/test_static_structure.py` 全绿；`test_board_f_round.py` 的
  `test_all_tab_containers_intact` 通过；祖先链机检八个面板同父（含 2026-12-15 新增的 tab-groups）；全量 pytest 失败数 ≤ 基线 6。
- **I（像）**：刷新页面点「Agent」能看到 max_rounds…system_prompt 一组参数并可保存；
  点「记忆」只显示一份记忆面板；看板弹窗只有一个。

## 7. 下一步（未实施，方案已定）

1. ~~**安装通道**~~（0.2.0 已实施，见 §3 I 轮）。后续可做：安装后把 `_skills_signature`
   显式刷一次，让「下一轮对话可见」变成「立刻可见」；以及 `differs` 状态的本地 diff 预览。
   `skill_install` 工具装的是**配套工具**不是技能（`agent-loop/src/lib.rs:101-104`），不要混。
2. **插件窗**：全屏 `#plugin-win`（照 `#board-win` 壳），卡片四态
   （未安装 / 已装未启用 / 启用中 / 需重启）；MCP 与环境显式标「需重启」
   （`config.rs:391-393` 是重启级；`apply-env-update.ps1` 在任何 python 启动前整目录替换）。
3. **远程沉淀**：扩 `registry.json` 字段（`requires` 至今是死字段，skillkit/assets_plugin/skills.rs 零命中），
   不新开仓库。

## 8. 调度台（S 轮）：一个窗口跟一个调度 agent 说话

> 本节是**大范围改动的合理性说明**（跨 `host` 与 `agent-loop` 两个 crate、十余个文件、约 1100 行新增）。
> 结论先行：这不是"顺手重构"，是三条链路各缺一段，而这三段分属两个 crate 与前端，
> 任何一段不做，用户要的需求就不成立。

### 8.1 需求原文（用户口径，逐条可核对）

1. 只在本窗口跟**一个调度 agent** 对话，不再自己逐个 agent 开会话；
2. 调度 agent 先向用户**确认工作区**，再按工作区派活给任务 agent；
3. 各工作区的**任务 / 进展 / 完成情况自动回馈**到本会话（不靠用户手动刷新或追问）；
4. 需要用户拍板的问题由调度 agent **转告**；
5. **理论上不需要超时**——超时只是状态，不是失败；
6. 需要决策而调度 agent 已有建议时，**自行拍板继续做到完整完成**；
7. 给出最终结果前，先与任务 agent **核对用户初始需求**，再统一汇总；
8. 用户**随时可问某任务进度**，如实反馈，且不干扰任务 agent 正常运转。

### 8.2 为什么不能局部改（三条断链，缺一即不成立）

| # | 需求 | 现状 | 缺什么 |
|---|---|---|---|
| 1 | 派完继续处理别的单子（需求 2/6） | `call_agent` 是**同步**的：`call_agent.rs::run_call_agent` 的 `timeout_ms` 一路传到宿主 `agents.rs::call_agent` 的 deadline，再落到 `post_chat` 的 socket 读超时；调用方这一轮**被对面跑完之前一直挂着** | 一段**异步投递 + 立即返回**（新保留工具 `dispatch_agent` + `agents.call` 的 `dispatch` op） |
| 2 | 自动回馈（需求 3/4/7） | 对面 turn 结束/出错只发生在对面的 trace 里，调度会话什么都不会发生 | 一段**回执 → 写调度会话 trace → `queue/enqueue` → pump 串行唤醒**（queue.rs 已有 `try_spawn`/`spawn_pump`，照抄其串行语义，**不能**直接发 `op:"chat"`——同一会话在途 chat 会 K409） |
| 3 | 在办看得见（需求 1/8） | 左栏 `#session-tree` 是**历史会话**（`/api/sessions`），没有"在办单子"概念 | 一段**实时在办列表**（host 内存登记表 + `inflight` op + `GET /api/dispatch` + 左栏渲染） |

三段分别落在 `host`（TCP 投递、实例表、内存登记表）、`agent-loop`（保留工具、队列唤醒）、
`web-dist`（左栏）。**任何一段单独做都没有用户可见的收益**，所以必须一次成形——这是本次
改动跨文件的原因，也是它必须写这一节的原因。

### 8.3 契约（全部是**纯追加**，旧路径零改动）

**为什么不新增 capability**：`agents.rs` 的单测 `manifest_is_in_process_with_agents_call`
断言 `capabilities.len() == 1`，`unknown_op_lists_available_ops` 断言错误消息里含 `"call"`。
新增 capability 会让前者变红、并让既有前端/工具的 `agents.call` 寻址语义出现两个入口。
因此新能力全部作为 **`agents.call` 下的新 op**，错误消息保留 `call` 子串。

| op | 入参 | 返回 | 语义 |
|---|---|---|---|
| `dispatch` | `workspace`(必), `message`(必), `session_id`?, `name`?, `origin{instance,session}`? | `{ok,dispatched_to,session_id,delivery_id}` | **立即返回**。目标实例必须已在线（离线请先 `ensure_instance`，否则 `K404` + `hint`）。投递在 `tokio::spawn` 里做，不阻塞调用方 |
| `inflight` | `origin_session`?, `limit`? | `{ok,items:[{delivery_id,agent,session_id,status,elapsed_ms,origin,created_ms,error?}]}` | 在办/刚结束的单子。`status ∈ pending/running/done/failed/timeout` |
| `ensure_instance` | `workspace`(必), `name`? | `{ok,name,port,workspace,reused}` | 幂等。同工作区在线→复用；离线→复活；无→新建。`spawn_blocking`（内部含就绪等待） |
| `call` / `list` | 不变 | 不变 | 既有同步派活保持原样，不做行为修改 |

**投递失败当场告知，不偷改成本机对话**：`dispatch` 拿不到端口/实例即返回 `K404`/`K502`，
`ok:false`，由调度 agent 转告用户。既有 `@name` 路径里"失败后按本机对话处理"的兜底
**只保留在 web 层旧分支**，新工具不复用该兜底（需求 5：不许悄悄改语义）。

**超时是状态不是失败**：`post_chat` 的读超时到点 → 登记 `status:"timeout"`，回执里写明
"对面仍在跑"，不重试、不重派、不回落本机。

### 8.4 改动清单

| 文件 | 类型 | 量级 | 内容 |
|---|---|---|---|
| `agent-loop/src/dispatch_agent.rs` | 新增 | ~160 行 | `dispatch_agent_spec()` + `run_dispatch_agent`（调 `agents.call` op `dispatch`，把回执 id 回给模型） |
| `agent-loop/src/lib.rs` | 改 | +3 行 | `RESERVED_DISPATCH_AGENT` 常量 + `pub mod dispatch_agent;` |
| `agent-loop/src/tools_exec.rs` | 改 | +4 行 | 保留工具分支（与 `call_agent` 并列） |
| `agent-loop/src/chat.rs` | 改 | +1 行 | `tools.push(dispatch_agent_spec())` |
| `host/src/dispatch.rs` | 新增 | ~330 行 | 在办登记表（`OnceLock<Mutex<HashMap>>`）、工作区→实例解析、回执写入 trace + `queue/enqueue` 唤醒、单测 |
| `host/src/lib.rs` | 改 | +1 行 | `pub mod dispatch;` |
| `host/src/agents.rs` | 改 | +150 行 | 三个新 op 的分发与参数校验；`unknown_op` 文案补 op 名（保留 `call` 子串） |
| `host/src/instances.rs` | 改 | +30 行 | `find_online_by_workspace()`（只读、不阻塞，供 `dispatch` 快判） |
| `host/src/web/mod.rs` | 改 | +3 行 | `GET /api/dispatch` → `agents.call` 的 `inflight` |
| `host/web-dist/vendor/app-dispatch.js` | 新增 | ~190 行 | 左栏「在办」列表：状态徽标、已进行 N 分钟、验收中、阻塞、点击跳会话 |
| `host/web-dist/index.html` | 改 | +6 行 | `#dispatch-list` 容器 + `<script src="/vendor/app-dispatch.js">` |
| `host/web-dist/style.css` | 改 | ~50 行 | 在办卡片样式（沿用既有变量，不新增色板） |

合计：新增 4 个文件、改 8 个文件，约 1100 行（含注释与单测）。
**未触碰**：`call_agent` 的同步语义、`@name` 派活路径、`/api/chat` 的请求/响应形状、
`web_dist_file` 白名单（新脚本放 `vendor/`，白名单已放行）、任何既有测试文件。

### 8.5 已评估不做（本轮）

| 想法 | 不做的理由 |
|---|---|
| 新增 capability `agents.dispatch` | 见 8.3：既有单测断言 `capabilities.len()==1`；且"派活"与"派活"应是同一个能力面 |
| 回执直接发 `op:"chat"` 唤醒调度会话 | 调度会话有在途 chat 时 `chat_body` 的 `session_chats.try_lock` 必返 `K409`，回执会丢。必须 `queue/enqueue` + pump 串行 |
| 让调度 agent 用现有 `call_agent` 派活 | 同步阻塞自己这一轮（8.2 第 1 行），需求 6「自行拍板继续做」直接做不到 |
| 一期用 `ask_user` 暂停远端任务来问用户 | `/api/chat` 无 `tool_reply` 透传（`agents.rs::post_chat` 只发 `{session_id,message}`），远端一旦 paused 就无法经 HTTP 恢复 → 一期用普通提问轮次，`tool_reply` 透传留二期 |
| 在 `agents` 插件里新开 `inflight` capability 或独立插件 | 同一份状态两处登记 = 两处 bug；登记表跟投递在同一模块（`dispatch.rs`）才可能一致 |
| 前端新开顶层 js 文件 | `web_dist_file` 白名单只放行 `index.html/style.css/app.js` + `vendor/*` → 新脚本必须进 `vendor/` |
| 把在办单子写进看板任务（`board.py`） | 在办是**秒级**状态，看板是**人写的**任务账；混在一起会让看板被机器高频改写。只做"可选链接" |

### 8.6 回退

- 逐文件 git 回退即可，无数据迁移：`git checkout -- runtime/crates/host/ runtime/crates/agent-loop/`
  （新增文件 `dispatch.rs` / `dispatch_agent.rs` / `app-dispatch.js` 单独 `rm`）。
- 三个新 op 是纯追加：旧调用方不传新 op 时行为与改前**逐字相同**；
  `GET /api/dispatch` 无人请求时不影响任何既有端点。
- `dispatch_agent` 是保留工具，只在 `chat.rs` 的 `tools.push` 里多一条；
  调度会话若在 `AGENT_TOOLS_ALLOW` 里不含它，模型根本看不到它（工具门禁照旧）。
- 一期不创建任何实例、不改任何既有实例的配置：调度 agent 是**独立实例**，
  主实例与其全部既有会话零影响。

### 8.7 验收（P / Q / I）

- **P（能跑）**：`cargo build -p react-agent-host` 与 `cargo test -p react-agent-loop -p react-agent-host --lib` 通过；
  `cargo test -p react-agent-host` 既有 e2e 不回归（3 个 modified 测试文件保持未改）。
- **Q（对）**：
  - `dispatch` 在目标离线时返回 `K404` 且 `hint` 指向 `ensure_instance`（单测）；
  - `inflight` 对未知 `delivery_id` 不 panic、对 `origin_session` 过滤准确（单测）；
  - `dispatch_agent` 的 `ToolSpec.parameters.required` 含 `workspace`/`message`（单测，照 `call_agent_spec` 既有断言风格）；
  - `unknown_op` 文案仍含 `"call"`（既有单测 `unknown_op_lists_available_ops` 必须继续绿）。
- **I（像）**：左栏出现「在办」区块，派一单后 10s 内出现卡片（派给谁 / 工作区 / 已 N 分钟），
  对面跑完卡片变「已回执」并自动出现一条回执消息；**不需要**用户刷新或追问。
