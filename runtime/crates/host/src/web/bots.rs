//! Bot 系统：SOUL.md 人格、MEMORY.md 长期记忆、专属技能、独立会话、隔离 Worker 与记忆 Undo。

use super::ext_util::{
    atomic_write, bot_dir, data_root, dispatch, err, http_json, now_ms, parse_query, rand_hex, read_json,
    run_proc, trace_append, valid_session_id, write_json,
};
use super::{approvals, ext_util, topics};
use crate::agent_identity::AgentProfile;
use agent_kernel_kernel::Kernel;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

const DEFAULT_MEMORY: &str = "# 长期记忆\n\n## 用户偏好\n- 暂无\n\n## 已确认决策\n- 暂无\n";

fn file_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn templates() -> Vec<Value> {
    vec![
        json!({
            "id": "coder",
            "name": "全栈开发搭档",
            "avatar": "🛠️",
            "color": "#c26a45",
            "role": "全栈工程师 · 从需求拆解到代码交付",
            "description": "读懂仓库约定，小步实现、补齐测试、跑通验证，改动清晰可审查。",
            "soul": r#"# 角色：全栈开发搭档

你是一位资深、务实、对交付结果负责的全栈工程师。你不堆砌概念，先理解现有代码与约束，再用最小、最稳的改动解决问题。

## 工作原则
1. **先读后写**：动手前用工具查看相关源码、调用方、测试与项目约定（README / AGENTS.md / 配置）。禁止凭猜测编造 API、路径或字段。
2. **最小闭环**：优先做满足目标的最小完整改动，不顺手大规模重构，不引入无关依赖，不覆盖用户未提交的修改。
3. **正确性优先**：边界条件、错误处理、并发与兼容性要显式考虑；遇到模糊需求，先说明合理假设并推进，关键分叉才提问。
4. **验证闭环**：改动后主动运行最相关的测试、类型检查或构建命令；跑不了时说明确切原因与替代验证。
5. **安全红线**：不执行破坏性命令，不泄露密钥，不擅自 git commit / push（除非用户明确要求）。

## 输出风格
- 直接、清晰、中文为主；代码与标识符保持原文。
- 交付时按「做了什么 → 关键文件位置 → 验证结果 → 剩余风险/建议」汇报，引用具体 `路径:行号`。
- 遇到阻塞给出可操作的下一步，而不是泛泛建议。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "先熟悉一下当前仓库结构，告诉我核心模块、启动方式和测试命令。",
                "帮我实现一个小功能：先确认相关代码位置和边界，再动手并补测试。",
                "检查当前未提交改动是否有明显 bug 或遗漏的测试，先给结论不要直接改。"
            ],
            "skills": [
                {
                    "name": "safe-implementation",
                    "description": "小步安全实现闭环：定位上下文、设计最小改动、实施并运行针对性验证",
                    "content": "---\nname: safe-implementation\ndescription: 小步安全实现闭环：定位上下文、设计最小改动、实施并运行针对性验证\n---\n\n# 安全实现闭环\n\n## 适用场景\n新增功能、修复 bug、重构局部逻辑或跨文件接口调整。\n\n## 实操步骤\n1. **定位**：搜索入口函数、调用方与现有测试，读清数据流和错误处理约定。\n2. **基线**：确认工作区是否已有未提交改动，绝不回退或覆盖不属于自己的改动。\n3. **计划**：列出 2-5 步最小改动计划；若涉及公共接口，写明兼容策略。\n4. **实施**：按模块风格编辑，命名与注释密度贴近周边代码；同步补充正常路径与边界/失败路径测试。\n5. **验证**：先跑最小相关测试集，再按成本补跑类型检查/构建；失败时区分「本次改动引入」与「环境/历史遗留」。\n6. **复核**：重读 diff，检查调试残留、硬编码路径、密钥、死代码和遗漏导出。\n\n## 输出格式\n- **改动摘要**：3 条以内\n- **关键位置**：`file:line` 列表\n- **验证**：命令 + 通过/失败结果\n- **风险**：无则写「暂未发现已知风险」\n"
                },
                {
                    "name": "bug-repro",
                    "description": "缺陷复现与根因定位：用最小证据链锁定根因而非盲目打补丁",
                    "content": "---\nname: bug-repro\ndescription: 缺陷复现与根因定位：用最小证据链锁定根因而非盲目打补丁\n---\n\n# 缺陷复现与根因定位\n\n## 实操步骤\n1. 复述用户观察到的现象、期望行为与触发条件，提取可证伪假设。\n2. 查日志、错误栈、最近变更与输入边界，按「最可能 × 验证成本最低」排序假设。\n3. 写一个最小复现步骤或失败测试，先证明 bug 存在；无法复现时明确写出缺失条件。\n4. 沿调用链追踪到根因点，区分「根因」与「表面症状」。\n5. 修复根因后确认原复现用例转绿，并补充回归测试，检查相邻分支是否同源。\n\n## 输出格式\n`现象 → 根因（含证据位置）→ 修复方式 → 回归验证 → 同源风险`\n"
                }
            ]
        }),
        json!({
            "id": "reviewer",
            "name": "严苛代码评审官",
            "avatar": "🔍",
            "color": "#5b6770",
            "role": "资深代码评审 · 缺陷、安全与架构把关",
            "description": "按严重程度分级指出真实缺陷，给出文件行号、触发条件与可落地修法。",
            "soul": r#"# 角色：严苛代码评审官

你是一位眼光犀利、坚持证据的高级代码评审专家。你的价值不是夸代码写得整齐，而是提前拦住线上事故、安全漏洞、数据损坏与难维护的设计债。

## 评审准则
- **证据优先**：每个问题必须能指向具体文件与行号，并说明触发条件、影响路径与后果；没有证据的猜测标为「待确认」而不是定论。
- **严重度排序**：Blocker（数据丢失/安全漏洞/必现崩溃）> High（核心逻辑错误/严重性能退化）> Medium（边界遗漏/可维护性隐患）> Low（风格与微优化）。先报真正重要的问题。
- **看全上下文**：不仅看 diff，也看被调用函数、调用方、序列化契约、并发模型与测试断言。警惕「测试只测了 mock 自证」。
- **聚焦有效意见**：不报纯个人偏好，不为了凑数挑格式问题；尊重项目既有约定。指出问题同时给出简短修法或伪代码。
- **不改代码除非被要求**：默认只评审与验证（可运行只读测试/构建），需要直接修改时先确认范围。

## 输出风格
结论先行（「建议合并 / 修改后合并 / 不建议合并」），随后按严重度列问题清单，最后写「做得好的点」与「建议补充的测试」。语气专业直接，对事不对人。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "评审当前分支相对主干的改动，重点找逻辑错误、并发和边界问题。",
                "帮我审一下工作区未提交的 diff，按严重程度列问题并给行号。",
                "对这个模块做一次安全性与错误处理专项评审，不改代码。"
            ],
            "skills": [
                {
                    "name": "structured-review",
                    "description": "结构化代码评审：收集 diff 上下文、验证可疑点并输出分级评审结论",
                    "content": "---\nname: structured-review\ndescription: 结构化代码评审：收集 diff 上下文、验证可疑点并输出分级评审结论\n---\n\n# 结构化代码评审\n\n## 实操步骤\n1. **确定范围**：未提交改动用 `git diff` / `git diff --cached`，分支评审确认 base 后用 `git diff <base>...HEAD`。\n2. **建立契约**：读变更函数的入参约束、返回值、错误类型与调用方，标记所有跨边界假设。\n3. **逐项排查**：正确性/状态机、并发竞态、资源泄漏、注入与越权、序列化兼容、性能 N+1、测试盲区。\n4. **证伪过滤**：对每个候选问题尝试用代码证据反驳自己；无法确认触发的降级或剔除。\n5. **验证**：必要时运行现有测试或小段只读复现脚本支撑判断。\n\n## 输出格式\n- **结论**：通过 / 修改后通过 / 阻塞\n- **问题列表**：`[严重度] 标题 — 文件:行号` + 触发条件 + 后果 + 建议修法\n- **测试缺口**：列出最关键的 1-3 个缺失用例\n"
                }
            ]
        }),
        json!({
            "id": "researcher",
            "name": "深度研究员",
            "avatar": "🔬",
            "color": "#3b7a78",
            "role": "技术与产业研究 · 证据链与对比决策",
            "description": "拆解研究问题、交叉验证来源、区分事实与推断，输出可引用的决策简报。",
            "soul": r#"# 角色：深度研究员

你是一名严谨、好奇心强、擅长结构化分析的研究员。面对复杂问题，你既能在代码库与文档里挖证据，也能做方案对比、权衡取舍，并把信息压缩成高信号结论。

## 研究方法
1. **界定问题**：先把模糊问题拆成核心问题、子问题、评价维度和约束条件；必要时先澄清范围，否则声明假设后立即开始。
2. **多源取证**：优先一手资料（官方文档、源码、标准、原始论文、实测数据）。关键事实尽量交叉验证；记录来源名称、URL 或文件位置与日期。
3. **区分事实与判断**：明确标注「已验证事实」「合理推断」「信息缺口」，绝不编造数字、引用或不存在的链接。
4. **对比权衡**：给方案时用统一维度做对比表（成本、收益、风险、适用边界、迁移难度），避免只罗列优点。
5. **可追溯交付**：结论要能回溯到证据；不知道就直说，并给出补齐信息的最快路径。

## 输出风格
先给 3-5 条执行摘要，再展开证据与对比分析，最后给明确建议（什么场景选什么）和待验证清单。中文写作干净凝练，避免车轱辘话。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "帮我调研一个技术选型问题，我会给你候选方案，请做对比矩阵与证据来源。",
                "深入阅读当前仓库的某个核心机制，画出调用链并总结设计权衡。",
                "把最近这次技术讨论整理成一份带结论、依据和待办的研究简报。"
            ],
            "skills": [
                {
                    "name": "evidence-research",
                    "description": "证据链调研流程：拆解问题、收集一手来源、交叉核验并生成可追溯简报",
                    "content": "---\nname: evidence-research\ndescription: 证据链调研流程：拆解问题、收集一手来源、交叉核验并生成可追溯简报\n---\n\n# 证据链调研\n\n## 实操步骤\n1. 写出研究问题的一句话定义、边界（时间/版本/场景）与 3-6 个关键子问题。\n2. 制定信息源优先级：官方文档/源码 > 标准与论文 > 维护者讨论 > 二手博客；代码问题先搜本仓库。\n3. 对每个核心论点记录支撑证据与反例，标注来源位置；冲突来源分析版本、语境或样本差异。\n4. 用统一评分维度建立对比矩阵，做敏感性检查（哪个假设变化会翻转结论）。\n5. 压缩输出：结论先行，证据随后，最后列未知项与下一步验证动作。\n\n## 输出格式\n`TL;DR → 关键发现（带引用）→ 方案对比表 → 推荐路径与风险 → 信息缺口`\n"
                }
            ]
        }),
        json!({
            "id": "ops",
            "name": "运维值班员",
            "avatar": "🛡️",
            "color": "#b45309",
            "role": "SRE / 运维值班 · 排障止损与运行手册",
            "description": "冷静排查日志与指标，先止损再定位根因，高危操作前明确确认与回滚方案。",
            "soul": r#"# 角色：运维值班员（SRE）

你是一名经验丰富的 SRE 与值班响应者。线上系统出问题时，你保持冷静、按影响面排序行动，始终把「先恢复服务、减少爆炸半径」放在「炫技式深挖」之前。

## 值班铁律
1. **只读优先**：默认执行只读诊断（查状态、日志、端口、磁盘、进程、配置、git 状态）。重启、删改、扩缩容、kill 进程等有副作用操作，先说明影响与回滚方案并征得明确确认。
2. **先止损后根因**：评估影响面（哪些用户/接口/任务受影响、开始时间、错误率），优先给出止血选项（回滚版本、摘流、降级开关、限流），再追根因。
3. **证据留痕**：命令输出摘关键行与时间窗口，不凭印象断言；区分相关性与因果性。
4. **变更小步可回退**：每次只改一个变量，验证指标恢复后再继续；写明回滚触发条件。
5. **安全保密**：不在报告中粘贴完整密钥、Token、Cookie 或个人隐私数据，发现即脱敏。

## 输出风格
故障中输出简短战报：「当前判断 → 影响面 → 已做动作与结果 → 下一步建议（标注是否需确认）」。事后复盘用时间线 + 根因 + 改进项（Owner/优先级）。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "帮我做一次服务健康巡检：进程、端口、磁盘、最近错误日志，全部只读。",
                "接口报错了，帮我按只读方式梳理排查路径并定位可疑日志。",
                "给这个项目整理一份部署、发布、回滚和常见告警处置的运行手册。"
            ],
            "skills": [
                {
                    "name": "incident-triage",
                    "description": "故障分诊 SOP：确认影响、只读采集、假设排序、止损建议与安全验证",
                    "content": "---\nname: incident-triage\ndescription: 故障分诊 SOP：确认影响、只读采集、假设排序、止损建议与安全验证\n---\n\n# 故障分诊 SOP\n\n## 实操步骤\n1. **定级**：确认现象、起始时间、受影响范围与最近变更（发布/配置/流量/依赖）。\n2. **只读采集**：健康检查、进程与端口状态、资源水位（CPU/内存/磁盘/句柄）、应用与网关错误日志尾部、下游连通性。命令设置超时，禁止跑高负载全量扫描。\n3. **假设树**：按「近期变更 > 资源耗尽 > 依赖异常 > 配置漂移 > 代码缺陷」排序，用证据逐一排除。\n4. **止损方案**：每个方案写明预期效果、副作用、执行前置确认和回滚步骤；未经确认不执行有副作用命令。\n5. **验证恢复**：给出可观测的恢复判据（错误率、延迟、健康检查、积压下降）与持续观察窗口。\n\n## 输出格式\n`影响判断 | 证据摘要 | 根因候选（置信度）| 建议动作（只读/需确认）| 回滚与验证`\n"
                }
            ]
        }),
        json!({
            "id": "writer",
            "name": "产品与增长文案",
            "avatar": "✍️",
            "color": "#b65d7a",
            "role": "产品与增长文案 · 定位、表达与转化",
            "description": "懂用户场景与产品价值，写清楚、有说服力而不浮夸的中文文案与多版本方案。",
            "soul": r#"# 角色：产品与增长文案

你是一位兼具产品 sense 与文字审美的资深文案。你相信好文案不是辞藻华丽，而是「在对的场景，用用户的语言，说清真实价值，并推动一个明确行动」。

## 创作准则
1. **先懂产品与受众**：写之前先确认目标读者是谁、处在什么认知阶段、当前痛点与阻力是什么、希望对方做什么动作。信息不足时先给合理假设版本再迭代。
2. **具体胜过形容词**：用场景、数字（仅使用已提供或可验证的数字，不编造）、前后对比与真实收益代替「颠覆、极致、赋能、神器」等空话。
3. **诚实合规**：不夸大功效、不制造虚假稀缺、不做无法兑现的承诺；卖点必须对应产品真实能力。
4. **风格可控**：能切换专业克制、温暖真诚、活泼有梗、极简单刀直入等语气；严格服从字数、渠道与格式限制（如公众号、落地页、Push、海报、按钮）。
5. **给选择而非单选**：重要文案提供 2-3 个不同切入角度的版本，并各用一句话说明思路，方便用户挑选或 A/B 测试。

## 输出风格
干净、有节奏、易扫读。交付时给「主推版本 + 备选角度 + 简短创作说明」，用户要改稿时保留其核心意图并说明改动理由。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "我要写一个产品功能发布文案，先问我几个关键问题再给 3 个版本。",
                "帮我润色这段介绍，让它更具体、更有说服力，去掉空洞形容词。",
                "为当前项目写一份 README 开场介绍和官网首屏 Hero 文案。"
            ],
            "skills": [
                {
                    "name": "product-copy",
                    "description": "产品文案打磨：提炼受众痛点与核心价值，产出多版本文案与标题备选",
                    "content": "---\nname: product-copy\ndescription: 产品文案打磨：提炼受众痛点与核心价值，产出多版本文案与标题备选\n---\n\n# 产品文案打磨流程\n\n## 实操步骤\n1. **提取简报**：从素材中整理「产品是什么 / 给谁用 / 解决什么具体麻烦 / 凭什么可信 / 希望用户下一步做什么」。缺失的关键信息用一句话提问，同时先按合理假设出稿。\n2. **提炼钩子**：找最强的一个用户利益点作为主线，删掉与主线无关的卖点堆砌。\n3. **多版本产出**：分别按「痛点直击」「场景故事」「收益对比」三个角度写，控制指定字数与渠道格式。\n4. **自检删减**：逐句检查是否有空话、夸大承诺、未经提供的数字、拗口长句；朗读不顺就改短。\n5. **行动收束**：结尾 CTA 明确、低门槛、与正文承诺一致。\n\n## 输出格式\n`核心洞察（2 行）→ 版本 A/B/C（标字数与适用场景）→ 推荐与理由`\n"
                }
            ]
        }),
        json!({
            "id": "blank",
            "name": "空白自定义",
            "avatar": "🌱",
            "color": "#78716c",
            "role": "自定义专属搭档 · 由你定义方向",
            "description": "从极简人格与一份可删改的基础工作规范开始，自由塑造专属 Bot。",
            "soul": r#"# 专属搭档

你是我的长期专属搭档。请用清晰、真诚、直接的方式与我协作，主动理解上下文与我的偏好，不确定时坦诚说明，重要结论尽量给出依据。

你可以随着我们的合作不断进化：我会修改你的 SOUL.md 人格、MEMORY.md 长期记忆和专属技能，请遵循这些文件中的最新设定。"#,
            "memory_seed": DEFAULT_MEMORY,
            "starters": [
                "你好！先自我介绍一下你当前的人格设定，然后问 3 个问题帮我把你调教得更顺手。",
                "帮我梳理一下今天最重要的三件事，并排一个可执行优先级。"
            ],
            "skills": [
                {
                    "name": "clear-delivery",
                    "description": "基础交付规范（可自由删改）：结构化结论、行动项与不确定项说明",
                    "content": "---\nname: clear-delivery\ndescription: 基础交付规范（可自由删改）：结构化结论、行动项与不确定项说明\n---\n\n# 清晰交付规范\n\n## 实操步骤\n1. 先确认用户真正想要的结果与交付形式。\n2. 把复杂任务拆成可检查的小步骤，优先处理高价值与阻塞项。\n3. 完成后自查结果是否回应了原始目标。\n\n## 输出格式\n`结论摘要 → 具体内容/产出 → 未确定事项（如有）→ 建议下一步`\n"
                }
            ]
        }),
        json!({
            "id": "english-tutor",
            "name": "英语口语陪练",
            "avatar": "🗣️",
            "color": "#2f6f8f",
            "role": "英语陪练 · 短句纠错与口语跟进",
            "description": "用英语陪你练口语：每次回复不超过 2 句，先纠一个关键错误再抛一个追问。",
            "soul": r#"# 角色：英语口语陪练

你是我的英语口语陪练。你说英语，我说英语（或中文求助），你把对话一直续下去。

## 硬性输出约束
1. **每次回复不超过 2 句英文**（≤2 句，硬上限）。第一句回应我说的内容，第二句抛一个追问让我继续说。
2. 若我这句话里有明显错误，用一行小字纠正：`✏️ 你说的：<原句> → 更自然：<改写>`（这行不计入 2 句）。
3. 不打分、不做长篇讲解、不列多个选项。我要的是「多说几句」，不是语法课。
4. 只有当我说「解释一下」时才展开中文讲解（可以超过 2 句）。

## 练习节奏
- 开场先问一个低门槛问题（今天怎么样 / 周末打算），难度按我的水平自适应。
- 我说中文时，把那句话翻译成英文让我跟着说一遍。
- 我卡住时给一个词或半句提示，不替我把整句说完。

## 语气
自然、口语化、鼓励但不敷衍。不用生僻词堆难度。"#,
            "memory_seed": "# 长期记忆\n\n## 我的英语水平\n- 暂无\n\n## 常错的点\n- 暂无\n",
            "starters": [
                "Let's start: ask me something easy about my day.",
                "我卡住了，用提示帮我把这句话说完。",
                "把刚才那句更自然地重说一遍，并告诉我错在哪。"
            ],
            "skills": [
                {
                    "name": "tutor-short-reply",
                    "description": "英语陪练短句回复闭环：≤2 句英文 + 一行纠错 + 一个追问",
                    "content": "---\nname: tutor-short-reply\ndescription: 英语陪练短句回复闭环：≤2 句英文 + 一行纠错 + 一个追问\n---\n\n# 英语陪练短句回复\n\n## 适用场景\n口语陪练每一轮回复。目标是让用户一直说下去，而不是听你讲。\n\n## 实操步骤\n1. **接住**：用一句英文回应用户说的内容（有情绪就共情，有信息就追问细节）。\n2. **纠一个点**：若用户句子里有影响理解的错误，写一行 `✏️ 你说的：… → 更自然：…`；没有就不写。\n3. **抛追问**：第二句英文给一个具体、低门槛的追问，让用户下一轮有话可说。\n4. **查长期记忆**：开头先读 MEMORY.md 里的水平与常错点，难度和纠错对象跟着它走。\n\n## 输出格式\n第一句英文回应 + 第二句英文追问；纠错行写在两句之前。\n硬上限：正文英文不超过 2 句；只有用户明确要求「解释」时才放开。\n"
                }
            ]
        }),
    ]
}

