# LastKV 对 rsi-agent 有什么可借鉴、什么明确不能借

> 调研任务 T-20261231-08 ｜ 纯文档，不含代码改动 ｜ 结论：**结构可借，代码不可搬**

---

## 一、来源与核实（我实际读过的两个页面）

| 页面 | URL |
|---|---|
| GitHub 仓库 / README | https://github.com/Zefan-Cai/LastKV |
| 作者博客（技术报告式说明） | https://zefancai.com/en/blog/lastkv/ |

标题与作者：GitHub 页题名 `GitHub - Zefan-Cai/LastKV`，作者 **Zefan Cai**（`Zefan-Cai`）；
博客题名 **《Last Layer KV Cache is All You Need》**，发布时间 2026-12-16，副标题自述
"Open-source release · December 2026"。

原文关于它**是什么**（带引）：

> "**LastKV** is a unified PyTorch + Triton library for **1-layer shared KV cache** inference
> and training across three generative modalities"

三类场景（原文枚举）：3D Novel-View Synthesis（`LastKV-NVS`，`24L → 1L`，184.8M）、
Autoregressive Video Generation（`LastKV-H3`，`50L → 1L`，33.12B）、
Language & Multimodal Models（`RecurrentLastKV` / `FastRecurrentLastKV`、`retrofit_hf_causal_lm`、
`LastKV-Qwen4-Preview` `10L → 1L`）。发布四个 HF 权重：
`LastKV-Qwen4-Preview`、`LastKV-H3`、`LastKV-NVS-DL3DV`、`LastKV-NVS-Objaverse`。

机制原文（核心一句）：

> "Once a chunk finishes all L layers, only its **last-layer KV** is committed to the shared
> history—and every layer of every subsequent chunk attends to that single history."

代价原文（同等重要，别只抄收益）：

> "At a chunk boundary after T tokens, persistent cache drops from L · T entries to
> T + (L − 1)C"

作者自己列的三条 tradeoff（我逐字抄下，作为「不可借」的官方依据）：

> "**Requires training or adaptation.** LastKV is an architectural change, not a zero-shot
> inference toggle."

> "**Attention stays O(T²).** Shrinking cached layers by 10×–50× removes the HBM capacity wall,
> not the quadratic sequence cost of dense attention."

> "Backpropagating through chunk boundaries retains or recomputes activations across chunks;
> the 1/L bound applies to persistent inference KV, not training activation memory..."

结论先定：**LastKV 不能当代码搬**。它是**架构级改动**（要重训/适配权重）、依赖 Triton 与
Hopper/CUDA Graph 自定义 kernel、权重是别的模型的——和 rsi-agent（Rust host + Python
scripts + 文本类记忆/上下文）在硬件、语言、数据形态三个层面都不接壤。它的 benchmark
数字（`167.7 FPS`、`833.2 tok/s @1M`、`24.0× KV`、`41.0× KV`、"95.5% retention"等）
**都是 H100 80GB 上的模型吞吐/显存数字，不能转换成 rsi-agent 的收益预期**。

但它有三条**结构级隐喻**值得借。下面每条都给出 rsi-agent 侧的落点。

---

## 二、可借一：**所有层只读一份历史 KV** → 定「一份 canonical 历史 + 派生视图只读」

LastKV 的结构实质：历史**不再每层各存一份**，而是真源只有一份（末层 KV），其余层全部
去读它；由此消掉了「多份副本之间必须同步」这个必然漂移的问题。

rsi-agent 现在的处境正相反——**事实源有五份**：

| 载体 | 性质 | 谁写 |
|---|---|---|
| `.rsi/memory/traces/*.jsonl` | 全量原文、append-only | 系统（agent-loop trace） |
| `.rsi/memory/L2/<YYYYMMDD>.md` | 一天的摘要 | `scripts/memory_consolidate.py build`（确定性重算） |
| `.rsi/memory/L3/index.json` + `recent.md` | 时间轴 | 同上 |
| `.rsi/profile.json` | 跨会话结论（用户习惯/模型脾气/约定） | `scripts/profile.py section-add|note` |
| `.rsi/board.json` | 任务/灵感账本 | `scripts/board.py task-upsert` |
| `PLAN.md`（各仓库） | 项目级计划 | 人/agent 手写 |

