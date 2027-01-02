# PLAN.md — project-dev 演进轨迹

模块级演进档案（优化模式纪律：方案随代码走；`README.md`/SKILL.md 记对外契约，本文件只记轨迹）。

## v0.2.0（基线，2026-10-31 导入 rsi-agent）
- 来源：tool/project-dev-skill 导入，补 RSI 发行件（skill.json / state.json / evals）。
- evals 六案例（c1–c6）建基线：正向契约闸 / 逆向六步 / PLAN 纪律 / P·Q·I / 体量分诊 / 不猜原则。

## 审计结论（2026-11-14，agent 时代调用面）
- 初衷「开发、读懂、理解任何软件」在 agent 时代的延伸：**读懂 = 还原内部设计 + 知道外部可调用面**
  （agent 消费软件靠调用而非阅读）。
- 四层模型早已容纳（数据接口层），缺的是三个检查位：
  1. 正向 program.md 无「主要消费者」确认项；agent 消费时缺调用面契约（CLI / `--json` / 退出码 / 无 TTY）。
  2. 逆向六步审计不含可调用面检查（agent 能否驱动该软件）。
  3. evals 无对应案例。

## v0.3.0 路线（本轮）
1. SKILL.md §4：program.md 草稿增加「主要消费者」；判为 agent 时 interfaces/ 层按调用面契约设计。
2. SKILL.md §5 + repo-explorer 档二第2步：第0级分层审计含可调用面检查（归数据接口层，不改六步框架）。
3. references 新增 §3.6「Agent-First 调用面」：CLI 优先 / `--json` / 退出码表 / 幂等 / 无 TTY /
   schema 版本化 / CLI→MCP 演进路径；§0.2 草稿清单与 §2.3 方案模板同步。
4. skill.json 0.3.0 + acceptance a4/a5；evals 补 c7/c8；run_evals 全绿后更新基线。
5. 同步 project-dev-skill 仓库（含 repo-explorer），两仓库 commit+push，release 版本号顺延。

## v0.4.0 路线（本轮，2027-01-01）

问题（用户原话）：project-dev 的底层思维（制造软件）是对的，但**局限在于它造的是面向人使用的软件**。
对 agent 用的软件来说，软件只是 skill 的工具的一环；更要紧的是先厘清**具体需求与业务流程**，
再把需求与业务流程转成**足够契合业务的接口**——这块以前靠人（业务专家）对齐。

1. SKILL.md 新增 §2「业务对齐层（Domain Alignment，第0.5步）」：DA1 厘清需求 → DA2 盘点数据 →
   DA3 数据→接口 → DA4 排布工作流；抽象阶梯 `原子数据 → 卡片 → 专题`；协作机制（agent 穷举 /
   人拍板 / 禁止自编口径 / 待拍板清单）；节点（接口）表最小字段集；同一套节点两个出口；双产物验收。
   §3~§10 顺延（原 §2 公理→§3，…，原 §9 阶段路由→§10），路由表新增业务对齐两行，验收 checklist +2 条。
2. 新增 `references/domain-alignment.md`：四步细则 + 抽象阶梯 + 协作机制 + 接口契约 + 6 张模板
   + datadone 初核走通实例（21 卡 → 4 专题，实测口径漂移 8 处作反面教材）+ 反模式速查。
   §1.5（同日补，用户追加要求）通用字段与预留接口：用户说得出需求说不出字段 → 候选数据类清单（只做确认/划掉/补漏）
   → canonical 通用字段（单位/口径单列、缺失三态、状态标 暂定/已确认/已校正）→ 预留接口 r1；
   真实数据到走 A（清洗对齐 + 丢弃清单）或 B（接口改名 r2 + 6 处影响面），判据与拍板归属写死；
   模板 +§7.7 候选清单 / §7.8 通用字段表（共 8 张）。
3. `skill.json` 0.4.0：acceptance +a6/a7/a8（业务对齐四件套 / 口径人拍板 / 双产物同源），
   triggers 补 3 条，outputs 补业务对齐四件套与双产物。
4. `evals/cases.jsonl` +c9（从零做业务工具的正向案例）/ +c10（datadone 初核回放案例）。
   **同日后半段（用户追加要求，升 0.5.0）**：SKILL.md §2 增「用户说得出需求、说不出字段」块（候选清单→通用字段→
   预留接口 r1→A/B 二选一）、验收 +1 条、路由 +1 行；reference §1.5 全文 + §7.7/§7.8 模板（模板 8 张）；
   skill.json → 0.5.0 + acceptance a9 + outputs 补候选清单与通用字段表；evals +c11（全过程案例，共 11 例）。
5. 两份真源同步：`D:/software/rsi-agent/skills/project-dev/` ↔ `D:/ZH/vibe code/skills/tool/rsi-agent/skills/project-dev/`。

**已评估不做（本轮）**：改 Rust 把这一层塞进 preset / routing_hint（scheme B/C）——
同工作区语音 P0 单 T-20270102-04 正在等用户重启宿主，本轮动 Rust 会撞；且「内置」在
rsi-agent 里的第一落点本来就是 skill 本身（skill 驱动）。方案 A/B/C 与代价见
`outputs/0102-project-dev重塑-业务对齐层方案.md`，等用户拍板。

**未验证**：本轮未跑烧 LLM 的 `run_evals.py`（用户说"自行验证纠偏"不含花钱），
只做结构机检；`verification` 保持 `unverified`，LLM 评测列为待批下一步。

## 已评估不做（防重复评估）
- **新建独立 skill**：无独立生产线（角色/工件/验收），当前只是设计约定；先验证有效，
  日后若需要脚手架/模板交付物，再按 rsi-steward 流程沉淀。
- **引入 MCP 作为第四种模式**：宿主无 MCP 支持；CLI 是 agent 调用最低公约数，
  MCP 可日后薄封装 CLI 得到，两者不冲突。
- **把「六步审计」改成「七步」**：调用面属数据接口层既有审计位，加步骤会破坏既有引用与案例（c2）。

## 回退点
- 本轮全部改动为文档/案例增量，无运行时代码；回退 = revert 本轮提交即回 v0.2.0 形态。

## 迭代记录
### v0.3.0（2026-11-14）
- 改动：SKILL.md（description / §4 / §5 / §9 / 验收）；references（§0.2 / §2.3 / 新增 §3.6）；
  repo-explorer（档二第2步 / 验收）；skill.json（0.3.0 + a4/a5）；evals（+c7/c8）。
- 验证：见 results/0.3.0.json（旧案例零退化 + 新案例通过）。
- 同步：project-dev-skill 仓库同版本发布（首个 release，版本号对齐技能版本）。