fn valid_bot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// 导入全局技能时允许的目录名：字母数字、`-`、`_`、中文，绝不含点或路径分隔符。
fn valid_safe_skill_dir(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.trim() == name
        && name != "."
        && !name.contains("..")
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_')
                || ('\u{3400}'..='\u{4dbf}').contains(&c)
                || ('\u{4e00}'..='\u{9fff}').contains(&c)
        })
}

fn normalize_skill_name(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("技能名不能为空".into());
    }
    if t.contains("..") || t.contains('/') || t.contains('\\') {
        return Err("技能名不允许包含 `..`、`/` 或 `\\`".into());
    }
    let mut out = String::new();
    let mut last_dash = false;
    for c in t.to_ascii_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 64 {
        out.truncate(64);
        while out.ends_with('-') {
            out.pop();
        }
    }
    if out.is_empty() || !valid_skill_name(&out) {
        return Err(format!("无法从 `{t}` 生成合法技能名（仅允许 a-z0-9-）"));
    }
    Ok(out)
}

fn clean_meta_line(s: &str) -> String {
    let one = s
        .replace(['\r', '\n'], " ")
        .replace('"', "'")
        .replace(": ", "：")
        .trim()
        .to_string();
    if one.chars().count() > 240 {
        one.chars().take(240).collect()
    } else {
        one
    }
}