它们之间靠「摘要 / 蒸馏」人工同步，**必然漂移**：改了 profile 不改 L2，改了 board 不改 PLAN——
这跟「每层各存一份 KV、指望它们一致」是同一个病。

**可借的做法（落点）**：
1. 明写一条规则：**canonical 历史只有 `traces/*.jsonl` 一份**，其余全是**派生视图**，
   派生视图**只读**（不许手改正文），每个视图在文件头标注「本次由什么重生成」。
   `scripts/memory_consolidate.py` 已经是这个思路（模块文档里写明 L1→L2→L3 分工、
   「L2 与画像并列而不合并」、确定性幂等），**把同一条纪律推广到 `profile.json` 与
   board 的 `digest`**：`board.py digest` 已经从 board 派生摘要，应当被声明为派生视图而非第二真源。
2. 每个派生视图写「生成者 + 可重放的命令」（如 `python scripts/memory_consolidate.py build`），
   这样任何一份视图都能被判为「过期」而不是「不一致」。

一句话：**借的是「唯一真源 + 只读派生」这条结构约束，不是 KV cache 这个实现。**

---

## 三、可借二：**Teacher 用全量 KV、Student 只读 1 份** → 压缩要走蒸馏，不走截断，并把失真做成指标

LastKV 的 retrofit 路线就是这个结构：同一个模型，`force_full_kv=True` 当**教师**产出全量
logits，`force_full_kv=False` 当**学生**只读 1 份 KV，用 `DeepChunkKLDistillLoss` 把教师
压到学生。原文代码即此（README 第 4 节）：

> `t_logits = model(input_ids, force_full_kv=True, return_logits=True)["logits"]`
> `s_logits = model(input_ids, force_full_kv=False, return_logits=True)["logits"]`

作者还做了消融，说明「反馈」才是质量来源：

> "Removing recurrence—handing the final target the exact same last-layer KV without feeding it
> back while building context—causes long-context retrieval and 3D view synthesis quality to
> drop sharply."

**映射到 rsi-agent 的上下文压缩**（落点 `runtime/crates/agent-loop/src/compaction.rs`）：

- 现状：`compaction.rs` 有两条路——LLM 摘要（`SUMMARY_PROMPT`，按
  `SUMMARY_SECTION_WEIGHTS = [PENDING 40, VERIFIED FACTS 25, FILES & LOCATIONS 12,
  CHANGES MADE 8, COMMANDS & RESULTS 8, REJECTED PATHS 7]` 分节）与**兜底截断**
  （`fallback_trim`）。**截断不可逆、丢信息**，这正是 LastKV「零样本 toggle 不行、必须
  蒸馏」的反面教材。
- 该借的：压缩**只能从全量会话蒸出摘要**（教师=全量 history，学生=摘要），截断只允许作为
  明确标注的降级路径（`fallback_marker` 已经在做标记，方向是对的，但要进指标）。
- **真空缺**：我们**没有「压缩比 / 失真」这个指标**。现成最接近的是
  `scripts/e7_fidelity.py`，它已经算了 `compaction_events`、`tokens_before`、
  `summary_chars`、`ratio`（最坏压缩 `tokens_before → summary_chars`，`:1`）与
  `fidelity_pct`（events 载荷 / traces 载荷）。**要补的是把「压缩比 + 失真」从论文脚本
  提升为 agent-loop 自带口径**（每次 compaction 落 `tokens_before / kept / first_kept /
  len(summary) / 是否 fallback`，见 `e7_fidelity.py` 已在读的字段），并设阈值报警。
  这一步没有任何 GPU，纯文本统计——可以借。

---

## 四、可借三：**O(1) 环形缓冲 + `sliding_1c` + `local_sink`** → 常驻 ring + 滑动摘要 + 保住 sink

LastKV 的推理侧结构三件套（README 分别出现在 LLM quickstart 与 video trainer 里）：

> `prev_chunk_mode="sliding_1c"` ／ `O(1)` ring-buffer decode：
> "# O(1) ring-buffer incremental generation" `gen, _ = fast.fast_generate(prompt_ids, max_new_tokens=64)`
> ／ `local_prev`, `local_sink`（Hybrid Forcing trainer 的参数名）

`sliding_1c` = 只保留**一个 chunk 窗口**的 per-layer KV（边界 chunk 靠 `local_prev` 混合）；
`local_sink` = **显式留一个不参与滑动的锚**，防止「开头的定义被窗口挤出去」。
这正是长上下文里最经典的失败模式：**窗口滑动把最初的目标句挤掉了**。

**映射到 rsi-agent 的压缩窗口**（落点同上，`compaction.rs`）：

- 现在保留窗口由 `KEEP_BUDGET_PCT = 15`（保留尾部 = 预算的 15%）决定，切点由
  `align_split_to_group` 对齐，`split` 之前全部进摘要。
- **实测缺 sink**：在 `runtime/crates/agent-loop/src/compaction.rs` 里搜
  `sink|anchor|first_user|原始目标` —— **0 命中**。也就是说，**首轮任务定义句没有任何
  机制保证不被摘要掉**，这正是「压缩后 agent 忘了最初目标」的成因。
- 可借的做法（两条，都不碰硬件）：
  1. **常驻 ring**：固定“最近 N 轮（按轮不是按 token）”明文保留，与摘要解耦；
  2. **显式 sink**：把**首轮 user 消息（任务定义）/ 任务卡的 `goal` + `acceptance`**
     钉为不可压缩锚点，每轮压缩时原样重贴，永不进摘要、永不进 `fallback_trim`
     的裁剪范围。这与 LastKV 的 `local_sink` 是同一个结构承诺：**滑动的部分滑动，
     锚定的部分绝不滑动。**

---

## 五、明确「不做」清单

1. **不把 LastKV 引入任何推理/训练路径**。理由：它自己的 tradeoff 就写着
   "an architectural change, not a zero-shot inference toggle"——要重训权重；我们
   既没有 GPU 训练栈，也没有对应权重。
2. **不把它的 benchmark 数字当 rsi-agent 的收益预期**。`24.0× KV compression`、
   `41.0×`、`833.2 tok/s @1M`、`167.7 FPS`、`95.5% retention` 全部是 H100 80GB 上的
   模型显存/吞吐测量，与 rsi-agent（token 预算、上下文窗口、人机交互延迟）**不同量纲**，
   引用它们只会产出假预期。
3. **不引 GPU / Triton 依赖**。`pip install -e .` 带的是 PyTorch + Triton + Hopper
   自定义 kernel（`lastkv.ops`、`sliding_1c_kernels`、paged QSA、CUDA Graphs），
   与我们「Rust host + Python 脚本 + 文本记忆」的技术栈不接壤，引入即污染依赖图。
4. 附带一条：**不引入 vLLM overlay**（`lastkv-patch-vllm`）——那是模型服务侧的东西，
   rsi-agent 不跑模型权重。

---

## 六、一页速查

| LastKV 的结构 | rsi-agent 的对应病 | 可借动作 | 落点 |
|---|---|---|---|
| 历史只存一份 KV，全层共享 | 五个事实源互相漂移 | 唯一真源 = trace，其余只读派生 + 标生成者 | `scripts/memory_consolidate.py`、`scripts/profile.py`、`board.py digest` |
| Full-KV Teacher → 1-KV Student 蒸馏 | 压缩退化成截断、无失真指标 | 压缩只走蒸馏；补「压缩比/失真」指标 | `compaction.rs::SUMMARY_PROMPT/fallback_trim`、`scripts/e7_fidelity.py` |
| `O(1)` ring + `sliding_1c` + `local_sink` | 滑动窗口吃掉「最初目标句」 | 常驻 ring（最近 N 轮）+ 显式 sink（首轮目标/`goal`） | `compaction.rs`（`KEEP_BUDGET_PCT`、`align_split_to_group` 之上加 sink 锚点） |
| 架构级改动、需重训、GPU kernel | —— | **不做**：不入推理路径、不搬 benchmark、不引 GPU/Triton | —— |