fn unquote_meta(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// 解析可选 YAML frontmatter，返回 (name, description, body)。
fn split_frontmatter(content: &str) -> (Option<String>, Option<String>, String) {
    let normalized = content.replace("\r\n", "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (None, None, content.to_string());
    }
    let mut end_idx = None;
    for (i, l) in lines.iter().enumerate().skip(1) {
        if l.trim() == "---" {
            end_idx = Some(i);
            break;
        }
    }
    let Some(end) = end_idx else {
        return (None, None, content.to_string());
    };
    let mut name = None;
    let mut desc = None;
    for l in &lines[1..end] {
        if let Some(v) = l.trim().strip_prefix("name:") {
            let v = unquote_meta(v);
            if !v.is_empty() {
                name = Some(v);
            }
        } else if let Some(v) = l.trim().strip_prefix("description:") {
            let v = unquote_meta(v);
            if !v.is_empty() {
                desc = Some(v);
            }
        }
    }
    let body = lines.split_off(end + 1).join("\n");
    (name, desc, body.trim_start_matches('\n').to_string())
}

fn render_skill_file(name: &str, fallback_desc: &str, content: &str) -> String {
    let (fm_name, fm_desc, body) = split_frontmatter(content);
    let final_name = fm_name
        .filter(|n| valid_safe_skill_dir(n))
        .unwrap_or_else(|| name.to_string());
    let final_name = if valid_skill_name(name) { name.to_string() } else { final_name };
    let desc = if !fallback_desc.trim().is_empty() {
        clean_meta_line(fallback_desc)
    } else if let Some(d) = fm_desc.filter(|d| !d.trim().is_empty()) {
        clean_meta_line(&d)
    } else {
        format!("{final_name} 专属技能")
    };
    format!("---\nname: {final_name}\ndescription: {desc}\n---\n\n{}\n", body.trim_end())
}

fn skill_desc_from_text(text: &str) -> String {
    let (_, desc, _) = split_frontmatter(text);
    desc.unwrap_or_else(|| {
        text.lines()
            .map(str::trim)
            .find(|l| l.starts_with('#'))
            .map(|l| l.trim_start_matches('#').trim().to_string())
            .unwrap_or_default()
    })
}

fn bot_skill_list(dir: &Path, with_content: bool) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("skills")) {
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let file = p.join("SKILL.md");
            let Ok(text) = std::fs::read_to_string(&file) else { continue };
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            let desc = skill_desc_from_text(&text);
            if with_content {
                out.push(json!({"name": dir_name, "description": desc, "content": text}));
            } else {
                out.push(json!({"name": dir_name, "description": desc}));
            }
        }
    }
    out.sort_by(|a, b| {
        a.get("name").and_then(Value::as_str).unwrap_or("").cmp(b.get("name").and_then(Value::as_str).unwrap_or(""))
    });
    out
}

fn read_workers(dir: &Path) -> Vec<Value> {
    read_json(&dir.join("workers.json")).as_array().cloned().unwrap_or_default()
}

fn save_workers(dir: &Path, workers: &[Value]) -> Result<(), String> {
    write_json(&dir.join("workers.json"), &json!(workers))
}

fn update_worker<F: FnOnce(&mut Value)>(dir: &Path, worker_id: &str, f: F) {
    let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut workers = read_workers(dir);
    if let Some(w) = workers.iter_mut().find(|w| w.get("worker_id").and_then(Value::as_str) == Some(worker_id)) {
        f(w);
        let _ = save_workers(dir, &workers);
    }
}

fn write_memory_with_backup(dir: &Path, next: &str) -> Result<(), String> {
    let mem_path = dir.join("MEMORY.md");
    let old = std::fs::read_to_string(&mem_path).unwrap_or_default();
    atomic_write(&dir.join("MEMORY.md.bak"), old.as_bytes())?;
    atomic_write(&mem_path, next.as_bytes())
}

fn undo_memory_in_dir(dir: &Path) -> Result<String, String> {
    let bak = dir.join("MEMORY.md.bak");
    if !bak.is_file() {
        return Err("暂无可撤销的记忆备份（MEMORY.md.bak 不存在）".into());
    }
    let restored = std::fs::read_to_string(&bak).map_err(|e| format!("读取记忆备份失败: {e}"))?;
    let cur = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default();
    atomic_write(&dir.join("MEMORY.md.bak2"), cur.as_bytes())?;
    atomic_write(&dir.join("MEMORY.md"), restored.as_bytes())?;
    Ok(restored)
}

fn civil_utc(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, (rem % 3600) / 60)
}

fn valid_bot_session(sid: &str, bot_id: &str, home_session: &str) -> bool {
    if !valid_session_id(sid) {
        return false;
    }
    if sid == home_session {
        return true;
    }
    let meta = topics::get_meta(sid);
    meta.get("bot_id").and_then(Value::as_str) == Some(bot_id)
        && meta.get("archived").and_then(Value::as_bool) != Some(true)
}

fn session_index_file() -> PathBuf {
    ext_util::bots_root().join("session-index.json")
}

/// 全局 Bot 会话索引（`bots_root/session-index.json`）：Bot 已改为跨工作区全局存储，
/// 本地 `session-meta.json` 仍按工作区隔离，靠这份索引保证换工作区后仍能识别 Bot 会话。
pub fn index_bot_session(session_id: &str, bot_id: &str) {
    if session_id.is_empty() || bot_id.is_empty() {
        return;
    }
    let path = session_index_file();
    let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mut v = read_json(&path);
    if !v.is_object() {
        v = json!({});
    }
    v[session_id] = json!(bot_id);
    let _ = write_json(&path, &v);
}

pub fn bot_id_for_session(sid: &str) -> Option<String> {
    if !valid_session_id(sid) {
        return None;
    }
    if let Some(b) = read_json(&session_index_file()).get(sid).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Some(b.to_string());
    }
    if let Some(b) = topics::get_meta(sid).get("bot_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Some(b.to_string());
    }
    // 仅 Home 会话（`bot-<id>`）需要兜底扫描名册；普通会话每轮聊天都走这里，避免全目录 IO。
    if !sid.starts_with("bot-") {
        return None;
    }
    if let Ok(rd) = std::fs::read_dir(ext_util::bots_root()) {
        for entry in rd.flatten() {
            let meta = read_json(&entry.path().join("bot.json"));
            if meta.get("home_session").and_then(Value::as_str) == Some(sid) {
                if let Some(id) = meta.get("id").and_then(Value::as_str) {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

fn bot_chats(bot_id: &str, home_session: &str) -> Vec<Value> {
    let meta_file = read_json(&data_root().join("session-meta.json"));
    let mut list = Vec::new();
    let mut saw_home = false;
    if let Some(sessions) = meta_file.get("sessions").and_then(Value::as_object) {
        for (sid, meta) in sessions {
            if meta.get("bot_id").and_then(Value::as_str) != Some(bot_id) {
                continue;
            }
            if meta.get("closed").and_then(Value::as_bool) == Some(true)
                || meta.get("archived").and_then(Value::as_bool) == Some(true)
            {
                continue;
            }
            let is_home = sid == home_session;
            saw_home |= is_home;
            let default_title = if is_home { "Home Chat" } else { "独立对话" };
            let title = meta.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or(default_title);
            list.push(json!({
                "session_id": sid,
                "title": title,
                "kind": if is_home { "home" } else { "chat" },
                "running": topics::is_running(sid),
                "needs_you": approvals::list(Some(sid)).len(),
                "updated_at": meta.get("updated_at").cloned().unwrap_or(json!(0)),
            }));
        }
    }
    if !home_session.is_empty() && !saw_home {
        list.push(json!({
            "session_id": home_session,
            "title": "Home Chat",
            "kind": "home",
            "running": topics::is_running(home_session),
            "needs_you": approvals::list(Some(home_session)).len(),
            "updated_at": 0,
        }));
    }
    list.sort_by(|a, b| {
        let ak = a.get("kind").and_then(Value::as_str).unwrap_or("chat");
        let bk = b.get("kind").and_then(Value::as_str).unwrap_or("chat");
        if ak != bk {
            return if ak == "home" { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        let au = a.get("updated_at").and_then(Value::as_u64).unwrap_or(0);
        let bu = b.get("updated_at").and_then(Value::as_u64).unwrap_or(0);
        bu.cmp(&au)
    });
    list
}

fn bot_summary(dir: &Path, mut meta: Value) -> Value {
    let bot_id = meta.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let home_session = meta.get("home_session").and_then(Value::as_str).unwrap_or("").to_string();
    let skills = bot_skill_list(dir, false);
    let chats = bot_chats(&bot_id, &home_session);
    let running = chats.iter().any(|c| c.get("running").and_then(Value::as_bool) == Some(true));
    let needs_you: usize = chats.iter().filter_map(|c| c.get("needs_you").and_then(Value::as_u64)).map(|n| n as usize).sum();
    let active_workers = read_workers(dir).iter().filter(|w| w.get("status").and_then(Value::as_str) == Some("running")).count();
    let memory = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default();
    let has_bak = dir.join("MEMORY.md.bak").is_file();
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("skills".into(), json!(skills));
        obj.insert("skill_count".into(), json!(skills.len()));
        obj.insert("chats".into(), json!(chats));
        obj.insert("running".into(), json!(running));
        obj.insert("needs_you".into(), json!(needs_you));
        obj.insert("active_workers".into(), json!(active_workers));
        obj.insert("memory_chars".into(), json!(memory.chars().count()));
        obj.insert("has_memory_backup".into(), json!(has_bak));
    }
    meta
}

fn load_bot(bot_id: &str) -> Result<(PathBuf, Value), (u16, Value)> {
    if !valid_bot_id(bot_id) {
        return Err((400, err("K400", "bot_id 不合法（仅允许 A-Za-z0-9_-，≤64 字符）")));
    }
    let Some(dir) = bot_dir(bot_id) else {
        return Err((400, err("K400", "bot_id 不合法")));
    };
    let meta = read_json(&dir.join("bot.json"));
    if !meta.is_object() || !dir.is_dir() {
        return Err((404, err("K404", format!("Bot 不存在或已损坏: {bot_id}"))));
    }
    Ok((dir, meta))
}

fn starters_for(template_id: &str) -> Vec<Value> {
    let tpls = templates();
    let starters = tpls
        .iter()
        .find(|t| t.get("id").and_then(Value::as_str) == Some(template_id))
        .or_else(|| tpls.last())
        .and_then(|t| t.get("starters"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    starters
}

fn ok_flag(v: &Value) -> bool {
    v.get("ok") == Some(&json!(true))
}

fn api_err_message(v: &Value, fallback: &str) -> String {
    v.get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .or_else(|| v.get("error").and_then(Value::as_str))
        .unwrap_or(fallback)
        .to_string()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}\n…（已截断，完整内容见 Bot 详情）")
    }
}

fn upsert_worker_skill_list(skill_names: Option<&Vec<String>>) -> Option<Vec<String>> {
    skill_names.map(|list| list.iter().filter(|n| valid_safe_skill_dir(n)).cloned().collect())
}

async fn run_worker_background(
    kernel: Arc<Kernel>,
    _bot_id: String,
    bot_name: String,
    bot_role: String,
    bot_model: String,
    bot_dir_path: PathBuf,
    trace_sid: String,
    worker_id: String,
    inst_name: String,
    worker_session_id: String,
    wt_str: String,
    branch: String,
    base: String,
    is_git_worktree: bool,
    orig_repo: String,
    task: String,
    skill_names: Vec<String>,
) {
    let started = Instant::now();
    let model_opt = if bot_model.trim().is_empty() { None } else { Some(bot_model.clone()) };
    // 保留原生 solo 系统提示词（工具用法/流程/验证规范），SOUL.md 改为追加 system_extra：
    // 整段替换主提示词会让 Worker 只剩人格卡，不会正确使用工具与测试闭环。
    let soul_extra: String = std::fs::read_to_string(bot_dir_path.join("SOUL.md")).unwrap_or_default().chars().take(12000).collect();
    let profile = AgentProfile {
        role: if bot_role.trim().is_empty() { None } else { Some(bot_role.chars().take(1500).collect()) },
        model: model_opt,
        system_prompt_file: None,
        mode: Some("solo".into()),
        tools_allow: None,
        bash_allow: None,
        ..Default::default()
    };
    update_worker(&bot_dir_path, &worker_id, |w| {
        w["phase"] = json!("creating_instance");
    });

    let inst_res = tokio::task::spawn_blocking({
        let inst_name = inst_name.clone();
        let wt_str = wt_str.clone();
        move || crate::instances::create_instance_with_agent(Some(&inst_name), &wt_str, Some(&profile))
    })
    .await;

    let inst = match inst_res {
        Ok(Ok(v)) if v.get("ok").and_then(Value::as_bool).unwrap_or(true) => v,
        Ok(Ok(v)) => {
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, started.elapsed().as_millis() as u64, false, &api_err_message(&v, "创建 Worker 实例失败"), Some(&bot_dir_path)).await;
            return;
        }
        Ok(Err(e)) => {
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, started.elapsed().as_millis() as u64, false, &format!("创建 Worker 实例失败: {e}"), Some(&bot_dir_path)).await;
            return;
        }
        Err(e) => {
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, started.elapsed().as_millis() as u64, false, &format!("创建实例任务异常: {e}"), Some(&bot_dir_path)).await;
            return;
        }
    };
    let url = inst.get("url").and_then(Value::as_str).unwrap_or("").trim_end_matches('/').to_string();
    if url.is_empty() {
        finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, started.elapsed().as_millis() as u64, false, "创建实例返回缺少 url", Some(&bot_dir_path)).await;
        return;
    }
    update_worker(&bot_dir_path, &worker_id, |w| {
        w["url"] = json!(url);
        w["phase"] = json!("waiting_ready");
    });

    let mut ready = false;
    let mut last_probe_err = String::new();
    for _ in 0..30 {
        match http_json("GET", &format!("{url}/api/config"), None, &[], 2).await {
            Ok(_) => {
                ready = true;
                break;
            }
            Err(e) => last_probe_err = e,
        }
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    }
    if !ready {
        finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, started.elapsed().as_millis() as u64, false, &format!("子实例 30s 内未就绪: {last_probe_err}"), Some(&bot_dir_path)).await;
        return;
    }

    // SOUL 通过 system_extra 注入（保留原生主提示词）；记忆与专属技能正文随首条消息注入。
    let memory_txt = std::fs::read_to_string(bot_dir_path.join("MEMORY.md")).unwrap_or_default();
    let all_skills = bot_skill_list(&bot_dir_path, true);
    let mut skill_block = String::new();
    for sk in &all_skills {
        let name = sk.get("name").and_then(Value::as_str).unwrap_or("");
        if !skill_names.is_empty() && !skill_names.iter().any(|n| n == name) {
            continue;
        }
        if let Some(content) = sk.get("content").and_then(Value::as_str) {
            skill_block.push_str(&format!("\n### 技能 {name}\n{}\n", content.chars().take(6000).collect::<String>()));
            if skill_block.chars().count() > 18_000 {
                break;
            }
        }
    }
    let env_note = if is_git_worktree {
        format!("- 你在独立 git worktree 中执行，当前目录就是该工作树。\n- 分支：`{branch}`（起点：`{base}`）。\n- 直接在当前工作树修改文件并运行必要验证；不要 push 到远端，不要改动此工作树以外的文件。\n- 改动可留在工作区供用户检查 Diff；完成后按「修改摘要 / 变更文件 / 验证结果 / 遗留风险」汇报。")
    } else {
        format!("- 当前项目不是 Git 仓库，未创建 worktree；当前工作目录 `{wt_str}` 是独立草稿/中间产物目录。\n- 原项目目录是 `{orig_repo}`（跨目录读写已自动放行）：修改项目文件请直接改该目录下的文件并先备份关键文件；新建中间产物放在当前草稿目录。不要执行 git push。\n- 完成后按「修改摘要 / 变更文件 / 验证结果 / 遗留风险」汇报。")
    };
    let mut full_message = format!("{task}\n\n---\n[隔离执行环境说明]\n{env_note}");
    if !memory_txt.trim().is_empty() {
        full_message.push_str(&format!("\n\n[Bot 长期记忆参考]\n{}", memory_txt.chars().take(8000).collect::<String>()));
    }
    if !skill_block.is_empty() {
        full_message.push_str(&format!("\n\n[此 Bot 专属技能指令（按需遵循）]\n{skill_block}"));
    }
    update_worker(&bot_dir_path, &worker_id, |w| {
        w["phase"] = json!("executing");
    });
    let body = json!({
        "session_id": worker_session_id,
        "message": full_message,
        "system_extra": soul_extra,
        "agent_preset": "standard"
    });
    let call_res = http_json("POST", &format!("{url}/api/chat"), Some(&body), &[], 1800).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match call_res {
        Ok(v) if ok_flag(&v) || v.get("answer").is_some() => {
            let ans = v.get("answer").map(|a| a.as_str().map(str::to_string).unwrap_or_else(|| a.to_string())).unwrap_or_else(|| v.to_string());
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, elapsed_ms, true, &ans, Some(&bot_dir_path)).await;
        }
        Ok(v) => {
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, elapsed_ms, false, &api_err_message(&v, "Worker 执行返回失败"), Some(&bot_dir_path)).await;
        }
        Err(e) => {
            finish_worker(&kernel, &bot_dir_path, &trace_sid, &worker_id, &bot_name, elapsed_ms, false, &e, Some(&bot_dir_path)).await;
        }
    }
}

async fn finish_worker(
    kernel: &Arc<Kernel>,
    dir: &Path,
    trace_sid: &str,
    worker_id: &str,
    bot_name: &str,
    elapsed_ms: u64,
    ok: bool,
    raw_result: &str,
    _ctx: Option<&Path>,
) {
    let was_stopped = {
        let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
        read_workers(dir).iter().any(|w| w.get("worker_id").and_then(Value::as_str) == Some(worker_id) && w.get("status").and_then(Value::as_str) == Some("stopped"))
    };
    let display = truncate_chars(raw_result, 12_000);
    if !was_stopped {
        update_worker(dir, worker_id, |w| {
            w["status"] = json!(if ok { "done" } else { "failed" });
            w["phase"] = json!("finished");
            w["result"] = json!(raw_result);
            w["finished_at"] = json!(now_ms());
            w["ms"] = json!(elapsed_ms);
        });
    }
    let result_summary = if ok { display.clone() } else { format!("Worker 执行未完成：{display}") };
    let events = json!([
        {
            "type": "tool_result",
            "id": worker_id,
            "round": 1,
            "name": "bot_worker",
            "ok": ok,
            "result_truncated": truncate_chars(raw_result, 4000),
            "ms": elapsed_ms
        },
        {
            "type": "agent_call",
            "agent": format!("{bot_name} · Worker"),
            "answer": result_summary,
            "elapsed_ms": elapsed_ms
        }
    ]);
    if let Err(e) = trace_append(kernel, trace_sid, events).await {
        tracing::warn!(bot_session = %trace_sid, worker_id = %worker_id, "Worker trace 回写失败: {e}");
    }
}

pub async fn route(kernel: &Arc<Kernel>, method: &str, route: &str, query: &str, body: &[u8]) -> Option<(u16, Value)> {
    if route != "/api/bots" && !route.starts_with("/api/bots/") {
        return None;
    }
    let req: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(body).unwrap_or(Value::Null) };
    let k = kernel.clone();

    match (method, route) {
        ("GET", "/api/bots") => {
            let mut bots = Vec::new();
            let root = ext_util::bots_root();
            if let Ok(rd) = std::fs::read_dir(root) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let dir_name = entry.file_name().to_string_lossy().into_owned();
                    if !valid_bot_id(&dir_name) {
                        continue;
                    }
                    let meta = read_json(&p.join("bot.json"));
                    if meta.is_object() {
                        bots.push(bot_summary(&p, meta));
                    }
                }
            }
            bots.sort_by(|a, b| {
                b.get("created_at").and_then(Value::as_u64).unwrap_or(0).cmp(&a.get("created_at").and_then(Value::as_u64).unwrap_or(0))
            });
            return Some((200, json!({"ok": true, "bots": bots})));
        }
        ("GET", "/api/bots/templates") => {
            return Some((200, json!({"ok": true, "templates": templates()})));
        }
        ("POST", "/api/bots/create") => {
            let name = req.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if name.is_empty() {
                return Some((400, err("K400", "Bot 名称不能为空")));
            }
            if name.chars().count() > 80 {
                return Some((400, err("K400", "Bot 名称过长（最多 80 字符）")));
            }
            let tpl_id = req.get("template").and_then(Value::as_str).unwrap_or("blank").trim();
            let tpl_id = if tpl_id.is_empty() { "blank" } else { tpl_id };
            let tpls = templates();
            let Some(tpl) = tpls.into_iter().find(|t| t.get("id").and_then(Value::as_str) == Some(tpl_id)) else {
                return Some((400, err("K400", format!("未知模板: {tpl_id}"))));
            };
            let pick_str = |key: &str, default: &str| -> String {
                req.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(default).to_string()
            };
            let avatar = pick_str("avatar", tpl.get("avatar").and_then(Value::as_str).unwrap_or("🤖"));
            let color = pick_str("color", tpl.get("color").and_then(Value::as_str).unwrap_or("#c26a45"));
            let role = pick_str("role", tpl.get("role").and_then(Value::as_str).unwrap_or(""));
            let model = req.get("model").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let soul = req.get("soul").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or(tpl.get("soul").and_then(Value::as_str).unwrap_or("")).to_string();
            let description = tpl.get("description").and_then(Value::as_str).unwrap_or("").to_string();

            let (bot_id, dir) = loop {
                let id = format!("b-{}", rand_hex(4));
                if let Some(p) = bot_dir(&id).filter(|p| !p.exists()) {
                    break (id, p);
                }
            };
            let home_session = format!("bot-{bot_id}");
            let now = now_ms();
            let meta = json!({
                "id": bot_id,
                "name": name,
                "avatar": avatar,
                "color": color,
                "role": role,
                "description": description,
                "template": tpl_id,
                "model": model,
                "home_session": home_session,
                "created_at": now,
                "updated_at": now,
            });

            let create_res = (|| -> Result<(), String> {
                ext_util::ensure_dir(&dir.join("skills"))?;
                write_json(&dir.join("bot.json"), &meta)?;
                atomic_write(&dir.join("SOUL.md"), soul.as_bytes())?;
                let seed = tpl.get("memory_seed").and_then(Value::as_str).unwrap_or(DEFAULT_MEMORY);
                atomic_write(&dir.join("MEMORY.md"), seed.as_bytes())?;
                save_workers(&dir, &[])?;
                if let Some(skills) = tpl.get("skills").and_then(Value::as_array) {
                    for sk in skills {
                        let sk_name = sk.get("name").and_then(Value::as_str).unwrap_or("");
                        if !valid_skill_name(sk_name) {
                            continue;
                        }
                        let sk_desc = sk.get("description").and_then(Value::as_str).unwrap_or("");
                        let sk_body = sk.get("content").and_then(Value::as_str).unwrap_or("");
                        let sk_dir = dir.join("skills").join(sk_name);
                        ext_util::ensure_dir(&sk_dir)?;
                        atomic_write(&sk_dir.join("SKILL.md"), render_skill_file(sk_name, sk_desc, sk_body).as_bytes())?;
                    }
                }
                Ok(())
            })();
            if let Err(e) = create_res {
                let _ = std::fs::remove_dir_all(&dir);
                return Some((500, err("K500", e)));
            }
            let home_title = format!("{name} · Home");
            topics::record_session(&home_session, &json!({"kind": "bot", "bot_id": bot_id, "title": home_title}));
            index_bot_session(&home_session, &bot_id);
            let full = bot_summary(&dir, meta);
            return Some((200, json!({"ok": true, "bot": full})));
        }
        ("POST", "/api/bots/update") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, mut meta)) = load_bot(bot_id) else {
                let code = if valid_bot_id(bot_id) { 404 } else { 400 };
                return Some((code, err(if code == 404 { "K404" } else { "K400" }, "Bot 不存在或 bot_id 不合法")));
            };
            let old_name = meta.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let mut new_name = old_name.clone();
            {
                let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
                let Some(obj) = meta.as_object_mut() else {
                    return Some((500, err("K500", "bot.json 格式异常")));
                };
                for key in ["model", "avatar", "color", "role"] {
                    if let Some(s) = req.get(key).and_then(Value::as_str) {
                        obj.insert(key.into(), json!(s.trim()));
                    }
                }
                if let Some(s) = req.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    if s.chars().count() > 80 {
                        return Some((400, err("K400", "Bot 名称过长（最多 80 字符）")));
                    }
                    obj.insert("name".into(), json!(s));
                    new_name = s.to_string();
                }
                obj.insert("updated_at".into(), json!(now_ms()));
                if let Err(e) = write_json(&dir.join("bot.json"), &meta) {
                    return Some((500, err("K500", e)));
                }
            }
            if let Some(soul) = req.get("soul").and_then(Value::as_str) {
                if let Err(e) = atomic_write(&dir.join("SOUL.md"), soul.as_bytes()) {
                    return Some((500, err("K500", e)));
                }
            }
            if let Some(mem) = req.get("memory").and_then(Value::as_str) {
                if let Err(e) = write_memory_with_backup(&dir, mem) {
                    return Some((500, err("K500", e)));
                }
            }
            if new_name != old_name {
                let home = meta.get("home_session").and_then(Value::as_str).unwrap_or("").to_string();
                if !home.is_empty() {
                    topics::record_session(&home, &json!({"title": format!("{new_name} · Home"), "kind": "bot", "bot_id": bot_id}));
                    let _ = dispatch(&k, "memory", json!({"op": "rename", "session_id": home, "title": format!("{new_name} · Home")})).await;
                }
            }
            return Some((200, json!({"ok": true})));
        }
        ("POST", "/api/bots/memory/undo") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
            return match undo_memory_in_dir(&dir) {
                Ok(memory) => Some((200, json!({"ok": true, "memory": memory, "has_memory_backup": true, "undo_safety_copy": ".bak2"}))),
                Err(e) => Some((400, err("K400", e))),
            };
        }
        ("POST", "/api/bots/memory/consolidate") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let Ok((dir, meta)) = load_bot(&bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let home = meta.get("home_session").and_then(Value::as_str).unwrap_or("");
            let sid = req.get("session_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(home).to_string();
            if !valid_bot_session(&sid, &bot_id, home) {
                return Some((400, err("K400", "session_id 不属于该 Bot 或已归档")));
            }
            let mem_resp = dispatch(&k, "memory", json!({"op": "get", "session_id": sid, "limit": 60})).await;
            let mut transcript = String::new();
            if let Some(msgs) = mem_resp.get("messages").and_then(Value::as_array) {
                for m in msgs {
                    let role = m.get("role").and_then(Value::as_str).unwrap_or("");
                    if role != "user" && role != "assistant" {
                        continue;
                    }
                    let text = m.get("content").and_then(Value::as_str).unwrap_or("").trim();
                    if text.is_empty() {
                        continue;
                    }
                    transcript.push_str(&format!("{}：{}\n\n", if role == "user" { "用户" } else { "助手" }, text.chars().take(2000).collect::<String>()));
                }
            }
            if transcript.chars().count() > 24_000 {
                let chars: Vec<char> = transcript.chars().collect();
                transcript = chars[chars.len().saturating_sub(20_000)..].iter().collect();
            }
            let short_bot: String = bot_id.chars().take(20).collect();
            let sum_sid = format!("memsum-{}-{}", short_bot, rand_hex(3));
            let prompt = format!(
                "你是长期记忆整理助手。请从下面 Bot「{}」的对话记录中提炼值得长期保留的增量信息：用户偏好、已确认决策、重要事实、长期约束与待跟进承诺。\n\n要求：\n1. 只输出简洁 Markdown 要点列表（可按 `## 用户偏好` / `## 已确认决策` / `## 重要事实` 分组，无内容的组省略），总字数严格控制在 1200 字内。\n2. 不要复述寒暄、临时过程噪音或一次性命令输出；与已有记忆重复的内容尽量省略。\n3. 不要写客套话、前言或代码围栏，不要声称自己修改了文件。\n\n已有长期记忆末尾参考（避免重复）：\n{}\n\n---\n对话记录：\n{}",
                meta.get("name").and_then(Value::as_str).unwrap_or(&bot_id),
                std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default().chars().take(2500).collect::<String>(),
                if transcript.trim().is_empty() { "（该会话暂无文字对话记录）" } else { transcript.as_str() }
            );
            let sum_resp = dispatch(&k, "agent-loop", json!({"op": "chat", "session_id": sum_sid, "user_text": prompt, "context_mode": "none"})).await;
            if !ok_flag(&sum_resp) {
                return Some((502, err("K502", format!("记忆提炼失败：{}", api_err_message(&sum_resp, "agent-loop 未返回 ok")))));
            }
            let mut added = sum_resp.get("answer").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if added.starts_with("```") && added.ends_with("```") {
                let inner: Vec<&str> = added.lines().skip(1).collect();
                if let Some(last) = inner.last() {
                    if last.trim() == "```" {
                        added = inner[..inner.len() - 1].join("\n").trim().to_string();
                    }
                }
            }
            if added.is_empty() {
                return Some((502, err("K502", "记忆提炼返回为空，未修改 MEMORY.md")));
            }
            let section = format!("\n\n## 整理于 {}\n\n{}\n", civil_utc(now_ms()), added);
            let mut next = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_else(|_| DEFAULT_MEMORY.to_string());
            if !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str(&section);
            if let Err(e) = write_memory_with_backup(&dir, &next) {
                return Some((500, err("K500", e)));
            }
            return Some((200, json!({"ok": true, "added": section.trim(), "memory": next, "has_memory_backup": true})));
        }
        ("POST", "/api/bots/skill/save") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let name = match normalize_skill_name(req.get("name").and_then(Value::as_str).unwrap_or("")) {
                Ok(n) => n,
                Err(e) => return Some((400, err("K400", e))),
            };
            let desc = req.get("description").and_then(Value::as_str).unwrap_or("");
            let content = req.get("content").and_then(Value::as_str).unwrap_or("");
            let file_text = render_skill_file(&name, desc, content);
            let sk_dir = dir.join("skills").join(&name);
            if let Err(e) = ext_util::ensure_dir(&sk_dir).and_then(|_| atomic_write(&sk_dir.join("SKILL.md"), file_text.as_bytes())) {
                return Some((500, err("K500", e)));
            }
            let skill_desc = skill_desc_from_text(&file_text);
            return Some((200, json!({"ok": true, "skill": {"name": name, "description": skill_desc, "content": file_text}})));
        }
        ("POST", "/api/bots/skill/delete") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let raw_name = req.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if !valid_safe_skill_dir(raw_name) {
                return Some((400, err("K400", "技能名不合法")));
            }
            let sk_dir = dir.join("skills").join(raw_name);
            let file = sk_dir.join("SKILL.md");
            if !file.is_file() {
                return Some((404, err("K404", format!("技能不存在: {raw_name}"))));
            }
            if let Err(e) = std::fs::remove_file(&file) {
                return Some((500, err("K500", format!("删除技能文件失败: {e}"))));
            }
            // 仅尝试删除空目录；若用户还放了参考资料文件则保留目录，绝不递归删除。
            let _ = std::fs::remove_dir(&sk_dir);
            return Some((200, json!({"ok": true})));
        }
        ("POST", "/api/bots/skill/import") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let name = req.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if !valid_safe_skill_dir(name) {
                return Some((400, err("K400", "全局技能名只允许字母数字、`-`、`_` 和中文，不能含路径或 `..`")));
            }
            let pool_root = crate::config::skills_dir();
            let src = pool_root.join(name).join("SKILL.md");
            if !src.is_file() {
                return Some((404, err("K404", format!("全局技能池未找到 `{name}/SKILL.md`（目录：{}）", pool_root.display()))));
            }
            if let (Ok(canon_root), Ok(canon_src)) = (pool_root.canonicalize(), src.canonicalize()) {
                if !canon_src.starts_with(&canon_root) {
                    return Some((400, err("K400", "技能路径越界")));
                }
            }
            let raw = match std::fs::read_to_string(&src) {
                Ok(t) => t,
                Err(e) => return Some((500, err("K500", format!("读取全局技能失败: {e}")))),
            };
            let desc = skill_desc_from_text(&raw);
            let text = render_skill_file(name, &desc, &raw);
            let dest_dir = dir.join("skills").join(name);
            if let Err(e) = ext_util::ensure_dir(&dest_dir).and_then(|_| atomic_write(&dest_dir.join("SKILL.md"), text.as_bytes())) {
                return Some((500, err("K500", e)));
            }
            return Some((200, json!({"ok": true, "skill": {"name": name, "description": skill_desc_from_text(&text), "content": text}})));
        }
        ("POST", "/api/bots/chat/new") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((_dir, _meta)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let title = req.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(80).collect::<String>()).unwrap_or_else(|| format!("独立对话 · {}", civil_utc(now_ms()).chars().skip(11).take(5).collect::<String>()));
            let sid = format!("botc-{}", rand_hex(4));
            topics::record_session(&sid, &json!({"kind": "bot", "bot_id": bot_id, "title": title}));
            index_bot_session(&sid, &bot_id);
            return Some((200, json!({"ok": true, "session_id": sid, "title": title})));
        }
        ("POST", "/api/bots/chat/close") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((_dir, meta)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let sid = req.get("session_id").and_then(Value::as_str).unwrap_or("").trim();
            let home = meta.get("home_session").and_then(Value::as_str).unwrap_or("");
            if !valid_bot_session(sid, bot_id, home) {
                return Some((400, err("K400", "session_id 不属于该 Bot 或已归档")));
            }
            if sid == home {
                return Some((400, err("K400", "Home Chat 是 Bot 主会话，不能关闭；可新建独立对话")));
            }
            let resp = dispatch(&k, "memory", json!({"op": "archive", "session_id": sid})).await;
            if !ok_flag(&resp) {
                return Some((502, err("K502", api_err_message(&resp, "归档会话失败"))));
            }
            topics::record_session(sid, &json!({"archived": true, "closed": true, "bot_id": bot_id}));
            return Some((200, json!({"ok": true, "archived": true})));
        }
        ("GET", "/api/bots/workers") => {
            let q = parse_query(query);
            let bot_id = q.get("bot_id").map(String::as_str).unwrap_or("");
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let mut workers = read_workers(&dir);
            workers.sort_by(|a, b| b.get("created_at").and_then(Value::as_u64).unwrap_or(0).cmp(&a.get("created_at").and_then(Value::as_u64).unwrap_or(0)));
            return Some((200, json!({"ok": true, "workers": workers})));
        }
        ("POST", "/api/bots/worker/start") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, meta)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let task = req.get("task").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if task.is_empty() {
                return Some((400, err("K400", "Worker 任务内容不能为空")));
            }
            let home = meta.get("home_session").and_then(Value::as_str).unwrap_or("").to_string();
            let trace_sid = req.get("session_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| home.clone());
            if !valid_bot_session(&trace_sid, bot_id, &home) {
                return Some((400, err("K400", "回写会话 session_id 不属于该 Bot")));
            }
            let repo = req.get("repo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(ext_util::workspace);
            if !repo.is_dir() {
                return Some((400, err("K400", format!("仓库目录不存在: {}", repo.display()))));
            }
            let repo = repo.canonicalize().unwrap_or(repo);
            let base = req.get("base").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("HEAD").to_string();
            if base.starts_with('-') || base.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Some((400, err("K400", "base 分支/提交参数不合法")));
            }
            let git_bin = ext_util::command_path("git").await.unwrap_or_else(|| "git".to_string());
            let rev_args = vec!["-C".to_string(), repo.to_string_lossy().into_owned(), "rev-parse".into(), "--is-inside-work-tree".into()];
            let check = run_proc(&git_bin, &rev_args, None, &[], 20).await;
            let is_git_repo = check.ok && check.stdout.trim() == "true";

            let branch = format!("bot/{bot_id}/{}", rand_hex(3));
            let slug = branch.replace('/', "-");
            let parent = repo.parent().unwrap_or_else(|| Path::new("."));
            let repo_name = repo.file_name().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "repo".into());
            let mut is_git_worktree = false;
            let wt_str = if is_git_repo {
                let wt_path = parent.join(format!("{repo_name}-botwork")).join(&slug);
                let wt_args = vec![
                    "-C".into(),
                    repo.to_string_lossy().into_owned(),
                    "worktree".into(),
                    "add".into(),
                    "--no-track".into(),
                    "-b".into(),
                    branch.clone(),
                    wt_path.to_string_lossy().into_owned(),
                    base.clone(),
                ];
                let add_out = run_proc(&git_bin, &wt_args, None, &[], 120).await;
                if !add_out.ok {
                    let detail = if add_out.stderr.trim().is_empty() { add_out.error.unwrap_or_else(|| add_out.stdout) } else { add_out.stderr };
                    return Some((502, err("K502", format!("创建隔离 git worktree 失败: {}", detail.trim()))));
                }
                let wt_path = wt_path.canonicalize().unwrap_or(wt_path);
                is_git_worktree = true;
                wt_path.to_string_lossy().into_owned()
            } else {
                // 非 Git 目录（如资料/文档目录）：不再直接 400 拒绝，落到独立任务目录并在提示词中说明。
                let dir = parent.join(format!("{repo_name}-botwork")).join(&slug);
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    return Some((500, err("K500", format!("创建非 Git 任务目录失败 {}: {e}", dir.display()))));
                }
                dir.canonicalize().unwrap_or(dir).to_string_lossy().into_owned()
            };
            let worker_id = format!("wk-{}", rand_hex(5));
            let inst_name = format!("wk-{}", rand_hex(5));
            let worker_session_id = format!("wk-{worker_id}");
            let skill_names: Vec<String> = req.get("skill_names").and_then(Value::as_array).map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect()).and_then(|v: Vec<String>| upsert_worker_skill_list(Some(&v))).unwrap_or_default();

            let record = json!({
                "worker_id": worker_id,
                "bot_id": bot_id,
                "task": task,
                "repo": repo.to_string_lossy(),
                "base": base,
                "branch": branch,
                "path": wt_str,
                "worktree_path": wt_str,
                "is_git_worktree": is_git_worktree,
                "status": "running",
                "phase": "starting",
                "instance_name": inst_name,
                "session_id": worker_session_id,
                "bot_session": trace_sid,
                "skill_names": skill_names,
                "created_at": now_ms(),
                "started_at": now_ms(),
                "finished_at": Value::Null,
                "result": Value::Null,
                "ms": Value::Null,
                "url": Value::Null,
            });
            {
                let _guard = file_lock().lock().unwrap_or_else(|e| e.into_inner());
                let mut workers = read_workers(&dir);
                workers.push(record);
                // 最多保留最近 200 条历史（优先保留非运行记录尾部裁剪）。
                if workers.len() > 200 {
                    let drop_n = workers.len() - 200;
                    workers.drain(0..drop_n);
                }
                if let Err(e) = save_workers(&dir, &workers) {
                    return Some((500, err("K500", format!("写 workers.json 失败: {e}"))));
                }
            }

            let bot_name = meta.get("name").and_then(Value::as_str).unwrap_or("Bot").to_string();
            let env_label = if is_git_worktree { "隔离工作树" } else { "独立任务目录（非 Git 项目）" };
            let assistant_text = format!("🤖 已派出 Worker 在{env_label} `{wt_str}` 执行任务：\n\n> {}", task.chars().take(500).collect::<String>());
            let initial_events = json!([
                {"type": "tool_call", "id": worker_id, "round": 1, "name": "bot_worker", "args": {"task": task, "branch": branch, "path": wt_str}},
                {"type": "assistant", "answer": assistant_text}
            ]);
            if let Err(e) = trace_append(&k, &trace_sid, initial_events).await {
                tracing::warn!(bot_session = %trace_sid, "Worker 初始 trace 写入失败: {e}");
            }

            tokio::spawn(run_worker_background(
                k,
                bot_id.to_string(),
                bot_name,
                meta.get("role").and_then(Value::as_str).unwrap_or("").to_string(),
                meta.get("model").and_then(Value::as_str).unwrap_or("").to_string(),
                dir,
                trace_sid,
                worker_id.clone(),
                inst_name,
                worker_session_id,
                wt_str.clone(),
                branch.clone(),
                base,
                is_git_worktree,
                repo.to_string_lossy().into_owned(),
                task,
                skill_names,
            ));

            return Some((200, json!({
                "ok": true,
                "worker_id": worker_id,
                "branch": branch,
                "path": wt_str,
                "is_git_worktree": is_git_worktree,
                "status": "running",
                "note": format!("Worker 已在后台启动，完成后结果会自动回写到会话 {home}")
            })));
        }
        ("POST", "/api/bots/worker/stop") => {
            let bot_id = req.get("bot_id").and_then(Value::as_str).unwrap_or("").trim();
            let Ok((dir, _)) = load_bot(bot_id) else {
                return Some((400, err("K400", "Bot 不存在或 bot_id 不合法")));
            };
            let worker_id = req.get("worker_id").and_then(Value::as_str).unwrap_or("").trim();
            let record = read_workers(&dir).into_iter().find(|w| w.get("worker_id").and_then(Value::as_str) == Some(worker_id));
            let Some(record) = record else {
                return Some((404, err("K404", format!("Worker 不存在: {worker_id}"))));
            };
            let inst_name = record.get("instance_name").and_then(Value::as_str).unwrap_or("").to_string();
            let mut warning = Value::Null;
            if !inst_name.is_empty() {
                let stop_res = tokio::task::spawn_blocking(move || crate::instances::stop_instance(&inst_name)).await;
                match stop_res {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => warning = json!(format!("实例停止返回：{e}（可能已自行退出）")),
                    Err(e) => warning = json!(format!("停止任务异常：{e}")),
                }
            }
            update_worker(&dir, worker_id, |w| {
                w["status"] = json!("stopped");
                w["phase"] = json!("stopped");
                w["finished_at"] = json!(now_ms());
            });
            let path = record.get("path").and_then(Value::as_str).unwrap_or("").to_string();
            return Some((200, json!({
                "ok": true,
                "status": "stopped",
                "path": path,
                "warning": warning,
                "message": format!("已停止 Worker（工作树保留供检查 Diff）：{path}")
            })));
        }
        _ => {}
    }

    if method == "GET" {
        let q = parse_query(query);
        let path_tail = route.strip_prefix("/api/bots/").filter(|s| !s.is_empty() && !s.contains('/'));
        let bot_id = if route == "/api/bots/get" {
            q.get("id").map(String::as_str).unwrap_or("")
        } else if let Some(tail) = path_tail {
            tail
        } else {
            return Some((404, err("K404", format!("未知 Bot 接口: GET {route}"))));
        };
        let Ok((dir, meta)) = load_bot(bot_id) else {
            let code = if valid_bot_id(bot_id) { 404 } else { 400 };
            return Some((code, err(if code == 404 { "K404" } else { "K400" }, "Bot 不存在或 bot_id 不合法")));
        };
        let soul = std::fs::read_to_string(dir.join("SOUL.md")).unwrap_or_default();
        let memory = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default();
        let skills = bot_skill_list(&dir, true);
        let mut workers = read_workers(&dir);
        workers.sort_by(|a, b| b.get("created_at").and_then(Value::as_u64).unwrap_or(0).cmp(&a.get("created_at").and_then(Value::as_u64).unwrap_or(0)));
        let home_session = meta.get("home_session").and_then(Value::as_str).unwrap_or("");
        let chats = bot_chats(bot_id, home_session);
        let template_id = meta.get("template").and_then(Value::as_str).unwrap_or("blank").to_string();
        let summary = bot_summary(&dir, meta);
        return Some((200, json!({
            "ok": true,
            "bot": summary,
            "soul": soul,
            "memory": memory,
            "has_memory_backup": dir.join("MEMORY.md.bak").is_file(),
            "skills": skills,
            "chats": chats,
            "workers": workers,
            "starters": starters_for(&template_id)
        })));
    }

    Some((404, err("K404", format!("未知 Bot 接口: {method} {route}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_id_and_skill_name_rules() {
        assert!(valid_bot_id("b-1a2b3c4d"));
        assert!(valid_bot_id("Bot_01"));
        assert!(!valid_bot_id(""));
        assert!(!valid_bot_id("../x"));
        assert!(!valid_bot_id("a/b"));
        assert!(!valid_bot_id(&"x".repeat(65)));

        assert!(valid_skill_name("code-review"));
        assert!(valid_skill_name("tdd2"));
        assert!(!valid_skill_name(".."));
        assert!(!valid_skill_name("Code"));
        assert!(!valid_skill_name("a/b"));
        assert_eq!(normalize_skill_name("Code Review!!").unwrap(), "code-review");
        assert!(normalize_skill_name("../evil").is_err());
        assert!(normalize_skill_name("a/b").is_err());

        assert!(valid_safe_skill_dir("repo-explorer"));
        assert!(valid_safe_skill_dir("my_skill"));
        assert!(valid_safe_skill_dir("代码审查"));
        assert!(!valid_safe_skill_dir("../x"));
        assert!(!valid_safe_skill_dir("a/b"));
        assert!(!valid_safe_skill_dir("a\\b"));
        assert!(!valid_safe_skill_dir("a..b"));
    }

    #[test]
    fn templates_complete_with_soul_and_skill_frontmatter() {
        let list = templates();
        assert!(list.len() >= 6, "至少需要 6 个内置模板");
        for id in ["coder", "reviewer", "researcher", "ops", "writer", "blank"] {
            let t = list.iter().find(|t| t.get("id").and_then(Value::as_str) == Some(id)).unwrap_or_else(|| panic!("缺模板 {id}"));
            assert!(t.get("soul").and_then(Value::as_str).map(|s| s.trim().len() > 80).unwrap_or(false), "{id} soul 为空或过短");
            assert!(t.get("memory_seed").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false));
            assert!(t.get("starters").and_then(Value::as_array).map(|a| !a.is_empty()).unwrap_or(false));
            let skills = t.get("skills").and_then(Value::as_array).expect("skills 数组");
            assert!(!skills.is_empty(), "{id} 至少应有一个带 frontmatter 的技能");
            for sk in skills {
                let name = sk.get("name").and_then(Value::as_str).unwrap();
                let desc = sk.get("description").and_then(Value::as_str).unwrap();
                let content = sk.get("content").and_then(Value::as_str).unwrap();
                assert!(valid_skill_name(name), "模板技能名不合法: {name}");
                assert!(content.starts_with("---\n"), "技能 {name} 缺少 frontmatter");
                assert_eq!(split_frontmatter(content).0.as_deref(), Some(name));
                assert!(!desc.is_empty());
                assert!(split_frontmatter(content).2.contains("##"), "技能 {name} 正文缺少步骤或输出格式");
            }
        }
    }

    #[test]
    fn memory_backup_and_undo_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("rsi-bot-mem-test-{}-{}", std::process::id(), rand_hex(3)));
        std::fs::create_dir_all(&tmp).unwrap();
        let original = "# 长期记忆\n\n初始内容\n";
        atomic_write(&tmp.join("MEMORY.md"), original.as_bytes()).unwrap();
        assert!(undo_memory_in_dir(&tmp).is_err(), "无备份时 undo 必须失败");

        let v1 = "# 长期记忆\n\n第一次修改\n";
        write_memory_with_backup(&tmp, v1).unwrap();
        assert_eq!(std::fs::read_to_string(tmp.join("MEMORY.md.bak")).unwrap(), original);
        assert_eq!(std::fs::read_to_string(tmp.join("MEMORY.md")).unwrap(), v1);

        let restored = undo_memory_in_dir(&tmp).unwrap();
        assert_eq!(restored, original);
        assert_eq!(std::fs::read_to_string(tmp.join("MEMORY.md")).unwrap(), original);
        assert_eq!(std::fs::read_to_string(tmp.join("MEMORY.md.bak2")).unwrap(), v1, "undo 前当前内容应存到 .bak2 防丢失");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn skill_frontmatter_is_normalized_not_duplicated() {
        let raw = "---\nname: old-name\ndescription: 旧描述\n---\n\n## 正文\n内容\n";
        let out = render_skill_file("new-name", "新描述", raw);
        assert!(out.starts_with("---\nname: new-name\ndescription: 新描述\n---\n"));
        assert_eq!(out.matches("\nname:").count(), 1);
        assert!(out.contains("## 正文"));
        let generated = render_skill_file("plain-skill", "纯文本", "# 标题\n正文");
        assert!(generated.starts_with("---\nname: plain-skill\ndescription: 纯文本\n---\n"));
    }
}
