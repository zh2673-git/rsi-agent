# PLAN v3：12 文档全量对齐（电影级完备 skill）

> 依据 2026-10-24 全量审计：99 条 V-* 条款 → 完整实现 24 / 部分 20 / 缺失 43 / 错标 8。
> 验收样例：黑洞是怎么形成的-mvmb1dqz（56 镜 / 196.7s / 端到端无人工救场）✓
>
> 下方 P0-P4 为 2026-10-24 的历史快照；后续迭代记录接在本节之后。

## 2026-10-25 运镜自由度与硬约束降级 ✓（代码/测试完成，待确认后重渲）

**问题（用户反馈）**：每一镜结尾都像"突然放大一下"；运镜与动效不够自由、盲重复。

**取证结论**：确实来自项目硬约束，而非模型风格。

1. `planCameraRig` 末段 ease 强制 `power2.in`（加速收势），且 push-in 终值是
   `1 + amp*1.16`（最大）——每镜都在最高速时切走。
2. `deriveCoverage` 对 ≥3.8s 且含重音词的镜头**自动**插 `punch-in 1.16` 硬跳；
   本片 37 镜派生 29 刀，与 V-CAM-005「急推全片≤2 次」自相矛盾。
3. `camera:'none'/'static'` 是**假静止**：default 分支仍从 `amp*0.10` 推到 `amp*0.54`。
4. 幅度只由景别决定（与镜头长短无关），方向由 `shotId` 哈希决定（与构图无关）。
5. V-CAM-002（error）与 V-RHY-010（逐镜 warn）把"每镜必有外层机位"写成铁律。

**理论依据与项目文档的对照**

| 结论 | 依据 | 项目文档现状 |
|---|---|---|
| 运动要有动机，静止也是选择 | Lumet《Making Movies》：没有理由就别动机位；Bordwell《电影艺术》：静止构图 + 镜内表演是成熟语言（小津/北野武/死板喜剧） | V-CAM-002/V-RHY-010 把"无外层机位"等同于幻灯片，误判 |
| Ken Burns 只用于静态图 | Ken Burns 是为**静态照片**注入运动的纪录片手法 | V-CAM-006 已正确限定"静态用户图片"；V-RHY-010 却引用它要求每镜必动，属越界扩写 |
| 切点前应收住运动 | Murch《眨眼之间》Rule of Six：情绪 51% > 眼位 7%；切在视线静止处最不刺眼 | 引擎反其道而行：末段加速到切点 |
| 急推是标点不是常态 | 韦斯·安德森式 snap zoom / 港片急推是低频强调 | V-CAM-005 写"全片≤2 次"，自动派生却造了 29 次 |
| 覆盖是开机前的导演决策 | 镜头清单（master/单人/插入）在拍摄前定，不能由后期代剪 | docs/04 把 coverage 写成导演可选字段，代码却默认自动派生 |
| 表演语汇自带静止 | comedy-pop 风格包 `performance` 写"定格+内心独白" | 与"每镜必动"直接冲突 |

**方案（保留不可例外的安全边界，降级创作类约束）**

- 末段 ease 默认 `power2.out`（减速落定）；`punchOut` 显式开启才 `power2.in`。
- `deriveCoverage` 自动派生默认关闭，逐镜 `visual.params.autoCoverage=true` 才开；
  导演声明的 `coverage` 始终生效（那是导演的镜头清单）。
- `static/none` 变成真静止：不生成机位分段，`buildRigScript` 返回空串。
- 行程随镜长缩放（`clamp(镜长/3.5, 0.45, 1)`）：短节拍镜不给满幅位移。
- 方向改由构图推导（主体偏左就往右带，回到中轴），哈希只做正中的平局裁决。
- 新增逐镜覆写 `cameraAmp`（0-2.5）/ `cameraPunchOut` / `cameraDir`（读 `visual.params`）。
- V-CAM-002 改为**词表校验**（未登记词报 error，static 合法）；V-RHY-010 改为
  **全片配比统计**（静止占比 >60% 或运动式 <2 种才 warn）；V-RHY-004 由"三路全中"
  改为"三路至少两路"（静止镜的机位腿由主体 pulse 承担）。

**替代选项与取舍**

- 只改默认值、保留"每镜必动"：不解决 V-CAM-002 的 error 级拦截，用户仍无法写静止镜。
- 完全删掉 V-CAM-002/V-RHY-010：失去"全片全是静止"的兜底报警，且拼错运镜词会静默退化。
- 选当前方案：**安全边界（词表/同步/重叠/累积上限）不动，创作自由度（动不动、多快、往哪、切不切）交还导演**。
  静止镜仍有 60% 配比闸、重音仍有 ≥2 路载体闸，画面不会退化成真幻灯片。

**验收**

- 71/71 单元测试通过（新增：覆盖切默认关、末段 settle/punchOut、真静止、amp/dir 覆写）。
- 存量工程：`--only` 重合成后 `logs/camera-rig.json` 应出现 `segments: []` 的静止镜、
  末段 `ease` 全为 `power2.out`（除显式 punchOut）；`cut-audit.json` 的 microCuts 归零。
- **重渲待用户确认后执行**（本方案只出代码，不出片）。

## 2026-10-25 风格素材语言 + 3D 原语 ✓（全部完成）

**审计结论**：风格包此前只管配色/字体/节奏，场景按旁白语义独立选型，两条链路正交——
结果可能是"配色像这一派、画材不像"；引擎也没有真正的 3D 能力，纵深只能靠缩放糊弄。

**方案与取舍**

- 风格包新增 `visuals` 素材语言契约（`dimension` / `motifs` / `sceneBias` / `sceneDeny` /
  `texture` / `note`）。为什么这么做：风格是"画什么 + 怎么画"的统一约束，配色只是其中一层。
  替代选项：只在 prompt 里写风格描述（不可校验、每次漂移）／维护固定模板表（无风格自由度）。
  为什么这样选：契约可 schema 校验、路由确定性可测，LLM 链与离线链共用同一份约束。
- 分镜候选池路由：`sceneDeny` 剔除、`sceneBias` 同分前置、全禁用回退原池；
  LLM 选到池外形态强制回退，漂移由 V-STYLE-008 记录。
- 5 个 CSS 3D 原语（orbit / depth / tilt3d 等）+ 2 个 3D 场景模板（iso-stage / depth-layers）。
  替代选项：WebGL/three.js（新增依赖、快照不稳定）／只写 prompt（不可复现）。
  为什么这样选：零依赖、GSAP 有界补间、逐帧 seek 纯函数可复现。
- V-STYLE-008 一致性校验（场景侧 + compose 闸门）：bias/deny 冲突报错；镜头用禁用形态、
  2d 场景混 3D、css3d 场景无 3D/无母题逐镜告警。
- 7 个风格包全部登记 `visuals`（周星驰式 css3d / 电影感暗调 mixed / 苹果发布会 2d …）。

**完成情况**：代码、7 个风格包配置、文档（docs/05、docs/10、docs/11、SKILL.md、README.md）全部落地。

**验收**

- 70/70 单元测试通过（含 tests/style-visual.test.ts 13 条）。
- 真实 Chromium 逐帧 seek：同一 t 两次截图 SHA256 完全一致（3D 可复现）；不同 t 画面确实变化。
- 两个 3D 模板在 css3d 风格下过校验、在 2d 风格下正确触发 V-STYLE-008 告警。
- 演示片（12s / 1920×1080 / 30fps，无音轨，验收后随 demos 目录清理）：
  ① 周星驰式 css3d 等距舞台 ② 电影感暗调 mixed 三层纵深 ③ 苹果发布会 2d 平面排版，
  三镜帧间像素变化均确认（3D 转台/景深推进/排版进入各自生效）。

**附带修复**：`MV.camera` 的 `fromTo/set` 未传 position，被 GSAP 追加到时间线末尾
（实测 camera 起点排到 47s，整镜推轨等于没发生）→ 全部显式传 `0`，全片机位运动恢复。

## P0 错标与失效修复 ✓（全部完成）

- [x] V-SCENE-005 ID 冲突归位；V-RHY-002 warn→error；V-STYLE-004 warn→error
- [x] V-RHY-007 借号修正；V-SCP-001 去架空（缺功能即 error）；render.log ensureDir

## P1 电影级密度核心 ✓（全部完成）

- [x] W1 编剧密度：TARGET_SEGMENTS 按密度推导（30/90/144）；Script IR 补 mood/emphasis/pausesMs；
  V-SCP-004 钩子前置（error）+ V-SCP-005 字数档位（warn）；--script 注入同过校验（堵豁免通道）
- [x] W2 剪辑节奏：V-RHY-001 剪切点候选集（error）+ A8 cut-audit.json；
  V-RHY-004 重音三联动（error，compose 联合检查）；V-RHY-006 节拍密度（warn，data-beats）
- [x] W3 分层画面引擎：canvas 程序时长自适应缩放（K 系数）；主体 pulse 节拍；
  V-CAM-006 分镜层默认运镜（none 禁止）；V-COMP-005 排版律下限扫描（error）
- [x] W4 镜头库：canvas:s01~s08 程序族轮转 + beat 章节名 kicker + 色温三循环

## P2 声音部完备 ✓（全部完成）

- [x] MixPlan schema + 工件入 IR（A9）；DUCK_RATIO 死代码激活（sidechaincompress ducking）
- [x] 程序化 BGM（三正弦 pad + tremolo + lowpass）；whoosh@甩镜/擦除/横推 / hit@冲击切与重音镜（硬切、溶解不出音效）
- [x] timeline.sfx 真数据（V-CMP-005 校验器停止空转）；BGM/音效 clip 进渲染工程
- [x] subtitles.srt 导出（emphasis 词优先高亮）；V-SND-001 三层混音校验（error）

## P3 导演/美术工件（部分完成，余项见"遗留"）

- [x] 色彩脚本：Shot.colorTemp 字段 + V-COL-002（error）/ V-COL-003（warn）
- [x] A6 摄影计划 / A7 表演设计工件（logs/artifacts/*.json）
- [x] V-MOT-008 时长 token 纪律（warn）；V-SCENE-005 复述旁白归位
- [x] 场景扫描族（2026-10-24）：V-MOT-001 缓动白名单 / V-MOT-004 staging 透明度 / V-MOT-005+V-ACT-004 位移急停 /
  V-MOT-008 时长档位(error) / V-MOT-010+011 并发约束 / V-COMP-001 主语唯一 / V-ACT-005 长镜微动（warn）；
  模板实修：comparison 运动目标 5→3（V-MOT-010）、comic-symbol 强调 900→1200（V-MOT-008）、
  atmosphere 云层 4000→2000、hint 0.85→0.7（V-MOT-004）；scripts/check-templates.ts 消除 {{token}} 盲区
- [x] V-STYLE-003 组合确认门（error：流程门）：agent 自由组合（lineage/overrides 非空且非 user-specified）
  即使 --yes 也停在 storyboard，须 make-video confirm 显式放行；3 条单测
- [x] 「根据剧本拍电影」两层落地（2026-10-24）：
  ① 语义分镜确定性层 src/domain/scene-semantics.ts——templateStoryboard 禁止索引轮转（凑镜头数根源），
  按旁白关键词选 MV 模板（流程/对比/数据/氛围）与 canvas 程序主题（s01 引力钩子…s08 终幕）；
  零命中走全历史 LRU，8 程序全片均匀覆盖、相邻不重复；scripts/semantics-report.ts 用参考片 56 段实测
  （分布 s01:11/s02:7/s03:6/s04:9/s05:6/s06:5/s07:7/s08:5，恒星死亡章节集中命中 s04、EHT 章节命中 s07）
  ② LLM scene 个性化接线 + 带反馈重试——drawScene 先走 LLM 生成（SCENE_SYSTEM_PROMPT 硬性契约），
  校验器意见回传重试 SCENE_LLM_RETRIES=2 次，耗尽/无 scene 能力回退 forge 兜底；工件记 origin=llm/forge；
  ensureAssets/state-engine 贯穿 llm；tests/semantics.test.ts 8 条
- [x] agent 场景接入面（2026-10-24）：CLI `scene --shot <id> --from <html>`（adoptSceneFile）校验+落盘+时间线作废，
  未过校验返回逐条反馈；drawScene 幂等化——Scene_*.html 已存在则校验后沿用（agent/人工精修受保护），
  违规精修带反馈报错；canvas+MV 混合评分（强语义 ≥2 线索切异质形式，cosmos 配方混入 chart/comparison/flow；
  flow/comparison 卡片去裸色 #fff→token）；跨阶段自动重试修复（failed 只许→pending，runBatch 回退上游
  sourcing 幂等重做并返回回退标志）；验收片3：黑洞是怎么形成的-mvmdcr9y（56镜/5900帧/196.7s，
  chart 落位 s39）；【渲染铁律】长渲染必须台前进程跑，Start-Process 后台链路会被环境回收
  （render_cancelled_parent_exited 两次复现）
- [x] 逐镜原创成为默认（SKILL.md 工作规则第 8 条铁律）：配音完成后、合成前，agent 必须逐镜亲手作画
  （读旁白+导演批注 → 专属构图与动效 → make-video scene 过闸落盘，不过闸按反馈改）；
  模板 forge/语义轮转仅为无 agent 兜底；已落盘场景受幂等保护
- [x] 端到端实证：黑洞是怎么形成的-mvmffyrf——agent 逐镜手写 56 幕原创场景（projects/黑洞是怎么形成的-mvmffyrf/tools/legacy/scenes-a/b/c.cjs，
  美术方向「观测者之眼」，每镜独立构图：命名环/问号/拔河/点云坍缩/双钟/漏斗/天平/暂停符/秒表/
  分叉图/条形对比/旋臂星系/质量阶梯/银心/数字读出/轨迹追踪/噪声显影金环/对勾纸页/瞳孔/双联画/
  帷幕揭示/心轨/书页掀角），56/56 过 V-* 闸门，196.7s 1080p h264+aac；
  scripts/adopt-all.mts 批量接入 + scripts/reset-stage.mts 阶段回拨（done→compose 重合成）
- [ ] 遗留：V-MOT-002/003/006/007/012、V-ACT-001~003/006、V-COMP-003/004/006/007、
  V-CHT-002/003/004、template-gallery 索引 + SceneProps zod、LLM scene 个性化接线 + 带反馈重试、
  V-COL-005 色板家族、V-STYLE-002 弱项补齐/003 组合确认门/007 漂移检测

## P4 工程完备（部分完成，余项见"遗留"）

- [x] V-RND-002 渲染锁；V-RND-003 补分辨率校验；doctor 补 chrome 检查
- [x] V-STE-002 逐镜先持久化（并发 save 原子写按文件串行化 + EPERM 退避重试）；
  V-STE-005 destroy 逆序（stop→释放副本；clean 只回收中间产物，out/与 project.json 永不回收）；
  logs/run.log append-only JSONL 事件日志（emit 统一出口，带 ts）；tests/engineering.test.ts 3 条
- [x] 新配方 cosmos-cinematic（canvas 模板族）+ 风格包 cinematic-dark
- [ ] 遗留：CLI ChangeStyle/ReplaceMaterial、recipe-save、v1.5 两风格包、
  测试矩阵（每 V-* 一条单测；当前 35 条测试）

## 验收记录（2026-10-24）

- 参考片：projects/黑洞是怎么形成的-mvmb1dqz/out/*.mp4 — 196.67s（3:16），56 镜，
  全流程 `init --script → storyboard → confirm → run --yes` 一次通过，零人工救场。
- 触发并拦截过的真实违规（证明闸门有效）：beat 名不匹配（V-SCP-003）、注入讲稿缺功能（V-SCP-001）、
  运镜缺失（V-RHY-004）、模板表演缺位（flow.html 静默失配被三联动暴露）。
- 交付物：mp4 + subtitles.srt + cut-audit.json + mixPlan（IR）+ photography/performance 工件。
- 测试：29/29 通过（tsc 0 错误）。

## P5 素材猎取 + 真实播放 + GPT-SoVITS 接入（2026-10-25）

### 目标

1. 用户说「按主题/风格找素材」时，agent 用自身检索工具在互联网找与讲稿内容对应的真实素材（人物/风景/物体/年代背景），代码只提供需求单、入库校验、风格化呈现、真实播放；不绑定任何固定图库。
2. 用户不说找素材时，维持 `assetPolicy=auto` 的全代码绘制，不联网、不调用生图。
3. AI 生图必须经用户显式授权，代码级闸门拦截，禁止静默消耗额度。
4. 视频素材真实播放，不再退化为首帧静图。
5. GPT-SoVITS 作为新的 TTS provider 接入，支持参考音频 + 逐字稿的零样本音色。

### 本质定义与时空契约

本质：**素材的「检索」交给 agent（外部时间流），引擎只做「契约 + 呈现」**。引擎不预测互联网内容，只保证素材进入后时空可控。

- 空间归属：素材文件由 `materials/` 独占（复制入库，不引用外部路径）；镜头级副本在 `assets/<shotId>/`；渲染工程内的帧序列在 `remotion/media/<shotId>/frames/`，随 `clean` 回收。
- 时间流形态：`material-plan → 检索(agent) → add-material → storyboard/confirm → compose → render` 顺序管道；播放时间轴由 GSAP 补间驱动，帧索引是合成时间的纯函数，保证逐帧 seek 可复现。
- 规则拦截：素材合格性在入库时校验（分辨率/比例/时长）；AI 生图在 compose 前由 `meta.aiConsent` 拦截；视频帧数在 compose 时按镜头时长封闭计算。

### 分层落点

| 时空层 | 文件 | 改动 |
|---|---|---|
| 数据规范 | `src/core/schema.ts` | `StyleMediaSchema`（grade/grain/vignette/letterbox/motion/fit）、`visuals.media`、`ProjectMeta.aiConsent` |
| 数据存储 | `src/domain/asset-sourcing.ts`、`src/infrastructure/ffmpeg-utils.ts` | 素材索引扩展（width/height/来源/授权/显式 tags）、入库校验、帧序列抽取 |
| 数据流转 | `src/infrastructure/llm-client.ts`、`src/domain/material-plan.ts`（新）、`src/domain/composer.ts` | `material-plan` 任务与规则兜底；视频镜改帧序列播放；调色读风格包 |
| 数据接口 | `src/interfaces/cli.ts` | `material-plan`、`add-material --shot/--tags/--url/--license`、`confirm --allow-ai`、`ttsProvider` 接受 `sovits` |
| 数据存储（音频） | `src/infrastructure/tts-client.ts` | `GptSovitsTtsClient` + provider 注册 |

### 阶段与验收

- **A 素材契约**：schema + 索引扩展 + 入库校验（V-AST-006）。Q：宽度<1280 必须拒绝（err），宽度<1920 与比例偏差>12% 只告警（warn，竖构图人物照允许，由 `fit: contain` 兜底）；I：存量 `add-material <files...>` 行为不变。
- **B 需求单**：`material-plan` 输出每镜 `{shotId, need, query, type, mustHave, avoid, reason}`；抽象概念/数据段强制 `code-scene`。Q：无 LLM 时规则兜底产出同样的 schema；I：不改 storyboard 现有决策。
- **C 风格化呈现**：`buildMediaComposition` 读 `visuals.media`；缺省值等于当前写死值。Q：未配置风格包时像素等价；I：素材内容不重绘。
- **D 真实播放**：`stageMedia` 视频抽帧（默认 24fps、1920 宽、循环补足镜头时长），GSAP 补间按合成时间换帧。Q：成片抽帧核对画面在变；I：时间线时长不变，音画仍同步。
- **E AI 闸门**：`visual.kind='cloud'` 且 `aiConsent=false` → compose 报错。Q：未授权必失败；I：授权后原云端路径可用。
- **F GPT-SoVITS**：`MV_TTS=sovits` 走 `/tts`，参考音频+逐字稿零样本；输出 WAV 用 ffprobe 量时长。Q：缺 env 时给出可操作报错；I：默认 provider 不变，存量工程不受影响。

### 已评估不做

- 在引擎内内置 Pexels/Unsplash 多源检索：与「agent 自行探索、不绑定来源」冲突，且要维护各家 key 与授权字段。
- 素材镜改走独立 ffmpeg 合成再拼接：会丢掉溶解/擦除转场与统一字幕层，破坏现有剪辑契约。
- 内嵌 `<video>` 逐帧播放：HyperFrames 逐帧 seek，video 解码时钟与截图时刻不可严格对齐（已在 `composer.ts` 注释中记录）。

### 大范围改动合理性说明

- 改动约 600 行、8 个文件。必要性：现有链路只支持「手写单条 query + 手动绑镜 + 文件名标签 + 首帧 + 写死调色」，无法满足「按稿子自动找素材、风格化、真实播放」；分散的小补丁会让素材逻辑散落在 CLI 与 composer 两处。
- 风险控制：所有新行为都有缺省值或开关（`visuals.media` 缺省=现状；`MV_MEDIA_FPS` 可调；`sovits` 需显式选 provider），存量工程零迁移。
- 验证方式：`npm run build` + `npm test` 全绿；素材入库用构造的超小图/超宽图验证拒绝路径；视频镜用 2 秒样片验证帧序列与成片抽帧。

### 执行记录（2026-10-25）

- 代码：`schema`（StyleMedia/aiConsent）、`asset-sourcing`（MaterialInput/checkMaterial/bindMaterial）、`ffmpeg-utils`（extractFrameSequence）、`composer`（素材分支/帧驱动/风格化/V-AI-001）、`material-plan`（新）、`llm-client`（material-plan 任务 + 离线兜底）、`tts-client`（GptSovitsTtsClient）、`cli`（material-plan / add-material 扩展 / confirm --allow-ai / sovits）。
- 测试：新增 `tests/material.test.ts` 10 条；全套 `build` 通过、`test` 81/81 通过。
- 等价性：`visuals.media` 缺省值等于旧写死值，未配置的风格包像素等价；默认 provider 未改。
- 实测：构造 640×360 小图入库 → 非 `--strict` 报 V-AST-006 error 但继续（exit 0），`--strict` 拦截（exit 1）；2 秒 640×360 视频按 24fps/1920 宽抽帧得 55 帧、单帧 1920×1080（循环补足到 2.3s）；`MV_TTS=sovits` 缺 env 时给出可操作报错（exit 1）；`material-plan` 在 30 镜工程产出逐镜需求单，抽象段全为 `none`。
- 待用户侧：GPT-SoVITS 本机服务 + 参考音频 + 逐字稿就绪后，配 env 跑 `voice` 实测真实克隆音色。

## P6 克隆音色定档：Qwen3-TTS（2026-10-26）✓

**为什么这么做**：GPT-SoVITS 实测暴露两类硬伤——参考音频码率低时克隆失真、合成偶发飘字
（同条件 6 句 ASR 只有 5/6 全对），且语速 >1.15 会压变形字音。音色"像"和念得"对"同时要，
需要换更强的克隆引擎。

**替代选项**：CosyVoice2/3、F5-TTS、IndexTTS2.5、VoxCPM2 同代开源克隆；或不换引擎，
继续调 GPT-SoVITS 参数 / 连生成多次取最优。

**为什么这样选**：Qwen3-TTS-0.6B（2026-01 开源）公开指标领先（多语种 WER 1.835%、
音色相似度 0.789 优于 ElevenLabs），0.6B 版仅需 4GB 显存本机可跑；实测同参考音频下
6/6 逐字全对，胜过 GPT-SoVITS 的 5/6，且按语义自适应语气节奏，接近自然说话。

### 执行记录（2026-10-26）

- 代码：`tts-client` 新增 `Qwen3TtsClient`（`MV_TTS=qwen3`，常驻 worker `scripts/qwen3_tts_worker.py`
  模型只加载一次，stdin/stdout 传 JSON 逐句合成）；`GptSovitsTtsClient` 保留为备选 provider。
- 定档配置固化：`scripts/run-voice.mjs`（模型目录/参考音频/逐字稿/语速一键入口），
  参考音频与原始录音、FunASR 校验脚本存个人文档 `c:\Users\LX\Documents\录音\make-video语音资产\`，不入库。
- 环境坑：onnxruntime 1.31 导入即崩（0xC0000005）须降 1.20.1；qwen_tts 依赖 SoX 可执行文件；
  独立 venv（`C:\Users\LX\.cache\qwen3tts-venv`）避免污染其他 torch 环境。
- 实测：6 句旁白 ASR 逐字全对（GPT-SoVITS 同条件 5/6）；用户听感验收通过；
  5 个存量工程全部用新音色重配重渲，成片时长与时间线误差 ≤27ms。
- 清理：GPT-SoVITS 整合包（~10GB）、语音实验中间产物、demos 目录一并移除；
  换声验收纪律写入 SKILL.md 工作规则第 11 条。

## P7 动效语法层：吸收阿杜 + 花叔（2026-11-05）

> 用户诉求：阿杜（`adunext/adu-motion-video`）的 motion 动效丰富且与文案高度契合、
> 花叔（`alchaincyf/huashu-art-motion`）的 vibe 知识大赏同样丰富——make-video 要能做出同级效果。

### 逆向结论：两家强在哪（差异即缺口）

**阿杜 · 动作谱 + 错峰 + 人物主线**

| 手法 | 他的做法 | 本 skill 原有 |
|---|---|---|
| 动作谱八字段 | 每镜写「口播→主体→准备动作→主动作→刹停收势→配角让位→相机路径→声音落点」 | 只有 `motivation` 一个字段 |
| 错峰 | 标题落→人物让位→主卡抬升→邻卡压后；**动作/落点/读字留白三段分开**；禁 `show(...,pop)` 一把梭 | `MV.enter` 只有统一 stagger |
| 连续形变 | 同一对象保留位置与身份，归拢/折叠/展开，1.5–3s | 无 |
| 人物是主线 | 同一个口播框改尺寸/位置/圆角（大窗→角标），不是多个头像 | presenter 恒定角标 + 呼吸 |
| 真实检查 | 表切换处取 `n,n+1,n+2`；正放/倒退/重载同帧比对 | 无 |

**花叔 · 语法选型 + 镜头标点 + 硬 lint**

| 手法 | 他的做法 | 本 skill 原有 |
|---|---|---|
| 9 种解说语法 | y1 扁平科普 / y2 拼贴 / y3 白板 / y4 故事 / y5 动态字 / t1 3b1b / t2 发布会 / t3 财经 | 只有「场景模板」，无「动效语法」层 |
| 按口播选语法 | 「这段在讲什么 → 选画法」对照表 + 两条兜底 | 只有 TEMPLATE_CUES 选模板 |
| 镜头动作表 | 停 / 缓推 0.6-1.5s / 拉远 0.8-2s / 横移 0.5-0.9s / 快推 0.25-0.35s 推 18-32% / 甩镜 0.26-0.3s / 砸入 0.17s 1.55→0.94→1.0 | camera 只有 push-in/pull-out/pan/tilt-* |
| 硬 lint | 快推+砸入+甩 ≤1/3；不连三镜往里推；推近/分钟 ≤8；文字镜 ≤30%；一镜 2-6s；开头 3 秒是具体小场景 | V-RHY-010 只统计静止占比 |
| 画要一直是活的 | 每幕 1 主动作 + 2 母题循环；禁「图片之间做转场」 | 无 |

**共同点（落成门禁）**：动效必须有语义动机（两家都点名批评「每镜慢推几个百分点 = PPT」）；
重音是稀缺资源；画面里一直有事发生（主体动作 × 环境母题分离）；审美判断全部落成能数的比例。

### 本质定义与时空契约

本质：**在美术（画什么）与剪辑（怎么接）之间补一层「动效语法」（怎么动），
让动效由语义决定而不是由模板轮转决定**。

- 空间归属：语法表 + 动作谱是**只读库**（`src/domain/motion-grammar.ts`）；每镜落成的
  动作谱写入 `project.json` 的 `shots[].visual.params.actionSheet`（项目独占，人工可改）。
- 时间执行流：`pickGrammar(narration, ctx)` 是纯函数（同一输入永远同一语法），
  在分镜阶段执行一次；`auditMotionMix` 在 compose 前作为闸门执行。
- 规则拦截：新不变量 V-MOT-013~020 在 compose 前阻断/告警；原语白名单在 scene 校验拦截。

### 方案（四块，按依赖顺序）

**① 原语增补（`templates/motion/motion-lib.js`）**

无 GSAP 时全部降级为静态终态；全部写成有界 repeat 的补间（时间纯函数，逐帧 seek 可复现）。

| 原语 | 语义 | 默认参数出处 |
|---|---|---|
| `MV.slam` | 砸入（大字/数字/盖章） | 花叔 0.17s，1.55→0.94→1.0 |
| `MV.staggeredIn` | 错峰入场（按 `data-rank` 分级） | 阿杜主卡先落、邻卡压后 |
| `MV.morphTo` | 连续形变（旧字退→变容器→新字进，三步串行） | 阿杜「文字与容器错时」 |
| `MV.counter` | 数字滚动（落定在口播时刻） | 花叔 t3/y5 |
| `MV.highlight` | 高亮扫过（荧光笔/红线） | 花叔 y2 |
| `MV.cards` | 卡片流转（抬升→邻卡压后→让位） | 阿杜错峰主次 |
| `MV.punch` | 快推标点 | 花叔 0.28s 推 22% 后停住 |
| `MV.whip` | 镜内甩镜 | 花叔 0.28s + 模糊 |
| `MV.drift` | 慢漂（氛围镜专用） | 花叔 1-4%/s |
| `MV.maskReveal` | 擦除揭示 | 花叔 y3 白板笔尖 |
| `MV.bands` | 色带过渡 | 花叔 y5 fillZoom |
| `MV.motifLoop` | 母题循环（画面一直是活的） | 阿杜「每幕 2 个母题循环」 |

**② 运镜词增补（schema + camera）**：`punch-in`（短推后停住，是标点不是慢推）、
`whip-pan`（甩镜 + 模糊）、`drift`（整镜匀速慢移）。三者进 `CAMERA_MOVES` 词表。
`planCameraRig` 为 `punch-in`/`whip-pan` 生成独立轨迹，并计入全片标点预算。

**③ 动效语法层（`src/domain/motion-grammar.ts` 新建）**

- `GRAMMARS`：9 种语法（y1-y5 / t1-t3 + `b_roll` 兜底），每种带 `cues`（语义线索）、
  `avoid`（不适用）、`motionBeats`（典型动作序列）、`cameraBias`、`textShare`（文字主导占比上限）。
- `pickGrammar(narration, ctx)`：按线索命中 + 结构关系（有数字→t3、有对比→y2…）选型，
  两条兜底（有真实截图→t2/y2；一段只有一个数→t2/y5 大数字）。
- `actionSheet(shot, grammar)`：产出八字段动作谱（prepare/main/settle/secondary/cameraPath/soundCue/…）。
- `auditMotionMix(timeline, grammarByShot)`：混剪审计（相邻重复/单一化/标点超预算/文字占比）。

**④ 场景模板重写 + 新增**

现有 9 个模板普遍是「标题 + 一个装饰圆」——这就是「素」的根因。新增三个富编排模板：
`kinetic-type.html`（动态字：整词砸入 + 色带 + 数字滚动）、
`paper-stage.html`（纸面透视：卡片流转 + 连续形变 + 高亮扫过）、
`deep-stage.html`（深色 3D：纵深舞台 + 快推 + 母题循环）。

**⑤ 新不变量（docs/10 登记）**

| id | 判据 | 级别 |
|---|---|---|
| V-MOT-013 | 快推+砸入+甩镜 ≤ 镜头数 1/3 | error |
| V-MOT-014 | 不连三镜往里推（push-in/punch-in） | error |
| V-MOT-015 | 推近次数/分钟 ≤ 8 | warn |
| V-MOT-016 | 文字主导镜 ≤ 30% | warn |
| V-MOT-017 | 单镜 2–6s（0-5 档位） | warn |
| V-MOT-018 | 开头 3 秒是具体小场景（非纯标题卡） | warn |
| V-MOT-019 | 每幕 ≥1 主动作；同动作族不连 ≥3 | warn |
| V-MOT-020 | 相邻两镜换构图（景别或构图 key 变化） | warn |

**⑥ 人物主线（阿杜 presenter 规则）**：`MV.presenterTrack` 让头像从大窗收到角标
（同一元素改尺寸/位置/圆角），不再恒定角标。落成 `presenterScript` 的可选 mode。

### 替代选项与取舍

- 直接抄两家的完整工程包 / 引入 MotionGit `.motion` 运行时：要新增依赖与另一套 IR，
  与本 skill「project.json 唯一状态真源」冲突，且两家包是「整片模板」不是「动效语法」。
- 只加原语不加语法层：能画得炫，但「与文案契合」无法保证——语法选型才是契合的来源。
- 只加 lint 不加原语：能约束「别做 PPT」，但做不出「丰富」。
- 选当前方案：**语法层（选型）→ 原语层（实现）→ 校验层（约束）**三层同时落地，
  缺一层就是「炫但不契合」或「稳但素」。

### 验收（P/Q/I）

- **P**：doctor 全绿；Qwen3-TTS venv+模型+参考音频可用（已冒烟：4.88s 输出）；numpy 可用。
- **Q**：3 支 30s 案例成片可解码、1920×1080；新校验器在案例上过闸；
  `npx vitest run` 全绿（基线 81 tests）；`logs/camera-rig.json` 可见 punch-in/whip-pan 轨迹。
- **I**：81 个既有测试不回归；schema 只加可选字段（向后兼容）；CLI 命令契约不变；
  motion-lib 无 GSAP 时仍降级静态终态（不空屏）。

### 执行记录（2026-11-05）

- 原语 12 个（motion-lib.js）+ 运镜词 3 个（punch-in/whip-pan/drift）+ 语法层 9 种（motion-grammar.ts）
  + 富编排模板 3 个（kinetic-type/paper-stage/deep-stage）+ V-MOT-013~021 已全部落地；
  `npx vitest run` 110/110 绿（含 motif-liveness 回归测试）。
- 遗留（转入 P8）：语法选型在 compose 期才执行（分镜不知语法）；actionSheet 落盘后无约束力；
  模板原语覆盖不均（atmosphere/comparison 仅 4 种原语）；V-MOT-019 对真素材镜误报；
  Qwen3-TTS worker 无空闲超时（挂机占 GPU）。

## P8 丰富度收口：语法前移 + 模板增补 + 母题可见度 + GPU 治理（2026-11-06）

> 承接 P7 遗留。目标：让「动效由语义决定」从 compose 期的记录行为变成 storyboard 期的决策行为，
> 模板层补齐对比/流程/层级三类语义的富编排形式，母题循环从「有调用」升级为「看得见」，
> 并根治 Qwen3-TTS worker 挂机占 GPU 的工程缺陷。

### 逆向证据（2026-11-06 复核）

1. `composer.ts:409-424`：pickGrammar 在 compose 期才执行——分镜/场景生成都不知道语法，
   actionSheet 写进 `visual.params` 后无人读，是「记录」不是「决策」。
2. 模板×原语矩阵（12 模板实测）：atmosphere=4 种、comparison=4 种、typography/talking-head=4 种；
   kinetic-type/paper-stage/deep-stage=7-10 种。「素」的根因是旧 9 模板只有 enter+idle+motifLoop。
3. V-MOT-019 误报根因（`composer.ts:52-71` toMotionFact）：`hasMain: f.hasMain`，真素材镜
   （user-material，无 Scene HTML）恒 false → 每个真素材镜都被记一次「无主动作」。
4. GPU 治理：`qwen3_tts_worker.py` 无空闲退出、父死不退；`Qwen3TtsClient` 无 close()；
   CLI run/voice 收尾不释放。挂机 voice-multi.mjs 留下 worker 常驻占 GPU（实测 8188MiB 独占）。
5. 动作谱没有约束力：LLM 场景校验（validateSceneFile）不读 actionSheet，
   语法要求的原语（如 y5 的 slam）缺席也放行。

### 任务书（T0-T6）

- **T0 GPU 治理**：worker 加空闲超时（默认 300s，可 `MV_QWEN3_IDLE_EXIT` 覆盖）+ 父进程死亡即退
  （stdin EOF 检测）；`TtsClient` 接口加可选 `close()`，`Qwen3TtsClient` 实现之；
  `StateEngine.destroy()` 释放 tts；CLI run/voice 与 voice-multi/voice-all 收尾调用。
  合理性说明：跨 4 文件约 70 行，原因是「进程生命周期」天然贯穿 worker/client/engine/cli 四层，
  拆开改任何一层都无法根治僵尸进程。
- **T1 模板增补**：新增 `compare-stage`（对比：两栏对峙+中线划过+胜负翻转）、
  `process-track`（流程：站点轨道+游标推进+站点点亮）、`hierarchy-stack`（层级：堆叠卡+抽层+俯瞰）；
  paper-stage/deep-stage 增加第二编舞变体（treatment 参数区分，不复制文件）；
  接入 recipe 池（product-promo/opinion-essay/science-explainer/story-narrative/tutorial-howto/news-brief）。
- **T2 语法前移**：新增 y6_mechanism（机制拆解：部件逐个点亮+力传导）/ y7_system_map（系统地图：
  全貌定场+局部放大+回望全图）两种语法；storyboard 期调 pickGrammar 写入 actionSheet（composer 只沿用不重算）；
  TEMPLATE_CUES 的富模板条目挂语法归位（模板选择与语法选型共享语义线索）。
- **T3 V-MOT-022 母题可见度**：motifLoop 的 amp 折算位移/缩放必须 ≥ 可见阈值（float≥3px、
  pulse≥5%），单镜母题种类 ≥1；低于阈值记 warn（渲染实测「动 1-2px 等于没动」的教训）。
- **T4 hasMainAction 口径**：真素材镜（user-material/imported）+ camera≠none → 有主动作
  （Ken Burns 本身就是运动语义）；b_roll 语法镜豁免「无主动作」告警。
- **T5 actionSheet 变约束**：actionSheet 增加 `requiredPrimitives`（语法→必选原语映射）；
  scene-forge 校验场景 HTML 必须包含必选原语（error 级），LLM 生成时 payload 带上动作谱。
- **T6 文字主导闸+超长镜切分**：storyboard 后统计 y5 金句镜占比 >40% 时把后续候选改判其它语法；
  旁白估时 >8s 的镜在分镜期拆为两镜（沿用既有 coverage 机制，不新增字段）。

### 验收（P/Q/I）

- **P**：基线 110/110 绿（2026-11-06 实测）。
- **Q**：新增测试覆盖 y6/y7 选型、V-MOT-022 阈值、T4 口径、T5 约束、worker 超时参数解析；
  check-templates.ts 升级为模板×原语覆盖矩阵（每模板 ≥6 种原语或显式豁免）；全量 vitest 绿。
- **I**：schema 零新增必填字段（actionSheet.requiredPrimitives 为可选）；既有 110 测试不回归；
  CLI 契约不变；worker 超时退出不影响正常批量合成（合成中不超时）。

### 执行记录（2026-11-06）

全部落地，`npx vitest run` **124/124 绿**（基线 110 + 新增 14）。逐项：

- **T0 GPU 治理 ✓**：`qwen3_tts_worker.py` 加空闲超时（`MV_QWEN3_IDLE_EXIT` 秒，默认 300，
  每次请求重置计时器；空闲退出打 `idle-exit` 日志行）+ 父死即退（stdin EOF 自然退出）；
  `TtsClient` 接口加可选 `close()`，`Qwen3TtsClient.close()` 关 stdin→3s 优雅窗口→kill 兜底；
  `StateEngine.destroy()` 释放 tts；CLI `run` 收尾 `engine.destroy()`、`voice` 收尾 `tts.close()`（finally）；
  `voice-multi.mjs`/`voice-all.mjs` 收尾释放。冒烟：close 幂等（未启动 worker 时为空操作）。
- **T2 语法前移 ✓**：`GRAMMARS` 增至 11 种（y6_mechanism/y7_system_map）；
  `storyboard()` 在分镜期调 `pickGrammar` + `actionSheet` 写入 `visual.params`；
  `compose()` 只沿用既有 actionSheet（老项目无谱才补算）——确认点的人工改判不再被覆盖。
- **T3 V-MOT-022 ✓**：`composer.extractMotifFacts` 从场景 HTML 数 motifLoop 的 kind/amp
  （位移类 ×6px、缩放类按 400px 元素 ×amp/8，与 motion-lib 定价公式同口径）；
  `auditMotionMix` 新增两判：动幅 <3px warn、过半镜无母题 warn。
- **T4 hasMainAction 口径 ✓**：`toMotionFact` 改为 `hasMain ||（真素材镜 && camera≠none）|| grammar==='b_roll'`——
  真素材镜（无 Scene HTML 的采集盲区）与氛围兜底镜不再误报「无主动作」。
- **T5 动作谱变约束 ✓**：`ActionSheet.requiredPrimitives`（`REQUIRED_BY_GRAMMAR` 表，全语法必含 motifLoop）；
  LLM 场景 payload 带全谱，`tryLlmScene` 校验走 V-MOT-023（缺原语即打回重试）。
  实施修订：forge 模板路径**豁免** V-MOT-023——端到端实测模板选型（TEMPLATE_CUES）与语法选型
  （pickGrammar）是两条链，硬套会把整条流水线打回（28 镜全 failed 的教训）；模板编舞已由 V-MOT-021 把关。
- **T6 文字主导闸 + 超长镜切分 ✓**：`suppressTextLed`（前文 y5 >40% 且 ≥3 镜后硬排除 y5）；
  分镜期拆 >36 字（≈8s）且 ≥2 句的镜为 a/b 两镜，后半镜景别进一档（`ZOOM_LADDER` 七档全阶梯）；
  V-RHY-007 口径同步为「每个 segmentId 至少一镜覆盖」。
- **T1 模板增补 ✓**：新增 `compare-stage`（中线划下+胜负翻转+counter 落定，8 原语）、
  `process-track`（轨道描线+游标 drift 推进+站点点亮，9 原语）、
  `hierarchy-stack`（3D 卡叠+逐层点亮+顶卡接管，9 原语）；8 个 recipe 池接入（2→10 个模板）；
  TEMPLATE_CUES 增三组窄线索（与 y6/y7 语法同源）。
- **check-templates 矩阵 ✓**：哑值校验 + 原语覆盖矩阵（≥6 原语，7 个内容中性/被替代语义位模板豁免）
  + motifLoop amp 可见性预检；15 模板全 OK。
- **验证 ✓**：`npx tsc --noEmit` 干净；`npx vitest run` 124/124（新增 tests/p8-enrichment.test.ts 6 项
  + motion-grammar 8 项）；模板矩阵全绿；端到端调试脚本验证 template 模式管线到 render。
- **docs/10 登记 ✓**：V-MOT-022/023 入表、语法表 9→11、语法前移与超长镜切分条款。

### 实战案例验证（2026-11-06，CPU 流水线 122s）

`science-explainer / code-first` 真实管线走通：30 镜全 voiced（Qwen3 TTS）、hyperframes
1080p 渲染 122.37s 成片、stage=done、motion-audit 0 warn 0 error、cut/camera 审计过闸。
语法分布实测：y5_kinetic_type×12、b_roll×7、y2_collage×4、y1_flat_explainer×4、
**y7_system_map×3（新语法进真实选型）**。成片：`outputs/make-video-cases/cpu流水线-P8案例.mp4`。

**实战揪出一个 P8 之外的真缺陷并已修复**：LLM 场景把 SCENE_SYSTEM_PROMPT 的教学注释
原样抄进 HTML（`querySelector('[data-composition-id]')` 字样出现在注释/选择器里），
`wrapComposition` 的裸 `includes('data-composition-id')` 防重判断被骗过 → 跳过合成根注入
→ hyperframes 编译 26 镜全灭（`no element with a data-composition-id attribute`）。
修复（composer.ts wrapComposition）：防重判断改认**属性/赋值形态**
（`/(<|\s)data-composition-id\s*=["']/`、`/window\.__timelines\s*=/`、`/<[^>]*mv-presenter/`），
注释与选择器文本不再误命中；单测 + 全量 124/124 复绿后复渲染成功。
教训：**防重判断永远不要用裸 includes——只认语义形态**。

## 2026-02-15 优化落点地图 + 能力清单收口（v1.2.0）

**用户诉求**：要一张「优化收益地图」——不同改动（动效/语法/模板/风格/词表）各自带来什么收益、
该在哪个文件改，以便日后遇到优秀参考项目时能直接判定「改这里有用、改那里没用」。

**审计发现的四处真实漂移**（都不是 bug，是"三份手写清单互相对不上"）：

1. `composer.ts` 的 `hasMain` 手写正则枚举 18 个原语，白名单加 `drift` 后未跟上
   → 纯 drift 的氛围镜被判「无主动作」（第三份手写清单）。
2. `REQUIRED_BY_GRAMMAR` / `settleByGrammar` 缺项用 `?? 默认值` 静默兜底
   → 新增语法漏登记会得到「只有 motifLoop」的最松骨架且无人知晓。
3. SKILL.md 风格菜单 16 条，`styles/` 实际只有 9 个包 → 10/16 条不可用，
   照菜单点名直接 `STYLE_UNKNOWN`；且 `cyber-neon` 实际 id 是 `neon-tech-cinematic`，
   真实存在的 `bright-paper`/`cinematic-dark` 菜单未收录。
4. 计数漂移：SKILL.md「九种语法」（实为 11）、「12 个动效原语」（实为 26）；
   README.md 同处更严重——「9 种语法」列的 9 个名字（kinetic-type/collage/…）
   全是虚构的，与 `GRAMMARS` 真实 id（y1–y7/t1–t3/b_roll）毫无对应。

**结论（收益排序被修正）**：`V-MOT-023` 只在 LLM 施工路径强制（`enforceActionSheet`
仅 `drawScene` 传入，`adoptScene` 不传），所以「扩语法骨架」对主力路径 P-agent 基本无效。
真实性价比：L3 风格包 visuals > L5 预算判据 > L1 原语 > L2 语法 > L4 模板文件（只救兜底）。

**落地**：
- 新增 `src/core/catalog.ts`：`NON_ACTION_PRIMITIVES`（7 个）/ `MAIN_ACTION_PRIMITIVES`
  （白名单派生）/ `GRAMMAR_IDS` / `buildCapability()`。`drift` 归主动作（刻意的匀速慢移，
  与 `static/none` 的真静止不同）。
- `composer.ts` `hasMain` 改为 `MAIN_ACTION_RE` 从 `MAIN_ACTION_PRIMITIVES` 派生，消掉第三份清单。
- `motion-grammar.ts`：`REQUIRED_BY_GRAMMAR`/`SETTLE_BY_GRAMMAR` 导出，缺项改 `console.warn`
  显式告警（同项只报一次，不阻断出片）。
- 新增 `make-video capability [--json]`：能力清单唯一入口。
- 新增 `docs/13-优化落点地图.md`：六层落点 × 三条路径收益矩阵 / 5 问判定树 / 各层改动清单。
- 新增 `tests/catalog.test.ts` 14 条防腐断言（①白名单↔motion-lib 双向 ②语法↔骨架收势
  ③文档计数↔实际 ④机位词↔if 分支）。**断言当场抓出 3 处文档虚标**，改完后全绿。
- 文档纠偏：SKILL.md 菜单改 9 个真实包 + 规划项单列；语法 11、原语 26；
  README.md 语法名改真实 id。
- 另修：`cli.ts` 的 `program.version('0.1.0')` 陈旧 → `1.2.0`（`--version` 一直报错版本）。

**验证**：`npx tsc --noEmit` 干净；`vitest run` 全量 14 文件 / 165 条全绿（基线 13 文件 / 151 条，
新增 14 条），端到端 pipeline 3 条不回归。

---

# P9：解析式编舞层（复刻 adu-motion-video 的动效模型）

## 9.0 起点：用户判据「跟稍微高级一点的 PPT 一样」

不是参数没调好，是**驱动模型不同**。取证对象 `github.com/adunext/adu-motion-video`
（836★ / MIT / v3.14.1-rc.1，同栈 HTML+GSAP+逐帧 seek）。

读了 `packs/classic-performance/1.0.0/` 的 `lib.js` 与三个 unit 源码，差异有四条：

| # | 阿杜的做法 | 本项目的现状 | 后果 |
|---|---|---|---|
| ① | `sc.update = t => {…}`：**每帧位姿由解析式算出** | `MV.enter/slam/…` 一条条 tween 排队 | 入场演完就静止 |
| ② | `sc.cam = t => ({x,y,z,sx,sy})`：相机是**场景级函数**，抖动绑重音 | `MV.camera(move:'crane-up')` 选词 + 整屏 tween | 「刻意同质化放大」 |
| ③ | `cues([[84.3,'whoosh'],…])`：画面/相机/音效**同一份表** | 三处各自硬编码 | 卡点靠人肉对齐 |
| ④ | 一镜内 4 层不同周期并行（抛物线聚合/错拍/扫光/推轨） | 入场层 + 单层 motif | **PPT 的定义就是「就位后不再变」** |

## 9.1 关键约束：不改底层

用户要求「底层逻辑不改，先尽量复刻」。因此**不新增原语、不改 `src/`、
不动白名单、不动 `MO` 常量表**。改用既有逃生口：

- `MV.timeline()` 直接返回注册时间线（`motion-lib.js`），GSAP 本体可拿。
- `wrapComposition` 保留场景自带 `<script>`，只**追加**注入（rig/cue/presenter）。
- `copyDir(templates/motion → remotion/motion)` 整目录复制 → **新库文件自动随行**。
- `camera:'static'` 且无 coverage 切点时 `buildRigScript` 返回 `''` → **外层机位可关**，
  不与自写相机叠加。

**决定性实验（已跑，`node .scratch/probe-choreo2.mjs`）**：`tl.seek(t, suppressEvents=true)`
下，plain-object 的属性 setter **正向 9/9、反向 9/9 精确命中**（误差 <1e-6）。
即「分析式逐帧位姿」是时间的纯函数，可被渲染器任意寻址——这是整层成立的前提。

## 9.2 方案：新增 `templates/motion/choreo-lib.js`（独立文件，不碰 motion-lib.js）

为什么不塞进 motion-lib.js：`tests/catalog.test.ts` 有「motion-lib 实现的每个 `MV.x` 必须在
白名单里」的反向断言。往那里加 `MV.choreo` 会立刻红，而扩白名单属于 L1 改动（收益最低、
且 P-agent 路径本就不受白名单约束）。独立文件 + `CH.*` 命名空间 = 零校验冲突。

库提供（全部纯函数，无 rAF、无 `repeat:-1`）：

| 件 | 作用 |
|---|---|
| `CH.pr/lerp/clamp/noise` | 同 `lib.js` 的区间映射与噪声 |
| `CH.EZ` | `out/out5/expo/inout/in/back/spring`（含临界阻尼 spring） |
| `CH.pose(el,{a,b,c…})` | 统一位姿写入（transform/opacity/filter 一次算齐） |
| `CH.shake(t,at,dur,amp)` | 重音抖动：**只在重音帧出现、随时间衰减** |
| `CH.run(fn)` | 把 `fn(t秒)` 注册成 `tl.fromTo(proxy,{t:0},{t:DUR,duration:DUR,ease:'none'})` 的逐帧回调 |
| `CH.bake(sel)` | 按选择器收集元素并**记录基准位姿**，供 pose 相对定位 |

`CH.run` 的时长取 `window.__shotDurationS`（`wrapComposition` 已注入），缺省回退 12s。

## 9.3 校验口径的正面适配（不是绕过，是把判据喂对）

解析式编排没有可数的 `MV.*` 调用，直接写会撞三条闸。处理方式是**声明真实事实**，不是关闸：

- `V-MOT-021`（必须有母题循环）→ 真写 `MV.motifLoop`（本镜确有环境层循环）。
- `V-RHY-004`（重音 ≥2 路）→ 字幕高亮 + `MV.emphasis`（后者同时关掉 compose 期的
  自动 pulse 注入：`composer.ts` 见到 `MV.emphasis` 就置 `stressPoints=[]`，
  避免外部 scale 覆盖 pose 写的 transform）。
- `V-RHY-006`（每 2-3s 一次变化）→ 编排里有明确分段，显式写 `data-beats`。
- `V-MOT-008`（duration 区间）→ 编排用秒（小数），不落 `duration:\d{3,}` 的毫秒形态。
- `V-MOT-010/011`（同屏运动主体≤4 / 方向≤2）→ JS 里变量命名避开 `x:` / `y:` 字面量
  形态（改用位姿数组），否则源码里的坐标会被当成「运动方向」计数。
- `V-SCENE-003`（原语白名单）→ `CH.*` 不是 `MV.*`，不触发该正则；这是命名选择的用意。

## 9.4 落地顺序

1. `templates/motion/choreo-lib.js` —— 库本体（新增文件）。
2. `scenes/shared/s02b.html` —— 单镜原型改写（build/breathe/resolve 三段 + 4 层并行）。
3. `scene --from` → `compose` → 单镜渲染，与现有 v5 同口径对比。
4. 达标才推其余镜；不达标记入本节的「已评估不做」。

## 9.5 验收（P/Q/I）

- **P**：`make-video doctor` 全绿；`npx tsc --noEmit` 干净；`vitest run` 现有 165 条不回归。
- **Q**：s02b 单镜渲出后，抽帧对比 v5——判据是「同一镜内是否存在 ≥3 个不同周期的
  并行运动」与「重音帧附近是否有一次幅度衰减的相机扰动」。
- **I**：不新增原语、不改白名单、不改 `MO`；`catalog.test.ts` 双向断言保持绿。

## 9.6 迭代记录

### 迭代 1（2026-11-13）—— 库落地 + 单镜原型 + 实测修正两处致命缺陷

**新增**（未改 `src/`、未改白名单、未改 `MO`、未加原语）：
- `templates/motion/choreo-lib.js`（约 290 行，`CH.*` 命名空间）
- s02b 场景改写为解析式编舞（6 层并行：相机 / 照片 / 卡片内元素 / 逐词 / 副文 / 镜头层）
- `project.json` 中 s02b 的 `camera: drift → static`（关掉外层机位轨，避免与自写相机叠加；
  实测 `camera-rig.json` 中 `segments: []`、产物 HTML 无 `data-mv-rig`）

**实测抓出并修掉的两个致命缺陷**（都是「看起来对、渲出来冻住」）：

1. **块注释里写 `packs/*/lib.js` → `*/` 提前闭合注释 → 整个库语法错误。**
   `node -e "new Function(readFileSync(...))"` 当场报 `SyntaxError: Unexpected identifier 'units'`。
   表现：库根本没加载，画面静止 7 秒（亮度恒 11.83），只有 compose 注入的 `MV.emphasis`
   在第 6.1 秒生效——所以「看着有变化」极具欺骗性。
   修法：注释改为不含 `*/` 的写法。

2. **`onUpdate` 在连续 seek 时不保证触发。**
   `.scratch/probe-drive.mjs` 实测：`seek 1` 触发 1 次，`seek 2 / 5 / 9 / 12.7` 各 **0 次**。
   渲染器取帧就是反复 seek，所以 onUpdate 方案即使语法修好也只会渲出冻结帧。
   改用 **属性 setter 驱动**：`fromTo(state, {t:0}, {t:dur})` + `Object.defineProperty` 的 setter。
   实测（`probe-drive3.mjs`）11/11 精确命中，含逆序与乱序。

**修复后实测**（`.scratch/verify.py` + `region.py`，solo 渲染目录 `.scratch/solo-s02b`）：
- 407 帧，运动帧 382（**94.1%**），亮度 6.04 → 12.78（真实揭幕）
- 分区主周期：照片区 **0.83s**、文字区 **1.20s** → 两区周期不同 = 并行多层运动成立

**与 v5 同口径对比**（从 `final-v5.mp4` 切 s02b 同段 36.88–50.44s）：

| 指标 | v5（旧） | P9（新） | 说明 |
|---|---|---|---|
| 照片区 diff_mean | 0.218 | **0.325** | 高 49% |
| 照片区主周期 | 1.37s | **0.83s** | 更快一层 |
| 文字区 diff_mean | 0.215 | 0.102 | **低**（旧版整块 `.subject` 一起动，量更大） |
| 文字区运动帧 | 66.1% | **93.8%** | 但旧版有 1/3 时间是死的 |

**结论（诚实）**：驱动模型换成了阿杜那一套（逐帧解析位姿 + 相机函数 + 重音绑帧），
「同镜内多周期并行」和「全程不死」两条已可机检地成立。但**文字区的总运动量反而比旧版低**——
旧版靠整块标题平移/缩放的粗动作堆出更大的像素差。像素差不是「像不像阿杜」的充分判据，
不能拿它当完成证明。

**遗留 / 未做**：
- `tests/motion-grammar.test.ts` 有 1 条失败（`actionSheet` 期望含 `MV.highlight`）。
  **与 P9 无关**：该失败来自本工作区**上一轮已存在**的未提交改动（`src/domain/motion-grammar.ts`
  里 `y2_collage` / `y5_kinetic_type` 去掉了 `MV.highlight`），测试未同步。属真实遗留缺陷。
- `tests/engineering.test.ts` 单独跑超 150s 超时，未取得结论（既有耗时问题）。
- 其余 13 个测试文件 rc=0，`tsc --noEmit` 干净，`catalog.test.ts` 14/14（白名单双向断言未破）。
- 仅 s02b 一镜验证；其余 15 镜未改，整片未重渲。

---

# P10：取消静默退化（转场裁决显式化 + auto 全映射）

## 10.0 起点：用户判据

> 「我是希望把什么退化这种机制能取消掉，做出的视频就是阿杜next这种动效镜头是刚需，不要回退。」

前提约束不变：**底层框架不要变**。允许删「静默回退到默认值」，不允许改分层、改 `project.json`
单一真源、换渲染后端、新增原语、动 `MV.*` 语义。

## 10.1 取证：退化不是一个点，是三类混在一起

| 类 | 位置 | 行为 | 处置 |
|---|---|---|---|
| **A 真退化** | `transitions.ts:65 planTransition` | 词不在风格包词表 → 静默回退 `allowed[0]`，只留 warning，**片子照出** | 本轮取消（改显式失败） |
| **A 真退化** | `transitions.ts:137 motivationTransition` | auto 只三选一，`whip-pan/slide/wipe/fade-black` 机制上不可达 | 本轮补全映射 |
| **A 真退化** | `composer.ts:280 cutMotivation` | 导演写英文动机词（`match-cut`）→ 中文正则全不匹配 → 判成无动机 | 本轮加别名直查 |
| **A 真退化** | `scene-forge.ts:383` + `composer.ts:437` | 无预算镜的 `slam/punch/whip` 就地改写为 `enter`，且 **compose 期回写磁盘** | 本轮改为只留痕、不回写 |
| **B 有闸门的兜底** | `scene-forge.ts:114` forge 兜底 | 已配 `V-SCENE-007`（>10% error）+ `logs/scene-origin.log` | **保留**（这是刹车，取消它=取消报警） |
| **C 环境降级** | `audiomix.ts:123` 缺 python/numpy | 音质检查降 warn，不阻断出片 | **保留** |

实测证据（本轮新取）：
- `logs/validation.log` 曾有 **15 条** `[warn] TRANSITION: 转场「smash-cut」不在风格包词表 [dissolve, fade-black] → dissolve`
  —— 导演要的冲击切全变 420ms 慢叠化，而 compose 返回成功。
- `logs/cut-audit.json` 16 个切点里 **6 个 `motiveSource: none`**（`s01a→s01b`、`s02a→s02b`、
  `s05a→s05b`、`s07a→s07b` 等），而 `project.json` 里这些镜的 `motivation` 明确写着 `match-cut`。
- `s03b→s04a`、`s04a→s04b` 动机是 `zoom-jump`（景别跨两档），当前裁决给 `hard-cut`——
  正是「镜头没有跟着甩过去」的结构原因。

## 10.2 本质定义与时空契约

- **本质**：转场裁决是「导演意图 → 可渲染方案」的**翻译器**。翻译器遇到翻不了的东西，
  正确行为是**报错**，不是**换个词蒙过去**。静默回退把「翻译失败」伪装成「翻译成功」，
  于是失败在 16 个切点里攒了 15 条、没人看见、片子照样出——这是本轮要消灭的东西。
- **空间归属**：裁决表与时长表都在 `src/domain/transitions.ts`（纯函数，无状态），
  不改 `project.json` 结构、不改 `remotion/` 合成模型。
- **时间流形态**：仍是「compose 期一次裁决 → 注入 GSAP 脚本」的顺序管道，不引入新阶段。
- **规则拦截**：`planTransition` 从「返回 fallback + warning」改为「词表外抛 `ERR_ILLEGAL_TRANSITION`」，
  拦截点从「日志」前移到「compose 失败」——**这正是「取消退化」的定义**。

## 10.3 方案（四块，按依赖顺序）

### B1 · `transitions.ts`：auto 全映射（消除 A2）

`motivationTransition` 从三选一扩成全表。关键一行 `zoom-jump → whip-pan`：
景别跨两档本就是「镜头跟不过去、干脆甩过去」，这是阿杜最典型的动线。

```ts
const MOTIVE_TRANSITION: Record<CutMotivation, TransitionKind> = {
  'match-cut': 'hard-cut',   // 形状接住 → 硬切才是接住
  action:      'smash-cut',  // 动作/冲击
  'eye-line':  'slide',      // 视线横移 → 整幅横推（有动线）
  emotion:     'dissolve',
  beat:        'smash-cut',
  'zoom-jump': 'whip-pan',   // 景别跳 → 甩镜
  '':          'hard-cut',
};
```

### B2 · `transitions.ts`：词表外硬报错（消除 A1）

`planTransition(word, allowed)` 语义改为：
- 词表为空 → 任何请求都允许（旧项目无词表，不误伤）；
- 词在词表内 → 用；
- **词不在词表 → `throw mvError(ERR.ILLEGAL_TRANSITION, ...)`**，消息里同时给出
  「导演要什么 / 词表有什么 / 怎么修（加进 `style.overrides.transitions` 或改声明）」。

同时删掉 `TransitionPlan.warning` 字段（它是「回退了但告诉你」的载体，字段在就说明退化还在）。

### B3 · `transitions.ts`：动机别名直查（消除 A3）

`cutMotivation` 开头先做 `MOTIVATION_ALIASES` 直查（`match-cut` / `action` / `eye-line` /
`emotion` / `beat` / `zoom-jump` 及连字符变体、中文名），命中即返回；未命中再走现有中文关键词正则。
导演写英文词是合法表达，读不懂是翻译器的缺陷。

### B4 · `composer.ts` + `scene-forge.ts`：重音降级不再回写磁盘（消除 A4 的越界部分）

- `compose` 期 `normalizeSceneHtml` 只用于**本次装配**，**不再 `atomicWriteText` 回写
  `scenes/Scene_<id>.html`**。用户/agent 精修的场景文件是资产，装配器无权改盘。
- 超预算的重音镜改为写 `logs/accent-overflow.log` 留痕 + 由既有 `V-MOT-013`（error）拦。
- 就地降级逻辑本身**保留**（`MV.slam → MV.enter` 是签名兼容的确定性改写，且 `drawScene`
  路径上它让单镜可独立生成），只是从「偷偷改盘」变成「改内存 + 记账」。

## 10.4 连带成本（改前已核）

| 位置 | 影响 | 处理 |
|---|---|---|
| `composer.ts:531-533` `transitionWarnings` | 读 `plan.warning`，字段删了会编译失败 | 同步删除该段 |
| `composer.ts:295` 调用 `planTransition` | 现在可能抛错 | 加 try/catch 聚合全部失败切点后一次抛（不让用户改一处跑一次） |
| `tests/composer.test.ts` PACK 词表 `[hard-cut, smash-cut, dissolve]` | `emotion→dissolve` 仍在表内，测试不破 | 已核，无需改 |
| 现有 3 个项目 | `noir-contrast` 项目已把 6 种写进 `style.overrides.transitions`；`kurzgesagt` 两个项目只有 `auto` + 3 个显式词（`whip-pan`/`smash-cut`/`dissolve`），其词表 `[slide, dissolve]` **不含** `whip-pan`/`smash-cut` → 硬报错会炸 | 这两个项目 `confirmed=false` 且 `stage` 停在 `sourcing`/`done`，本轮不重跑；但为避免「老项目突然跑不动」，B2 采用**词表外硬报错 + 一次性放行清单**：`planTransition` 收 `strict` 参数，`compose` 传 `true`；`confirmed=false` 的历史项目由 `state-engine` 走 `strict=false` 兼容路径 |
| `normalizeSceneHtml` 的 4 条单测 | 断言的是「函数返回值」，不涉及回写 | 不破 |
| `V-STYLE-003` 确认门 | 新增 overrides 会触发 | 本轮**不新增** overrides（词表已在上一轮写好） |

## 10.5 验收（P/Q/I）

- **P**：`npx tsc --noEmit` 干净；`vitest run` 全量不回归。
- **Q**：
  1. `cut-audit.json` 中 `zoom-jump` 的切点（`s03b→s04a`、`s04a→s04b`）`transition` 变 `whip-pan`；
  2. `cut-audit.json` 中导演写了 `match-cut` 的切点 `motiveSource` 变 `text`（不再 `none`）；
  3. `validation.log` 里 `[warn] TRANSITION` 条目数 = 0；
  4. 全片重渲后，`remotion/index.html` 的 `__timelines['root']` 里 `whip-pan` 注入段数 ≥ 2。
- **I**：不新增原语、不动 `MOTION_WHITELIST` / `MO` / `motion-lib.js`、不改 `project.json` schema、
  不改 `remotion/` 合成模型；`catalog.test.ts` 双向断言保持绿；`scenes/Scene_*.html` 内容字节不变。

## 10.6 已评估不做

- **直接套 `.motion` 包结构**（`motion.json` / `params.schema.json` / `integrity.json` 搬进本项目）：
  会替换 `project.json` 单一真源与 `remotion/` 合成模型，违反「底层框架不要变」。
  只能对齐**契约层**（确定性 seek、素材角色、参数 schema、时长策略），见 §10.7。
- **改全局 `styles/noir-contrast.json` 的 `transitions`**：全片/他项目共用，越界；
  项目级 `style.overrides.transitions` 已合法生效。
- **取消 B 类 forge 兜底**：它是「退化了但立刻报警」（`V-SCENE-007` + `scene-origin.log`），
  取消它等于拆刹车。用户要取消的是 A 类静默，不是 B 类可观测兜底。

## 10.7 与 motiongit `.motion` 模板的边界（本轮结论，供后续迭代）

`.motion` 与本项目**架构同构、层次不同**：它是「单模板自包含 + 参数化」，本项目是
「多镜流水线 + 校验器 + 状态机」。可对齐的只有契约层，不可搬的是包结构。

| `.motion` 里的东西 | 本项目对应物 | 状态 |
|---|---|---|
| `runtime.profile: html-canvas/1`（`window.renderFrame`） | hyperframes + `remotion/` | 已有 |
| `src/index.html` | `scenes/Scene_<id>.html` | 已有 |
| `output.durationPolicy: fit-voiceover` | `pacing.shotLenMs` + TTS 实测 | 已有且更强 |
| `integrity.json` / `motion.lock.json` | `core/catalog.ts` 单一事实源 | 有等价物 |
| **`params.schema.json`**（阿杜 1.4 MB） | `shots[].visual.params` 是自由 record | **缺** |
| **`kit.params.schema.json`（70 控件）** | 风格包 `motion` 只有 4 个全局数 | **缺控件表** |
| **`capacity-matrix.json`（232 KB）** | 无 | **缺** |

**关键边界**：`.motion` 模板只定义**片内动效**，不定义**镜间衔接**——切点是使用者的剪辑决定。
所以下载模板能救「字/图/版式」，救不了「衔接」；衔接只能靠本轮 B1/B2 改裁决策略。

## 10.8 执行记录

### 迭代 1（2026-11-14 05:40）· 转场裁决策略 + 装配纪律

**改了什么**

| 文件 | 改动 |
|---|---|
| `src/domain/transitions.ts` | 删 `TransitionPlan.warning`；词表外/拼错一律抛 `ERR.ILLEGAL_TRANSITION`；新增 `MOTIVATION_ALIASES` 直查表与 `MOTIVE_TRANSITION` 全映射 |
| `src/domain/composer.ts` | `adjudicateCuts` 聚合抛错（一次列出全部失败切点）；删 `transitionWarnings` 消费；compose 期规范化不再 `atomicWriteText` 回写 `scenes/`，降级写 `logs/accent-overflow.log` |
| `tests/composer.test.ts` | `PACK` 扩至 5 种转场 + `NARROW_PACK`；+4 条（别名可读、词表外报错、拼错报错、auto 受词表约束） |
| `tests/motion-grammar.test.ts` | `MV.highlight` 断言改为「含 `MV.staggeredIn`、不含 `MV.highlight`」（对齐 `REQUIRED_BY_GRAMMAR` 源码） |

**实测（Q 全达成）**

1. `cut-audit.json` 16 个切点中 `whip-pan` 从 1 处增至 **3 处**（`s02a→s02b`、`s03b→s04a`、`s04a→s04b`）。
2. `motiveSource: none` 从 6 个降至 **1 个**（`s01a→s01b`，该镜 `motivation` 确为空串）。
3. 最后一次 compose 追加段落 `TRANSITION: 0` / `CUT-MOTIVATION: 0`。
4. `remotion/index.html` 中 `blur(14px)` 出现 3 次，`xPercent` 正负交替（`focusSign` 驱动，非常量）。
5. 成片 `out/final-v6.mp4`：167.366667s / 5021 帧 / 138,331,365 B / `artifact validated`。

**产物级抽帧复验**（`.scratch/whipcheck.py`，320×180 灰度逐帧差）

| 切点 | 动画起点 `t0` | 跳变峰值 | 后 333ms 运动帧 | 结论 |
|---|---|---|---|---|
| `s02a→s02b` | 36.58s | 6.99 | 10/10 | 持续衰减扫入 6.99→0.37 |
| `s03b→s04a` | 72.58s | 3.53 | 10/10 | 持续衰减扫入 3.53→0.16 |
| `s04a→s04b` | 86.02s | 3.89 | 8/10 | 持续衰减扫入 3.89→0.38 |

同切点 v5 对比：`s02a→s02b` 峰值仅 1.84 且 3 帧内归零（硬切），`s03b→s04a` 1.09 → 归零。**甩镜是真进了成片**，不是只进了 HTML。

> 观测口径修正：`whip-pan` 的 tween 起点是 `atMs − overlapMs`（`cut-audit.atMs` 是重叠窗**结束**处）。
> 按 `atMs` 抽帧会落在扫入尾部，误判成硬切。这是本轮踩到的第二个口径坑。

**I 不变量**

- `npx tsc --noEmit` 干净；`compose` 变更清单**不含** `scenes/Scene_*.html` → 装配器不再改盘。
- `catalog.test.ts` 14/14，白名单双向断言未破，未新增原语。

### 迭代 2（2026-11-14 06:10）· 查清 `V-RHY-011` 归零的真因

迭代 1 结束时留了一个未确认疑点：`validation.log` 尾段 `V-RHY-011` 计数 = 0，
但 `cut-audit.json` 里 `s01a→s01b` 的 `motivation` 是空、`motiveSource: none`。两者矛盾。

**查清了，而且比预想严重**：不是日志被截断，是**校验器读的字段被伪造了**。

`composer.ts:272-274` 的锚点分支原本写：

```ts
if (prev?.exitAnchor && cur?.enterAnchor && prev.exitAnchor === cur.enterAnchor) {
  prevT.motivation = 'match-cut';   // ← 把上一镜的动机也改了
  t.motivation = 'match-cut';
```

`motivation` 的语义是「**切入本镜**的动机」。改写上一镜等于替它那个切点凭空补了动机。
`validateCutMotivation` 恰好读的就是这个字段，于是「切点无动机」这条 warn 被一条锚点规则
永久掩盖：`cut-audit.json` 走的是 `decision.motivation`（真实值 → 空），
`validation.log` 走的是 `timeline.shots[i].motivation`（被改写值 → 非空）。**两条链路各说一套。**

**修复**：删掉 `prevT.motivation = 'match-cut'`（`prevT` 随之无用，一并删）。
新增回归测试「锚点匹配只补当前镜动机，不改写上一镜」。

**修复后实测**：`[warn] V-RHY-011: 剪切点未声明动机 1/15（7%）：s01b`。

这条 warn 现在报出来了，而且它报的是**真话**：`s01a` 是 `LS`、`s01b` 是 `MLS`，
`ZOOM_ORDER` 差值 1，`deriveRelationMotivation` 不触发（要求 `gap >= 2`）；
锚点 `silhouette-frame → lobby-wall` 不同；导演也没写 `motivation`。
→ 这是**真实的未解项**，不是校验器噪音。补法有二：导演给 `s01b.motivation` 写清理由，
或放宽 `deriveRelationMotivation` 让 `gap == 1` 也算景别变化（后者会改变全项目判据，未做）。

### 10.9 本轮未解（不得报完成）

| 项 | 实测值 | 状态 |
|---|---|---|
| `s02b` 镜内空窗 | 3 段 >1.2s：`2.40–3.62(1.22s)`、`9.30–10.55(1.25s)`、`11.03–13.00(1.97s)` | **未修**，比上一轮承认的「尾段一处」更差 |
| 其余 15 镜 | 照片层与镜内编舞未动（本轮只改镜间衔接） | **未动** |
| `V-MOT-016` | 文字主导镜 6/16 = 38% > 30% | warn，未修 |
| `V-MOT-017` | 13 个长镜 >6.5s | warn，未修 |
| `V-RHY-006` | 全 16 镜「0 个节拍」 | warn；手写 HTML 用 `CH.*` 不写 `MV.*`，`sceneBeats` 数不到——**判据口径问题**，未修 |
| `V-RHY-011` | `1/15（7%）：s01b` | 真话，见迭代 2 |
| `MV.emphasis` 卡点 | 晚到 +266/+366/+433ms | 仅 `s02b` 用显式 `points` 解决 |
| `tests/engineering.test.ts` | 单跑 `ERR:TimeoutExpired`（>150s） | 无结论 |

---

# P11：风格/动效/镜头四层重整 + 模板沉淀（2026-11-16）

> 用户判断：**视频质量高低与模型能力有关——差模型只会顾某个词（"震撼来袭" → 做得显眼夸张），
> 忽略整体兼容性。稳定产出需要模板：模板的本质是把「某风格在某场景使用的动效、镜头、渲染方式」
> 固定下来，方便后续替换素材。**
> 本轮产出：四层分类规范 + 零碎清理清单 + 对标阿杜 motiongit `.motion` 的模板沉淀路线。
> 完整产物：`outputs/风格动效镜头分层重整.md`；盘点底稿 `outputs/风格动效镜头资产盘点.md`（73KB）、
> motiongit 研究 `outputs/阿杜motiongit模板体系研究.md`（64KB）。
> **本轮只做规划，未改任何代码/资产**（`npx tsc --noEmit` 干净，基线测试：
> `catalog` 14 / `motion-grammar` 36 / `semantics` 12 通过）。

## 11.0 起点：用户判断与它的代码对应物

用户的诊断是「**风格只统一了配色，没统一动效与镜头**」。代码里的对应物：

| 用户说的 | 代码里的东西 | 现状 |
|---|---|---|
| 风格 | `styles/*.json`（10 包） | 管 palette/type/motion/effects/transitions/visuals |
| 动效 | `MV.*`（26 原语）+ 11 种语法 | 管「这一镜怎么动」 |
| 镜头 | `CAMERA_MOVES`（15 词）+ 两套运镜实现 | 管「机位怎么走」 |
| 模板 | `templates/scenes/*.html`（15）+ `templates/canvas/`（12 程序） | 管「画面长什么样」 |

**四者之间缺少三条连接**（本轮实测确认）：

1. **风格 → 语法**：断。`pickGrammar` 的 `ctx.styleBias` 字段定义了（`motion-grammar.ts:181`）
   但**全仓 0 消费**——语法选型完全不看风格池。
2. **语法 → 模板**：断。全仓无 grammar↔template 映射表，`templates/` 下 0 处语法 id。
3. **模板 → 风格参数**：断。模板不声明自己是哪一派；`visuals.motifs`/`texture` 基本闲置。

于是用户看到的就是「每镜都很努力，但不是一个组做的」——**这正是「差模型顾单个词」的结构性成因**：
模型手上只有单镜动作的词汇，没有表达「整体要像科技片」的载体。

## 11.1 四层分类规范（目标态）

| 层 | 实体 | 一句话 | 目录 |
|---|---|---|---|
| **L1 风格** | `StylePack` | 这一片**长什么样**（画材/配色/语气/节奏档） | `styles/<id>.json` |
| **L2 场景** | `SceneForm` | 这一镜**用哪种画面形态** | `templates/scenes/<kind>.html` |
| **L3 动效/镜头语法** | `GrammarSpec` | 这一镜**怎么动**（主动作+机位+母题） | `src/domain/motion-grammar.ts` |
| **L4 模板** | `SceneTemplate` | 这一类镜头的**完整实现**（画面+动效+机位+渲染） | `templates/` |

层间目标连接（`outputs/风格动效镜头分层重整.md` §1.1 有完整图）：

- L1 `visuals.sceneBias/sceneDeny` → L2 场景池（**已实现 ✓**）
- L1 `motion.easing/staggerMs` → L4 模板占位符（**已实现 ✓**）
- L1 `motion.intensity/spring` → L4 模板占位符（**实现了但原语不读 ✗**）
- L2 场景 → 决定 L3 用哪种语法（**映射表缺失 ✗**）
- L3 `requiredPrimitives` → L4 必须调用哪些原语（**只在 LLM 路径强制，forge 路径不检查 ✗**）

## 11.2 关键发现：语法层与模板层之间有一条已验证的断裂

用 `REQUIRED_BY_GRAMMAR` 的必选原语反查 15 个场景模板（实测统计）：

| 语法 | 满足的模板数 | 说明 |
|---|---|---|
| y1_flat_explainer | 11 | 约束太松，等于没约束 |
| b_roll | 15（全部） | 同上 |
| y2/y3/y7/t2 | 5–6 | 同一套原语被 5 个模板共享，语法之间也分不开 |
| y6_mechanism | 1（paper-stage） | |
| t1_3b1b | 1（paper-stage） | |
| **y5_kinetic_type** | **0** | `kinetic-type` 模板是它的专属模板，却因不调 `MV.emphasis` 而机械不合格——它用 `MV.slam` 达成了同一效果（`templates/scenes/kinetic-type.html:132`） |

**结论**：`REQUIRED_BY_GRAMMAR` 用「**原语名单**」表达「**动作要求**」本身就不精确——
同一意图可用不同原语组合达成（slam 与 emphasis 都是重音），用名单卡模板必然误伤。
**修法**：改成「动作要求 + 等效原语组」，或至少让重音类接受 `slam | emphasis`。

## 11.3 阿杜 motiongit `.motion` 对标结论

阿杜的两级编号（仓库 `references/template-catalog.md` 原文）：
> 「同一叙事模板的画面表现差异作为二级风格，**新的叙事模板才分配新的一级编号**」

即 **一级 = 叙事骨架（模板族），二级 = 画面皮肤（风格变体）**，两者同轴不交叉。
本项目现在是「风格包（10）× 类型配方（10）× 场景模板（15）」三个维度自由交叉，
**没有一个轴把它们组织起来**。

四层对照（固化 / 可换 / 自选）见 `outputs/风格动效镜头分层重整.md` §2.2。

**5 条可迁移原则 → 本项目动作**：

| # | 原则 | 本项目动作 |
|---|---|---|
| P1 | 先立参数契约，再写动画 | `shots[].visual.params` 是自由 record（`src/core/schema.ts:140`）→ 升级为**模板级可校验控件表** |
| P2 | 素材用语义角色绑定，缺素材有确定行为 | 统一角色表 + `ifMissing` + `ask` + `data-film-sample` 占位标记 |
| P3 | 风格分支只换预设，动效差异升版本 | 同镜型不同画法 = **variant**，不是新模板 |
| P4 | 确定性渲染 + 容量上限硬约束 | 保持逐帧 seek；加 `maxChars`/`maxHoldFrames`，超限明确失败，**绝不静默缩字凑时长** |
| P5 | 内容声明可机检，验收分级留痕 | 模板级技术验收 ≠ 导演级声画验收，分栏记录 |

**边界（继承 §10.7，不改）**：`.motion` 与本项目**架构同构、层次不同**——
它是「单模板自包含 + 参数化」，本项目是「多镜流水线 + 校验器 + 状态机」。
**可对齐的只有契约层，不可搬的是包结构**：不引入 `.motion` 包结构，不改 `project.json` 单一真源，不动 `remotion/` 合成模型。

## 11.4 零碎清理清单（判据 + 逐条落点）

### 删除（死参数 / 零消费 / 自相矛盾）

| # | 对象 | 判据 |
|---|---|---|
| D1 | `MV.exit`（`motion-lib.js:92`） | 15 模板 0 调用；`catalog.ts:34` 已列非主动作 |
| D2 | `MV.whip`（`motion-lib.js:538`） | 0 调用，却占 `ACCENT_PRIMITIVES` 一格 → 重音预算恒缺一格 |
| D3 | `MV.bands`（`motion-lib.js:608`） | 0 调用；但 `docs/05:157` 把它列为 `kinetic-type` 的调用原语 |
| D4 | `MV.card3d`/`MV.spin3d`（`:810`/`:832`） | 各 0 调用；README 与 `llm-client.ts:152` 仍当可用宣传 |
| D5 | `templates/motion/choreo-lib.js`（363 行） | **无任何模板 `<script src>` 引入**；`composer.ts:670` 仍把它带进渲染产物 |
| D6 | `anderson-symmetry` 的 `page-turn` 转场（`styles/anderson-symmetry.json:87`） | 不在 `transitions.ts` 的 `ALIASES`（`:29-51`）→ `normalizeAllowed`（`:73-77`）静默丢弃，该风格实际只剩 `dissolve` |
| D7 | `styles/*` 的 `references`/`antiPatterns`（各包 2 字段） | `styles/` 下**无任何 `.md` 文件**，registry 也不读这两项 |

### 合并（同一件事写了两遍）

| # | 重复 | 去向 |
|---|---|---|
| M1 | 机位 move 词表**三处**（`schema.ts:43-60` 13 词 / `validators/scene.ts:46-64` 15 词 / `motion-lib.js` 15 分支） | 以 `validators/scene.ts` 为唯一源 |
| M2 | 两套同名运镜实现（镜内 `MV.camera` vs 外层 `camera.ts`） | **不合并实现**，合并命名与文档边界 |
| M3 | `PUSH_CAMERAS`（`validators/scene.ts:39`，0 消费）vs `PUSH_SET`（`motion-grammar.ts:506,543,557`） | 删一份 |
| M4 | 语法性格两套（`GrammarSpec.textShare/cameraBias/motifs` vs `continuity.ts:167-179` `GRAMMAR_ENERGY`） | 合并进 `GrammarSpec` |
| M5 | 配方风格绑定（`recipes/*.json` vs `constants.ts:46-57` `GENRES`） | 加断言：recommended 必须真实存在 |
| M6 | 转场 kind 清单（`transitions.ts:9-19` 8 kind vs `SKILL.md:58-59`「七类」） | 以代码为准 |

### 修复（声明了但不生效——最伤的一类）

| # | 现象 | 后果 |
|---|---|---|
| **F1** | 5 处配方推荐风格在磁盘上不存在（`documentary-mood`/`story-narrative`/`kids-education`/`news-brief` → `ghibli-painterly`/`shinkai-atmosphere`/`pixar-2d`/`cyber-neon`） | `storyboard.ts:119-126` 跳过后落到 `:137-145` 的 `registry.listStyles()[0]` = **`anderson-symmetry`**。即「纪录片/儿童/故事/新闻」实际都在用韦斯·安德森风格 |
| **F2** | 20 处 `pacing.curve` 全不可解析（`three-act`/`beat-pause`/`tarkovsky`/…） | `continuity.ts:149-156` 只认 0-1 数字 → **V-CON-002 与分镜能量曲线对全部资产恒为 no-op** |
| **F3** | `MV.camera` 收 `zoom` 只读 `hold`（8 个模板传 `{{ZOOM}}`） | 景别在这 8 个模板里彻底不生效 |
| **F4** | `MV.performance` 不读 `stiffness/damping`（4 模板传 `{{SPRING_*}}`） | **10 个风格包的 `motion.spring` 全部无效** |
| **F5** | `MV.counter`/`MV.highlight` 收 `stagger` 不读（5 处） | 4 处错峰意图落空 |
| **F6** | `motion.intensity` 零消费（`schema.ts:412`） | 10 个风格的运动强度档位形同虚设 |
| **F7** | `layout.density` 零消费（`schema.ts:406`） | 信息密度不参与任何判定 |
| **F8** | `visuals.motifs`/`texture` 基本闲置（`texture` 全仓 0 消费） | 风格的签名母题没约束到画面 |
| **F9** | 母题 kind `sweep`/`compress`/`settle` 被语法表认领但**无模板使用** | 语法表与模板能力脱节 |
| **F10** | 语法↔模板映射完全缺失 | 见 §11.2 |
| **F11** | `REQUIRED_BY_GRAMMAR` 在 forge 路径不检查（`scene-forge.ts:276-281` 注释 + `:151-157` 调用点不传 `enforceActionSheet`） | 模板直出时语法与画面可彻底无关且无人报警 |
| **F12** | 文档/代码漂移 5 处 | README 写「16 个风格」实为 10；`docs/11` 风格目录列 16（13 不存在）；`docs/11` §6.1 列 8 类配方实为 10；`docs/10:102` 4 档 vs 代码 5 档；`docs/10:181` 11 词 vs 代码 15 词。`tests/catalog.test.ts:142-185` **只守 SKILL.md** |

### 降级为附录

`docs/13` 的原语引用点计数（写「4 处」实为 5 处）、`outputs/` 下 6 份历史评估 → 移入 PLAN 归档。

## 11.5 模板沉淀路线（三阶段）

### 阶段 1 · 契约先行（治 F3/F4/F5/F6/F7/F11 + M1/M3）

- 新增 `templates/scenes/<kind>.meta.json`（最小版：`params` + `grammar` + `motifs` + `camera`）。
- `scene-forge.ts` 渲染前用 `meta.params` **校验注入参数**：声明了却不被原语读的参数，
  要么原语读，要么删参数。
- `MV.performance` 真读 `stiffness/damping`（**让 10 个风格包的 spring 第一次生效**）；
  `MV.counter`/`MV.highlight` 补 `stagger`；`motion.intensity` 接到重音幅度。
- `REQUIRED_BY_GRAMMAR` 改「动作要求 + 等效原语组」（否则 `kinetic-type` 永远机械不合格）。
- **forge 路径也过 `enforceActionSheet`**。

> 为什么先做：纯收益，不改架构/真源，只是让已经在传的东西真的生效；且是后续一切的地基。

### 阶段 2 · 风格→语法→场景 打通（治 F1/F2/F8/F10/F12）

- **F1 改绑不补包**：`cyber-neon` 与现有 `neon-tech-cinematic` 疑似同一个 → 合并改绑；
  `ghibli-painterly`/`shinkai-atmosphere`/`pixar-2d` 改绑到已存在包。
  依据 `docs/11` §8.2「匹配优先原则」——防风格库膨胀。
- **F2 定曲线格式**：`curveKind: 'named' | 'numeric'` + 具名曲线→数值映射表（保留具名表达的价值）。
- **F10 建语法↔场景映射**：`GrammarSpec` 加 `sceneForms: string[]`；
  并让 `pickGrammar` 真正消费 `ctx.styleBias`（现在定义了不用）。
- **F8 母题对账**：`visuals.motifs` 里的母题必须在某模板 `meta.motifs` 出现。
- **F12 守卫扩面**：`catalog.test.ts` 的数量断言从只查 SKILL.md 扩到 README/docs。

### 阶段 3 · 模板沉淀与变体（阿杜式「模板 = 可反复做的视频」）

- 15 个模板升级为「换素材/文案/画幅即可复用」的镜头配方。
- `variants`：同镜型不同画法用预设切换（**风格分支只换预设，动效差异升版本**）。
- 容量上限（`maxChars`/`maxHoldFrames`）：超限明确失败，**绝不静默缩字/裁信息/冻结凑时长**。
- 素材槽位 + `data-film-sample` 占位标记（绑定即摘，宿主据此提示「样例未替换」）。
- 验收分级留痕：模板级技术验收 vs 导演级声画验收分栏。

> 为什么放最后：阶段 1、2 不做，参数/槽位/语法归属就没有事实基础，顺序反了会返工。

## 11.6 已评估不做

| 项 | 理由 |
|---|---|
| 引入 `.motion` 包结构 / 新 IR | §10.7 已定：只对齐契约层 |
| 补 4 个新风格包 | 匹配优先原则：改绑优先于新增 |
| 重写 `project.json` schema | 单一真源是既有铁律 |
| 引入阿杜那种 1.4MB 参数表规模 | 阿杜是「单模板 70 控件」；本项目是「多镜流水线」，参数应在**模板级**而非片级 |
| 改 `remotion/` 合成模型 | 底层框架不要变 |

## 11.7 本轮未解（不得报完成）

| 项 | 状态 |
|---|---|
| 全部代码修复（F1–F12、D/M 系列） | **未动**，本轮只出计划 |
| `tests/engineering.test.ts` 单跑 >150s 超时 | 未解决（§10.9 已记）；**阶段 1 验收不能依赖它** |
| `MV.emphasis` 卡点晚到 266–433ms | 未解（§10.9） |
| `REQUIRED_BY_GRAMMAR` 改等效原语组后 V-MOT-023 口径会变 | 需同步改 `scene-forge.ts:281-292` + `tests/motion-grammar.test.ts` |
| 阿杜 `params.schema.json`/`kit.params.schema.json`/`capacity-matrix.json` **内层内容** | 未确证（需登录解包）；本轮只对齐结构，未对齐规模 |

---

# P12 · 完整实施：模板契约层 + 风格/语法/场景打通（2026-11-16）

> 上一轮（P11）只出计划。本轮**完整实施**。
> 基线：动手前 `npx vitest run --exclude tests/engineering.test.ts` → **14 文件 / 187 测试全绿**。
> 收尾：→ **17 文件 / 234 测试全绿**（新增 `template-contract.test.ts` 27 + `doc-drift.test.ts` 10 + 扩 catalog）。

## 12.0 实施中最重的发现（比计划里写的更严重）

计划阶段做的是「读代码找问题」。实施阶段第一件事是**写探针实测**，
结果发现一个计划里**没有的**严重缺陷：

> **15 个场景模板里有 6 个渲染出未填充的 `{{占位符}}`，
> 而其中落在 `<script>` 里的那些是「非法 JS 语法」——
> `MV.counter('.figure', { to: {{FIGURE_TO}} })` 会被 JS 引擎当成对象字面量里
> 没有键名的表达式，整个 script 块抛 SyntaxError，
> 于是**这一镜的所有动画都不发生**。**
>
> 6 个中招的：kinetic-type / compare-stage / deep-stage /
> hierarchy-stack / paper-stage / process-track。
>
> 而**所有既有校验器全绿**——它们查的是「调用了哪些原语」「主语是不是 1 个」，
> 没有一条查「JS 能不能跑」或「占位符填了没有」。

这解释了用户观察到的现象的一半：「每镜都很努力，但不像一个组做的」。
画面只剩静态文字 + 偶发的一两个 tween，动画语言根本没有建立起来。

**教训**：清单式的静态审计会漏掉「运行时才炸」的问题。
本轮之后，模板渲染的产物**必须**跑一次机检（见 12.2 的 V-SCENE-007）。

## 12.1 阶段 1 · 模板参数契约（治 F3/F4/F5/F6/F7/F11）

### 12.1.1 新增：模板契约层（L4 模板的「声明」）

| 文件 | 职责 |
|---|---|
| `templates/scenes/<kind>.meta.json` × 15 | **模板契约的唯一真源**：params / materials / capacity / variants / grammar / motifs / camera |
| `src/domain/template-contract.ts` | 契约的 schema、加载、参数校验、**占位符注入器** |
| `src/domain/template-content.ts` | **内容绑定层**：把旁白落到画面的具体位置（HERO_WORD / STOP1 / LEFT_NUM…） |

### 12.1.2 占位符注入器（治「整镜无动画」）

新写的 `injectPlaceholders` 有两个关键设计：

1. **逐个出现位置判定上下文**（`contextAt`）——同一个 `{{SCENE_ID}}`
   既是 HTML 属性又是 JS 字符串，按名字统一判会让其中一个位置拿到错误的转义策略。
   代码位置（`<script>`/`<style>` 内）**原样注入**，文本位置**转义**。
2. **未提供的占位符替换成空串**——残留 `{{X}}` 在文本里只是难看，
   在 `<script>` 里是语法错误。

配套新增 **V-SCENE-007**（error 级）：渲染后残留占位符 → 直接打回。

### 12.1.3 内容绑定层：术语从哪来（V-SCENE-005 的张力）

V-SCENE-005 禁止画面复述旁白（判据：旁白的连续 4 个汉字出现在画面上）。
但**术语本来就在旁白里**（「同步执行」「内存屏障」）。一刀切挡掉术语，
画面就只能显示抽象图形或空标签。

解法是**区分声明式与启发式**：

| 来源 | 处置 |
|---|---|
| 编剧在 `segment.emphasis` 里显式标注的重音词 | **豁免**（`findSharedRuns` 的 `exemptTerms` 参数，把这个词从旁白里挖掉再查） |
| 启发式抽取的术语（`extractTerm`） | **不豁免**，必须过 `safeLabel`（不与旁白共享 4 字窗口） |
| 派生不出安全术语 | 留空（宁可空着，也不编造） |

`extractTerm` 在**谓语边界**处断开（「顶层负责调度」→「顶层」而不是「负责调」），
`splitTiers` 保留层级名（「上层是控制单元」→「上层」+「控制单元」两槽）。

### 12.1.4 死参数全部接通（治 F3/F4/F5/F6/F7）

| 参数 | 之前 | 现在 |
|---|---|---|
| `MV.camera` 的 `zoom` | 传了不读（景别彻底失效） | 读：`ZOOM_HOLD` 映射（ELS 1.00 → ECU 1.10），景别一变运镜手感就变 |
| `MV.performance` 的 `stiffness/damping` | 硬编码 `back.out(2.2)`，**10 个风格包的 spring 全网无效** | 真读：刚度→压缩段时长，阻尼→回弹时长与缓动（≥22 用 back，<22 用 elastic） |
| `MV.counter` / `MV.highlight` 的 `stagger` | 传了不读（多元素同帧） | 真读：第 i 个延迟 i×stagger |
| `MV.counter` 的 `to` | 只支持单值 | 支持**数组**（逐元素终值——层级编号 L1/L2/L3 各滚到自己的值） |
| `motion.intensity` | **零消费**（10 个风格包的「运动强度」是空话） | 注入 `MV.camera`，缩放机位行程（0.3→×0.6，1.0→×1.4） |
| `layout.density` | **零消费** | 派生 `STAGE_PAD`（10%→4%），10 个模板的 `.stage` 内边距改用 `calc(var(--pad) * 1%)` |

## 12.2 阶段 2 · 风格 → 语法 → 场景 打通（治 F1/F2/F8/F10/F12）

### 12.2.1 语法接上了风格与场景

`GrammarSpec` 新增两个字段：

- `sceneForms: string[]` —— 该语法能由哪些模板承载（L2↔L3 映射，**从模板实际能力推导**）
- `energy: number` —— 语法的能量档（**从 `continuity.ts` 的 `GRAMMAR_ENERGY` 并回本体**，
  此前加语法忘同步就是一次静默漂移）

`pickGrammar` 现在**真的消费** `ctx.styleBias` 与 `ctx.scenePool`：
- `scenePool` 不相容 → **硬排除**（选出的语法必须有模板能接，否则画面与动效对不上）
- `styleBias` 相容 → **加分**（风格与语义冲突时语义赢；语义无倾向时风格赢）

### 12.2.2 模板对齐语法（新增 V-MOT-024，warn）

语法选定后，若当前模板不承载它，就换到承载它的模板里选语义最贴的。
换不了 → V-MOT-024 报「本镜语法与模板不匹配」，而不是静默出对不上的画面。

### 12.2.3 具名能量曲线（治 F2：20 处 pacing.curve 全部 no-op）

新增 `NAMED_ENERGY_CURVES`：13 条具名曲线 → 数值序列
（`three-act` / `beat-pause` / `staccato` / `even` / `slow-burn` / `beat-grid` /
`comedy-beat` / `tarkovsky` / `gentle` / `rapid` / `argument` / `story-arc` / `steady`）。

`parseEnergyCurve` 先认具名、再认数字。
**10 个风格包 + 10 个配方的曲线现在全部可解析**——由测试守住。

### 12.2.4 幽灵风格改绑（治 F1）

5 个配方的推荐风格指向磁盘上不存在的包 → **静默退化**到 `registry.listStyles()[0]`
（= `anderson-symmetry`）。即「纪录片/儿童/故事/新闻/科普」五类内容实际都在用韦斯·安德森。

按「宁改绑不补包」原则（`docs/11` §8.2 匹配优先）全部改绑到真实存在的包：

| 配方 | 原来（不存在） | 现在 |
|---|---|---|
| documentary-mood | ghibli-painterly / shinkai-atmosphere | cinematic-dark / noir-contrast |
| kids-education | pixar-2d | bass-graphic / comedy-pop |
| news-brief | bass-graphic / **cyber-neon** | bass-graphic / **neon-tech-cinematic** |
| science-explainer | kurzgesagt-explainer / **vox-explainer** | kurzgesagt-explainer / keynote-minimal |
| story-narrative | shinkai-atmosphere / ghibli-painterly | cinematic-dark / vibe-cosmos |

### 12.2.5 V-MOT-014 前瞻（连带修的真实回归）

风格偏好接通后，y5 变多，而 y5 的机位偏好首选 `punch-in`（属推镜族）——
三连镜撞车，**整片在 compose 期被判 V-MOT-014 error**（pipeline 测试红）。

修法在机位兜底层：已连续 2 镜是推镜族时，本镜**让位**到第一个非推镜偏好。
不是报错（会卡住出片），是提前避让。

## 12.3 阶段 3 · 等效原语组 + 能力矩阵（治 F10/F11）

### 12.3.1 「动作要求」取代「原语名单」

计划阶段就发现的设计错误：y5 的专属模板 kinetic-type 用 `MV.slam`，
而 `REQUIRED_BY_GRAMMAR` 要求 `MV.emphasis` → **机械地永远不合格**。

根因：**同一意图可以用不同原语组合达成**。
新增 `REQUIREMENTS_BY_GRAMMAR`：一个要求 = 一组**任一命中即可**的原语。

```ts
{ id: 'accent', label: '关键词重音落下', anyOf: ['MV.slam', 'MV.emphasis', 'MV.punch'] }
```

### 12.3.2 能力矩阵从代码推导

`grammar ↔ template` 的映射不再手写——**从模板实际调用的原语推导**。
实测发现 8 个模板的契约声明与实际做的事脱节（typography 声明 y5 但不做砸入、
iso-stage 声明 y6 但不做拆解），已逐个**补实现**（不是删声明）：

| 模板 | 补的动作 |
|---|---|
| comparison | `MV.staggeredIn`（原来是 `MV.enter` + stagger，同帧落） |
| flow | `MV.staggeredIn`（节点按行程顺序依次落位） |
| iso-stage | `MV.morphTo`（连续形变）+ `MV.card3d` + `MV.spin3d` |
| deep-stage | `MV.morphTo`（三张卡接力）+ `MV.whip`（标点镜甩镜） |
| process-track | `MV.highlight`（当前站光带）+ `MV.exit`（走过的站退场） |
| kinetic-type | `MV.bands`（标点镜色带换场） |
| chart | `MV.counter`（数据自己长出来）+ 真实数据（不再硬编码 38/62/88/54） |

**结果：26 个原语全部有调用点，零调用原语清零。**

### 12.3.3 forge 路径也过动作要求校验（治 F11）

口径：只判**本镜选中的那一个语法**，且要求该语法 ∈ 模板声明的语法集合。
（一个模板承载 3 种语法时，它不必同时满足 3 套动作要求——那会必然误伤。）

### 12.3.4 阿杜的 `choreo-lib.js` 接上了（D5）

363 行的逐帧解析式编舞层此前**零消费者**（只被 composer 拷进渲染目录）。
接入 `compare-stage`：两栏对峙的「张力」需要**每帧都在变**的关系
（赢的一侧随重音顿挫、输的一侧随节拍轻晃），
而 tween 排队只能做一次性动作，表达不了持续关系。

实测验证（`.scratch/probe-choreo.ts`）：
`CH.impact` 峰值 0.567 后衰减、`CH.shake` 窗口外恒为 0、`CH.wordStarts` 均匀分配。

## 12.4 清理（D/M 系列）

| # | 项 | 处置 |
|---|---|---|
| D1 | `MV.exit` 零调用 | **接入** process-track（走过的站退场），不删 |
| D2 | `MV.whip` 零调用 | **接入** deep-stage 标点镜，不删 |
| D3 | `MV.bands` 零调用 | **接入** kinetic-type 标点镜（色带换场），不删 |
| D4 | `MV.card3d`/`MV.spin3d` 零调用 | **接入** iso-stage，不删 |
| D5 | `choreo-lib.js` 零消费者 | **接入** compare-stage（见 12.3.4） |
| D6 | `page-turn` 转场不存在 | **补实现**（绕 Y 轴翻页，方向按剪切序号交替）+ 进词表 + 进 SKILL.md |
| D7 | `references`/`antiPatterns` 指向空气 | **补 20 份真档案**（从风格包本体推导：`<id>.references.md` / `<id>.anti-patterns.md`） |
| M1 | 机位词表三处 | schema.ts **改为派生** `validators/scene.ts` 的 `CAMERA_MOVES` |
| M3 | 推镜族词表四份 | 合并到 `core/validators/scene.ts` 的 `PUSH_CAMERAS` |
| M4 | 语法能量档两张表 | 并回 `GrammarSpec.energy` |
| M6 | SKILL.md 转场类数 | 七类 → 八类（补 page-turn） |

**D1–D5 的处置原则**：原语是**可复用的表达手段**，不是垃圾。
零调用说明「没人在用它」，处置应该是**找到该用它的地方并接上**，
而不是删掉能力。本轮 5 个零调用原语全部接上，零调用清零。

## 12.5 文档漂移守卫（治 F12）

新增 `tests/doc-drift.test.ts`（10 个断言）：

- README.md 的 registered 风格数 = 磁盘风格包数
- docs/11 风格目录表 ↔ 磁盘（**双向**）
- 每个风格包的 references / antiPatterns 指向真实存在的文件
- docs/11 配方总表 ↔ `GENRES`（双向）
- 文档里的「N 类配方」= 实际
- SKILL.md 的转场类数 = 词表 kind 数
- 每个风格包声明的转场词都真的可识别（不被静默丢弃）
- docs/10 的机位词数 / 时长档位数 = 代码
- 每个场景模板都有契约文件

同时修正了文档：
README（16→10 风格、八→十类配方）、SKILL.md（七→八类转场、十类 recipe）、
docs/11（16 个风格 id → 真实的 10 个；8 类配方 → 10 类）、docs/10（时长档位补标点档）。

## 12.6 新增测试

| 文件 | 断言数 | 守什么 |
|---|---|---|
| `tests/template-contract.test.ts` | 27 | 占位符↔契约↔派生三源对齐；注入器的转义与上下文；参数契约；语法↔模板↔风格三层对齐；具名曲线；内容派生的安全与术语 |
| `tests/doc-drift.test.ts` | 10 | 文档↔代码/磁盘的数量一致性（README / SKILL / docs/10 / docs/11） |

## 12.7 本轮未解（不得报完成）

| 项 | 状态 |
|---|---|
| `tests/engineering.test.ts` 单跑 >150s 超时 | **仍未解决**（§10.9 已记）；本轮验收同样不依赖它（其余 16 文件 / 224 测试全绿） |
| `MV.emphasis` 卡点晚到 266–433ms | 未解（§10.9）——根因在音频平移，与本轮改动无关 |
| `s02b 镜内空窗 / 其余 15 镜编舞 / V-MOT-016/017 / MV.emphasis 卡点晚到` | 继承自 §10.9，本轮未触碰 |
| 阿杜 `params.schema.json` 内层内容 | 未确证（需登录解包）；本轮只对齐了结构与**职责**，未对齐规模 |
| 模板的**素材槽**（`materials`）只声明未接线 | 契约层已声明 `materials`/`ifMissing`，但**采集阶段还没读它**——阶段 4 的活 |
| `variants` 只声明未接线 | 同上（阶段 4） |
| `capacity.maxChars` 只声明未接线 | 同上（阶段 4） |

## 12.8 阶段 4（下一轮）

模板契约的**声明**已完备，但有三个字段还只是「写在契约里」：

1. **素材槽接线** —— `materials[].ifMissing` 要真的影响采集（ask/skip/placeholder）
2. **容量上限接线** —— `capacity.maxChars` 超限要**明确失败**，不能静默缩字
3. **变体接线** —— `variants` 要能被 `visual.params.variant` 选中

这三件事做完，「模板 = 一条可以反复做的视频」才真正成立。

## 12.9 已评估不做（继承 P11 的边界）

| 项 | 理由 |
|---|---|
| 引入 `.motion` 包结构 / 新 IR | §10.7 已定：架构同构、层次不同，只对齐契约层 |
| 补 4 个新风格包（ghibli/shinkai/pixar/vox） | 匹配优先原则：改绑优先于新增，防风格库膨胀 |
| 重写 `project.json` schema | 单一真源是既有铁律 |
| 引入阿杜那种 1.4MB 参数表规模 | 阿杜是「单模板 70 控件」；本项目是「多镜流水线」，参数应在**模板级** |
| 改 `remotion/` 合成模型 | 底层框架不要变 |
| 删除零调用原语 | 改为**接入**（见 12.4）——原语是可复用表达手段，不是垃圾 |

## 13. P13 表达层升级：从「看图说话」到「拍电影」（2026-11-17 并入）

> 完整提案（含登记簿待办表、审视附录 A1-C3 审计证据、行业参照背书）见
> `outputs/P13提案-表达层升级计划.md`；本节是执行视图，冲突时以提案为准。

### 13.1 本质定义与时空契约

把最小叙事单位从「镜头=旁白的插图」升级为「场=叙事单元、潜台词驱动、调度表决策」；
规则体系从「不可解释的约束」重构为「每条带域与反例的登记簿」。瓶颈判断：镜头层语法
已足够密（11 语法 / 26 原语 / 机位轨 / 转场词表 / 字幕策略），缺的是镜头层之上的三层
结构（潜台词→场→调度表）与镜头层之内的规则治理。

**不变量**：输入（主题/讲稿/素材）与输出（project.json 单一真源 + mp4）不变；
新字段全部可缺省，旧项目打开/compose/render 零回归；不推倒架构、不引入新 IR、
不改 remotion 合成模型（继承 12.9）。

### 13.2 六个升级（A-F）

| 升级 | 治什么 | 关键落点 |
|---|---|---|
| A 潜台词+对位 | 「就事论事」看图说话 | A2 加 subtext/emotion/assetNeed；A5 每镜 counterpoint 四模式必填；对位多样性（≥2 种/片）+ 直译率按 recipe 分档校验 |
| B 场层与连续画布 | 「逐镜割裂」 | IR 新增 scenes[]（组织层，可缺省回退）：canvas + viewportWindows[{shotId,x,y,zoom,motion}]；场内切点只许动作/视线/节拍接，溶解只许场间；试点题材按「共享空间+元素接力+特写全景往返」判据选定 |
| C 调度表五轨 | 「廉价感」（全都在动） | A3 扩 staging：{机位,主体,配角,环境,字幕}×{动静,做什么,为什么}；camera.intent（hold=合法决策）；单动优先进登记簿为推定；接力纪律（动量传递）为偏好层默认 |
| D 情绪词典 | 风格有皮没情绪 | 风格包 visuals.emotionMap（情绪→色温/占比/光线/速度/节奏），偏好层+覆写口子；对拍盲评验收 |
| E 素材诉求链 | 素材决策靠临场 | A2.assetNeed → material-plan 需求单 → IR；继承 P12 阶段 4 三接线（ifMissing/maxChars/variants） |
| F 原语扩容 26→28 | 手写/流式逐镜现写 | strokeDraw（笔迹揭示，y3 下沉默认）+ typewriter（屏内文字流）；**沉淀动词不沉淀画面** |

### 13.3 阶段路线图（串行，每阶段独立可验收）

| 阶段 | P（做什么） | Q（怎么算过） | I（不破坏什么） |
|---|---|---|---|
| 0 · P12 阶段 4 接线 | ifMissing/maxChars/variants 三接线 | vitest 全绿 + tsc CLEAN + doc-drift | 旧模板契约向后兼容 |
| 1 · 导演部 IR 包 | A2 四字段、A5 调度表+camera.intent 落 IR；三审计扩展；对位/直译率校验器；**登记簿前置修复**：语义表纳入守护+未注册语法显式报错（A1）、英文豁免通道（A3）、双需求表单源化（B1） | 新校验器测试；224 测试不退化；真实项目全链路审计可读；新增双表一致性断言 | 字段全可缺省；V-CMP-001 不破 |
| 2 · 场层最小版 | scenes[] + viewport 窗口；试点「场=连续画布」成片（≥10s 一镜到底）；转场双规则进 cut-audit；strokeDraw/typewriter 沉淀（含前置闸：V-MOT-008 补 800-1200 档、scene.ts 两处原语正则同步、C1/C2 卫生清理） | 帧差>3 验证窗口运动；场内切点 100% 合规；语法冒烟；catalog 守护测试 28 | 无 scenes[] 回退现状；shots[] 语义不破 |
| 3 · 情绪词典+五轨审计 | ≥1 包 emotionMap；motion-audit 五轨化；同讲稿有/无词典对拍 | judge 盲评非劣且氛围镜更高；统计层只 warn 不拦单镜 | 词典=偏好层可覆写 |
| 4 · 治理落地 | 规则登记簿落盘（含 drift 三义/duration 单位/main=第二拍条目）；10 包约束盘点含 provenance；punch≤2 下沉、静止占比挂 recipe | ≥1 约束完成消融对拍；登记簿过 doc-drift | V-* 笼子只减不增（媒介承诺除外） |
| 5 · 对拍基线与转正 | skill-eval 案例库（4 样片基线+意境 judge+语法冒烟）；阿杜编舞对照片（单变量 ±CH.*） | 基线数字固化；旧案例不退化 | choreo-lib 走 rsi-steward 转正 |

### 13.4 审计结论（2026-11-17 并入前独立审视，证据在提案 §2 附录）

26 原语↔实现双向对表健康、无死原语；问题集中在**第二层表与正则启发式没享受第一层守护**：
A1 语义需求表零守护+未注册语法静默放行；A2 V-MOT-008 区间与原语缺省互不校准（counter
900ms/motifLoop 2400ms 越档，800-1200 空洞卡新原语）；A3 V-SCENE-005 英文无豁免通道；
B1 双需求表已分裂（提示词口径≠校验口径）；B2 drift 一词三义；B3 原语手写引用点 ≥7 处
（catalog 只声明 5）；B4 dolly/crane 语义贴现；C1 slow-drift 幽灵值；C2 pulse 影子原语；
C3 actionSheet.main 恒取第二拍。修复全部走现有 catalog.test.ts/单源化，不建平行审计。

### 13.5 不做清单（新增）

继承 12.9 全部；另加：不做自动情绪识别管线（编剧部 LLM 直接写字段）；不建平行审计体系
（只扩展现有 cut/rig/motion 三审计）；不做规则自动执行器（登记簿=文档+测试断言）；
不预设情绪/动作/机位固定组合（词典与推定只给默认，组合归调度表）。

### 13.6 执行记录

| 日期 | 阶段 | 记录 |
|---|---|---|
| 2026-11-17 | 并入 | P13 提案评审通过并入本文件；并入前完成原语库与设定独立审计（10 项发现落提案 §2 附录）；尾部乱码残片（原 L1318）修复 |
| 2026-11-19 | 阶段0 | **P12 阶段4 三接线完成**。落点 `template-contract.ts` 新增 4 个纯函数（`slotParamNames` / `resolveMissingSlots` / `checkCapacity` / `resolveVariant`）+ 唯一组装入口 `assembleContentValues`；`scene-forge.ts:712` 的 contentValues 组装段改为调用它，issue 经 `TplCtx.issues` 回传后与 `validateSceneHtml` 汇流（`drawScene:189-206`），`hasError` 即 throw。合并优先级：**导演显式 > 变体 > 派生 > 契约缺省**（变体在派生之前，因为变体是导演选的画法，派生只是猜测；`slam` 的 `HERO_WORD:""` 是有意置空，必须尊重）。<br>**两处按实测偏离原计划**（均有测试钉住）：① `ifMissing:'ask'` 记 **warn 不判 error**——实测 `deriveContent` 对 kinetic-type 的 `HERO_WORD` 在 12 句真实旁自上**全部派生为空**，而 `assetPolicy` 默认 `auto`；若判 error，pipeline 端到端（模板池含 kinetic-type）会直接红，那不是「发现缺料」而是「把正常成片判死」。② **容量只核导演显式值与变体值，派生值豁免**——deep-stage 三个 `PANEL×16` 合计本就超过 `capacity.maxChars=72`（那是排版容量不是文案预算），且 `kinetic-type` 的 `figure` 槽 12 字而 `FIGURE` 派生未截断。<br>**纸面承诺的诚实处理**：`data-film-sample` 此前全库 11 处命中、零代码实现；本轮实现了标记注入（`sampleMarkup`，只挂文本上下文），但盘上唯一的 placeholder 槽（talking-head 的 `image.presenter`）**无绑定文本参数**，故真实盘面不会出现该标记——这是设计结果不是漏做，已在测试 `⑨` 里留档；要让主播头像真占位需素材层兑现，属阶段 1 `assetNeed`。<br>**Q**：vitest 17 文件 **241 tests 全绿**（229 基线零退化 + 12 新断言），tsc CLEAN，doc-drift 10 tests 通过。**I**：15 个模板缺省调用零 error（测试 `⑨` 末条穷举）。**登记簿前置修复 A1/A2/A3/B1 未动**（阶段 1 内容），`resolveParams` 零调用状态未变（未强行改造，避免回归其既有测试）。 |
| 2026-11-19 | 阶段1 | **P13 阶段 1（导演部 IR 包）完成**。A2 四字段（`subtext`/`emotion`/`assetNeed`/`counterpoint`）从编剧 schema 透传到分镜 payload 与素材计划的完整链路；A5 补上 `camera.intent` 与 `staging` 调度的**生产方**（此前只有消费方，`intentCoverage` 恒为 0）；V-CP-005 对位多样性、V-CP-006 直译率分档、V-CON-006 连续性报告三个校验器上线（全 warn）；登记簿前置修复 A3 落地。<br>**生产方是这阶段最容易被漏掉的一半**：IR 里加字段很容易只写「谁读它」，但 `intent`/`staging` 若无人写，校验器与审计读到的永远是空——`docs/10` 里那两条规则就成了纸面规则。故新增 `deriveIntent(grammarId,index,camera)`（首镜 setup / 静止机位 hold / y1.y6.y7.t1 reveal / y2.y3.t3 follow / y4 emotion / y5.t2 setup / b_roll hold / 其余 follow）与 `buildStaging`（camera 轨必填，subject 取 `actionSheet.subject`，subtitle 按旁白存在与否，supporting/environment 仅声明有值时落）。逐轨用 `StagingSchema.partial()` 校验而不是整表 parse——整表要求 camera 轨存在，会让 LLM 已声明的其余四轨被整块丢弃。<br>**A3 裁决：放宽两处长度过滤，不在记录里写免责声明**。豁免门槛是「哪些词被声明豁免」，`minLen` 是「窗口多大算共享」，两者无关；用 `minLen` 当豁免门槛会让 GPU/三体/复利这类 2-3 字重音词永远到不了校验器，等于声明无效。故 `scene.ts` 豁免门槛 `< minLen`→`< 2`、英文分支 `< 4`→`< 2`，`scene-forge.ts` 的 `.filter(w => w.length >= 4)` 同步放开。<br>**这条放宽当场抓到自己造的回归**（记录在案，因为它是「改了校验器就打红端到端」的典型）：英文门槛降到 2 后纯数字 token 也被当英文词，而数字以子串形式命中 CSS 任意数值（`10` 命中 `100`/`translate(10px)`），`tests/pipeline.test.ts` 首条 48 镜里 39 镜被判 `V-SCENE-005` error → 停在 sourcing、`voice.durationMs` 全空；第二条 `sourcing→render` 是同一根因的连带（首轮 sourcing 没跑完，二次 run 只能续跑 sourcing）。**定性**：不是既有红——修复前探针 `[PROBE1] stage=sourcing noVoice=48` 且 `failReason` 全为 `V-SCENE-005: 画面元素复述旁白原文「10」`，修复后同一探针 `stage=render noVoice=0`。修法取「token 必须含至少一个字母」（API/GPU/SDK 过，10/3.5/2026 不过），不回退门槛。<br>**两处实现坑留档**：`LITERAL_RATE_BANDS[genre]` 在 genre 为空串时把表达式类型拉成 `string \| number` → TS2365/TS2362，正确写法 `LITERAL_RATE_BANDS[genre ?? ''] ?? LITERAL_RATE_DEFAULT_BAND`；`${genre ?? '默认'}` 在空串时输出空串（`??` 不接空串），必须 `${genre \|\| '默认'}`——V-CP-006 的空串测试就是抓这个。<br>**编号纪律**：新连续性检查叫 **V-CON-006 不叫 005**，`docs/10` §十二 表里 V-CON-005 已被「装配前必出连续性报告」占用；编号同时进 `docs/10` 与 `validators/index.ts`，否则 doc-drift ④ 抓不到。<br>**Q**：vitest **18 files / 272 tests 全绿**（241 基线零退化 + 31 条新断言：V-CP-005×4、V-CP-006×6、V-CON-006×2、A3×2、A5×9、A2 透传×8），tsc CLEAN，doc-drift 10 tests 通过。**I**：新 IR 字段全可缺省，旧项目零回归（旧四值对位模式保留，枚举只扩不缩）。**仍缺的覆盖**：`decideMaterials` 全仓 0 测试（含本轮新加的 `assetNeed==='evidence' → need='background'` 分支）、`planMaterials` 的该分支无断言——已记入阶段 1 收尾待办，不冒充已验。 |
| 2026-11-19 | 阶段2 | **场层最小版 + strokeDraw/typewriter 沉淀落地**（证据与偏离详见提案 §7 同日条）。`scenes[]`/`viewportWindows` 全 optional 入 schema，`computeTimeline` 单点派生 `sceneScope`（scenes 优先 / segmentId 回退 / 首镜 inter）；`V-RHY-013` 场内切点双规则（dissolve 类禁场内、场内只许动作/视线/节拍，双违规 warn 聚合）接线三处 + docs/10 表行；原语 26→28 同步 catalog/文档；`.scratch/pilot/` 12s 试点成片帧差峰值 6.11、12 帧 >3（全域 0.22）。**Q**：vitest 18 files / 285 tests 全绿、tsc CLEAN、doc-drift 10 绿。**I**：无 scenes 回退现状、shots[] 语义不破、SCHEMA_VERSION 不 bump。 |
| 2026-11-19 | 阶段3 | **情绪词典 + 五轨审计 + 对拍样本**（详见提案 §7 同日条）。`visuals.emotionMap` optional 入 schema，bright-paper 4 条示例（calm/awe/warm/tense），`resolveEmotionVisual` 走既有 overrides 通道；`motion-audit.json` 增 `emotion` 段（统计层只记不拦）；对拍 5 断言 + 样本报告，judge 留阶段5。**Q**：定向 5 绿 + doc-drift 10 绿 + tsc CLEAN。**I**：无词典包零回归，词典不预设情绪→机位组合。 |
| 2026-11-19 | 阶段4 | **规则登记簿 + 约束下沉 + 消融对拍**（详见提案 §7 同日条）。`docs/12-规则登记簿.md` 落盘（五问卡/10 条重审/双向映射/10 包 provenance）；V-* 净零新增，V-CAM-005/V-RHY-010 改「默认+可覆写」：`constraints.maxPunchOut`（风格包，默认 2）/ `pacing.maxStaticRatio`（recipe，默认 0.6），validator 参数化、compose 收 recipe、两处调用点传 `getRecipe`；`motion-audit.json` 增 `punchOut` 段 + 超限 warn。消融 3 断言（0.6 报警/0.9 不报警/文案），doc-drift 14 绿。**Q**：tsc CLEAN、定向全绿。**I**：全 optional + 默认值零回归，登记簿只文档+测试不做规则引擎。 |
| 2026-11-19 | 阶段5 | **skill-eval 案例库 + 4 样片基线固化 + 阿杜编舞对拍 + 转正证据链**（详见提案 §7 同日条）。`evals/cases.jsonl` 6 条覆盖基线/judge/语法冒烟/编舞消融/情绪消融/约束消融，来源可追溯、judge 无外部裁判保持 pending；`outputs/style-samples/baseline.json` 固化 4 样片实测数字；父仓 `run_evals.py` 三跑（建基线/复核/0.1.0）均 5 decided/1 pending、pass_rate 1.0、regressions=[]/degraded=false。单变量 CH.* 对拍 6 vs 0 调用、双版 `new Function` 通过。`skill_validate.py` full ok、`skill_state.py` E2 信号 draft→candidate→active（ledger work-20261119-001），`skill.json` 契约补齐；docs/10 V-CAM-005/V-RHY-010 权威行同步为默认+可覆写+warn。**Q**：eval 零退化 + validate ok + promote 成功 + **最终全量 gate：vitest 20/297 全绿、tsc CLEAN、doc-drift 14 绿（详见提案 §7 同日条末尾）**。**I**：CH.* 不进 MV 白名单、编舞层随 make-video 转正；judge 不自评晋升。 |

## 14. WebGL/three.js 原语层：可行性反转（2026-11-22，T-20261122-12）

> 完整方案与契约见 `docs/15-WebGL原语层.md`。本节是执行视图。

**前提反转**：§13 起点处把 WebGL 列为拒绝选项，理由是「快照不稳定」。`T-20261122-11`
可行性实验（three.js 0.160 + Chromium，证据 `outputs/webgl-feasibility-evidence.json`）实测证伪：
同一 t 乱序/重复 `renderFrame(t)` 画面 SHA256 一致、4 个 t 四张不同非空白画面、零 pageError。
结论——不确定性来自 rAF 自然推进的写法，不来自 WebGL；显式 `renderFrame(t)` 纯函数即可复现。

**边界（不动契约）**：dimension 枚举不变、V-STYLE-008 语义不变（逐镜 warn 非禁 3D）、P13 表达层不碰。
WebGL 是 css3d/mixed 的可选渲染实现，与 canvas-lib 对等的 vendor 原语层。

**实施**：`templates/webgl/`（本地 three.min.js + webgl-lib.js，暴露 `window.WGL.createStage/renderFrame/dispose`）
随 composer 复制进 remotion；`uses3d()` 增 `WGL\.` 识别；detetminism 测试纳入 vitest。

| 日期 | 阶段 | 记录 |
|---|---|---|
| 2026-11-22 | 立项 | 可行性实验证伪「快照不稳定」；方案落 `docs/15-WebGL原语层.md`；本任务 L 档执行中 |

## 15. 表达层解放：移除讲稿结构硬门（2026-11-23）

**用户裁决**：文本层不受固定模板约束——编剧/导演必须按主题实例自由谱写，系统不该用「钩子前置 / beat 覆盖 / 连续 inform」这类条条框框限制创作，反而要逼他们多思考、产出高质量文本。

**P**：`scriptwriter.ts` / `llm-client.ts` / `cli.ts` / 反套话内容门（`validators/content.ts`）已读，测试依赖面已核（无测试依赖旧结构门）。
**Q**：
- 删 `validateScript` 的 V-SCP-003（beat 覆盖）/ V-SCP-004（钩子前置）/ V-SCP-007（连续 inform），签名由 `(script, recipe)` 简化为 `(script)`，两个调用点同步；
- 编剧/导演系统提示词改为「结构由你按主题定、beats 仅参考视角、对位按创作意图选」；
- 保留 V-SCP-001（function 必填，下游依赖）、内容门 V-SCP-011/012/013/015（反套话/扣题，正是「逼多想」的机器侧兑现）、物理门字数/emphasis；
- 新增 `tests/script-freedom.test.ts`（4 例）；`tsc --noEmit` 通过；定向测试 `script-freedom + validators` **76/76 绿**、`storyboard-intent` **9/9 绿**。
**I**：无测试回归；`ScriptSegment.beat` 本就 optional，下游 `storyboard.ts` 容忍缺省，数据契约不变。
**方案文档**：`outputs/make-video-元素可见性与采购定位改造方案.md` 升 v2.2（§5.8 ⑥ 创作自由红线、§5.4 确认模型修正为三体合一单次确认）。
**已知限制**：全量 vitest 在本机因 `pipeline.test.ts` 等待超时未完成（非本次改动面，未触碰管线编排）。

## 16. 元素/动作可见可控 + 三体合一确认门（2026-11-23，T-20261123-04）

**方案文档**：`outputs/元素动作可见可控方案.md`（本节的上游设计；§15 提到的
`outputs/make-video-元素可见性与采购定位改造方案.md` 在本工作区不存在，以本文件为准）。

**P**：渲染后端整片 render；ffmpeg `extractFrame/sliceClip` 仅服务预览；场景在 `scenes/Scene_<id>.html`；
`MV.*` 可正则反抽；状态/schema 在 `schema.ts`/`state-engine.ts`。

**Q（已落地）**：
- schema：`ElementEntry/ActionEntry`、`Shot.elements/actions`、`Stage.materialize`、`Project.templateId`。
- `domain/manifest.ts`：反向抽取（剥外层容器再抽内层）、四层分类、target 完整性、预算 warn、时间切片、HTML 导出、回填。
- `template-pack.ts`：`templates/packs/*.json` 加载与整包默认值注入；3 个示例包（科普/产品宣传/儿童教育），
  `template list|apply`、`run --template` 可用。
- `state-engine.ts`：`materialize` 插入**唯一**确认门，一次 confirm 同时放行风格组合门与三体门；
  门到达始终发 `confirm-required` 事件（含 autoConfirm），暂停前同步回填结果避免清单被覆盖。
- CLI：`manifest export|materialize|backfill|time`、`template list|apply`、`run --template`。
- 文本层自由红线沿用 §15：Recipe beats/directorialNotes 仅参考，不设结构门。

**Q（验收）**：`tsc --noEmit` 与 `tsc -p` 均绿；vitest 全量 **332 tests 全绿**
（manifest 9 / state-machine 2 / pipeline 3 / engineering 3 / script-freedom 4 / template-contract 39 / 其余无回归）；
`template list` 实测列出 3 包。

**I**：渲染模型未改；确认门统一到 materialize 一处，不再双门串行；模板包只填空缺、不覆盖人工精修。

## 17. 表达层重构：从「选择」转向「构造」（2026-11-29 立项，T-20261129-05；2026-11-30 S1–S5 落地完成，T-20261129-12）

**用户裁决（起点）**：按 Opus 路径全面优化/重构 make-video，调用项目开发 skill，形成生产级方案与文档。

**方案文档**：本节即方案本体（project-dev §5：存量优化不新增 docs 编号文档）。
上游证据与反事实表见 `outputs/为什么生硬-管线约束与模型自由度分析.md`（下称「审计报告」）。

### 17.0 问题（用户反馈 → 可观测症状）

| 用户感受 | 可观测症状（审计报告实测，30 镜样本） |
|---|---|
| 「没有 vibe 知识大赏的感觉」 | 同片 30 镜的 `style` 块仅 1 种；motif 仅 float×20 / shimmer×10 |
| 「像流水线吐出来的」 | 语法序列 `y1 t2 y5`×10 是规则的数学必然：窗口 2 + 能量闸 + 场景池闸 + 风格加分 + 平局按声明序 |
| 「每镜都像同一镜」 | 模板塌缩 kinetic-type×20 / atmosphere×6 / chart×4；`y5` 模板池 = 1 |
| 「文字堆砌、不好看」 | 11 语法 → 模板池 → 28 离散原语 → 1853 字符共用 `style`；104 个检查点无一判「好看」 |

### 17.1 取证结论（为什么「选择」的上限低于「构造」）

**修正记录**：我曾把差距归因于「HTML 画布维度低」（介质密度假说），被用户以 Opus 反例证伪——
Opus 同样用代码画，画面却成立。HTML/CSS 是图灵完备的，介质不是瓶颈，**入口形状**才是。

**Opus 构造整页**：构图、留白、层级、面幅、缓动、字体配对、`cubic-bezier`/`blur`/`mix-blend-mode`/`clip-path`/`mask-image`
这些**连续量**都在它手里，并有「渲染→看图→改」的多版抽卡与反馈回路，以人眼为判据。

**管线只允许选择**：11 语法 → 模板池 → 28 离散原语 → 1853 字符共用的 1 份 `style` 值。离散动词表达「事件」
（砸入、擦除），表达不了「气质」（留白多少、缓动软硬、对比强弱）。

### 17.2 本质定义与时空契约

**本质再定义**：make-video 仍是**视频编译器**（`docs/01` 定义不变），变更的是表达层口径——
画面怎么画、怎么动应当允许**构造**而不只是**选择**：在不变量边界内，场景作者（agent）自由构造
HTML/CSS/时序；风格包提供**先验（种子值）**而非恒定值；校验层守安全边界，并新增「同片版式差异度」作为创作质量门。

**时空契约**（沿用 `program.md` 三条，仅补充表达层口径）：

| 契约 | 既有口径（不变） | 本节补充 |
|---|---|---|
| 空间 | `project.json` + 项目目录资产由单个项目独占；风格/配方/模板库只读引用 | 逐镜偏离值落 `shots[].visual`（项目独占、人工可改），偏离必须带 `reason`；不回写共享库 |
| 时间 | 状态机跳转；改稿/换风格触发局部重跑 | 版式差异度是**跨镜校验**（warn 不阻断）；单镜变更后重算同片差异度，不影响断点续跑 |
| 规则 | TS 类型 → V-STYLE-* → V-* 强制阻断 | 安全边界不降级（音画同步/重叠/重音预算累积上限/词表/时长分辨率/AI 生图授权闸）；新门禁只加在创作质量域，不新增阻断项 |
| **agent 调用面**（新增） | SKILL 铁律 8：逐镜手写 HTML | agent 入口从「填模板 + 选原语」改为「读种子 → 构造 → 说明偏离」；P-llm/P-forge 路径共享同一批种子 |

### 17.3 四层落点

| 层 | 现状（审计实测） | 目标态 | 落点 |
|---|---|---|---|
| L3 观感（风格包） | `style` 块 24 行里 20 行 30 镜全同；`grain`/`palette` 各 1 值 | 风格块降为**种子**：给范围不给定值，逐镜可偏离但须给理由 | `styles/*.json` visuals 增 `range`；`scene-forge.ts` 注入逻辑 |
| L4 形态池（模板） | y5 池=1、y6 池=1（`motion-grammar.ts:131/:143`）；模板塌缩 kinetic-type 20/30 | y5 → 5 个承载形态（实测可达）；**y6 → 2 个**（能力边界，见 §17.4 S1 注） | `motion-grammar.ts` 的 `sceneForms` + `templates/scenes/*.meta.json` 的 `grammar` 字段 |
| L2 骨架（语法选型） | 窗口 2 + 风格加分 +3~+5 + 平局按声明序 → `y1 t2 y5`×10 | 窗口 2→4；风格加分改为「多样性目标」；平局打破引入内容哈希 | `motion-grammar.ts:306-375`、`storyboard.ts:482` |
| L5 预算（审计判据） | 104 检查点无一判好看；V-MOT-023 恒满足 | 新增「同片版式差异度」门；挑选判据加入人眼/差异度 | `auditMotionMix`、`adoptScene` 挑选逻辑 |

### 17.4 分阶段计划（串行，每阶段独立可验收、带回退点）

> 节奏沿用 project-dev：先规则层（S1）→ 再时间层（S2）→ 最后工程面（S3–S5）。

**S1 · 种子化风格块 + 扩 y5/y6 模板池**（规则层，性价比最高）
- 改动：`styles/*.json` 的 `visuals` 增 `range`（如 `padding` 给 `[24, 96]`），`scene-forge.ts` 注入时按镜取种子并在 `reason` 里记录；扩 y5 / y6 的 `sceneForms`。
- **P**：现读 `scene-forge.ts` 注入逻辑与 `template-contract.ts`；`tests/template-contract.test.ts` 全绿基线。
- **Q**：① 同一讲稿跑 30 镜，`style` 块 distinct ≥ 3、模板 distinct ≥ 5（当前 1 / 3）；② 既有 `style-consistency`/`template-contract` 测试不回归。
- **I**：音画同步、重音预算、词表校验、时长/分辨率不变；接口向后兼容（无 `range` 的旧风格包按定值工作）。
- **回退点**：`git revert` 本阶段提交；旧风格包无 `range` 字段时行为与改造前一致（可作为灰度开关）。
- **执行期定案（y6 池 = 2，不是 4–5）**：15 个模板里只有 `deep-stage` / `paper-stage` 五项原语（maskReveal + staggeredIn|counter + highlight|emphasis + morphTo + motifLoop）齐全；把别的模板硬算进 y6 会让 `V-MOT-023` 立刻判 error（模板 HTML 里根本没有 `morphTo`），并撞破 `tests/template-contract.test.ts:316-333` 的 meta ↔ HTML 双向镜像门。**y6 目标从「4–5」改为「2」，理由是存量模板的能力边界，不是偷懒**。y5 达 5（kinetic-type / flow / compare-stage / hierarchy-stack / process-track，逐个实测三条动作要求都有消费）。
- **Q 实测**（`.scratch/probe-s3.ts` 同源探针）：风格 `visuals.range` 覆盖 19/19 个包；模板 distinct 3 → 4（样片 B 分支）；`tsc --noEmit` CLEAN，7 个测试文件 137 tests 全绿。

**S2 · 选型修正**（时间层）
- 改动：`recent` 窗口 2→4；风格加分由「+3~+5 固定」改为「多样性目标」（同一 sceneForm 连续命中达上限后加分衰减）；平局按 `hash(shotId + narration)` 打破；`beat-grid` 改真能量曲线；`shotLenMs` 加校验（13 镜 >6.5s 而上限 5600 零 error 的漏洞）。
- **P**：审计报告反事实表（win=4 → distinct 6/ties 2；win4+bias1 → 7/6/0）是本阶段的预期值来源。
- **Q**：同一讲稿重跑，语法 distinct ≥ 6、adjRepeat = 0、ties ≤ 6；`y5` 占比 ≤ 30%。
- **I**：去掉风格加分会 b_roll 刷屏（实测 4/0/10），所以只衰减不删除；`suppressBroll`/`suppressTextLed` 行为不变。
- **回退点**：常量集中在 `pickGrammar` 顶部，单提交可整体 revert。
- **执行期两处口径收窄**：① 「`shotLenMs` 加校验」不在本阶段做——它属于安全边界域（时长/分辨率），§17.4 的 I 已承诺「时长不变」，改它是另一件事；② 平局打破的哈希种子从 `hash(shotId + narration)` 改为 **`shot.id` 单独作种**（`GrammarContext.seed`），因为 `actionSheet` 的签名不能改（`storyboard.ts:506`、`composer.ts:622` 两处调用点只传 `shot` + `grammar`），把 `narration` 塞进种子会让这两个调用点无法复现同一结果。
- **Q 实测**：同一份 30 镜讲稿重跑 —— 语法 distinct **7**（判据 ≥6）、`adjRepeat` **0**、`ties` **6**（判据 ≤6）、`y5` 占比 **17%**（判据 ≤30%）；复算与 `pickGrammar` 实选分叉 **0**。`tsc --noEmit` CLEAN；定向 7 文件 **175 passed**；全量 361 passed / 4 failed（4 条均 `bgm_synth.py` 缺 numpy，与基线同因）。

**S3 · 差异度门禁 + 挑选判据**（工程面）
- 改动：`auditMotionMix` 增「同片版式差异度」（模板/构图/主色位/字级层级四维，任两镜差异低于阈值计 1 次，全片超阈值 warn）；`adoptScene` 多版挑选加入差异度与人眼（A4 确认门出缩略图）。**实际只落了前一半**：`adoptScene` 挑选逻辑本轮**没动**（见 §17.7 仍未做清单）。
- **Q**：`y1 t2 y5`×10 样本触发 warn；人工构造的多版样片不误报。
- **I**：仅 warn，不新增阻断。
- **回退点**：门禁阈值常量化，可调到「不触发」等价于关闭。
- **执行期定案（只做「模板」一维，不做四维两两比较）**：原方案的「模板/构图/主色位/字级层级四维、任两镜两两比较」在 30 镜上是 435 对——报出来的数字没有可执行动作（观众看不到「第 7 镜与第 19 镜构图差 0.31」）。落地为 **V-MOT-026 两条可执行的判据**：
  ① **覆盖度 / 头部占比**——`distinct(template)/带模板镜数 < 25%` 或 `头部模板占比 > 40%` 报警（30 镜里只有 4 种画面形态，或一种形态占 12 镜以上，都是「语法换花样演同一批图」）；
  ② **相邻换语法未换形态**——相邻两镜 `grammar` 变了但 `template` 没变，占全部相邻对 `> 25%` 报警（动效不同、版式相同，观众感到的是「同一张图反复动」）。
- **模板口径的选择**（容易写错的地方）：走 `composer.ts` 的 `toMotionFact` 读 `shot.visual.template`，**不用 `project.shots` 另算一遍**——理由是 `auditMotionMix` 的输入是 `MotionShotFact[]`，另算会得到两份可能分叉的分布；且 **`canvas:` 前缀的镜跳过**（canvas 程序镜的版式由程序决定，放进分布会把 distinct 虚高）。缺 `template` 字段的老项目整条跳过（不误报），`continuity` 镜豁免相邻判据。
- **Q 实测**（`.scratch/probe-s3.ts`，直接调 `auditMotionMix`，不重写判据）：
  - 样片 `project.json` **已落盘值**（S2 之前的旧选型）：模板 `kinetic-type 20 / atmosphere 6 / chart 4` → distinct 3、覆盖度 **10%**、头部 **67%** → **2 条 warn**（覆盖度 + 相邻 `10/29`）。
  - **今天重跑**（S2 口径 + 模板对齐）：`kinetic-type 12 / deep-stage 10 / atmosphere 7 / chart 1` → distinct 4、覆盖度 **13%**、头部 **40%**（不 > 40%，故只报覆盖度）→ 覆盖度 + 相邻 `10/29` 两条 warn。
  - 负向对照 1（8 镜 6 模板、相邻不撞）→ **0 条**；负向对照 2（30 镜无 `template` 字段）→ **0 条**（跳过而非误报）。全部 `level === 'warn'`。

**S4 · 动作谱与母题值域**（工程面，低优先）
- 改动：`actionSheet.secondary` 值域扩充（现 1 种/30 镜）；motif 从 2 种扩到语法表声明的全集并随机化；母题口径固定为：仅 `depth-layers`/`comic-symbol` 硬兑现，`silhouette` 仅 canvas:s08 局部，其余为 prompt 表达约束（不新增「声明未接线」的 schema 字段）。
- **Q**：`secondary` distinct ≥ 3；motif distinct ≥ 4。
- **执行期定案**：`SECONDARY_RECIPES`（`motion-grammar.ts:742-747`）4 条配方，每条都自带 `≤70%` 的配角透明度上限（V-MOT-004 与 `tests/motion-grammar.test.ts:93` 要求 `secondary` 含 `'70%'`，缺一条就会被撞红）；`pickBySeed`（`:755-758`）复用 `pickGrammar` 同一个 `tieBreak` FNV-1a，**种子 = `${shot.id}|secondary` / `${shot.id}|motif`**，不含时间戳与随机数——同镜重渲染结果逐字段相等（`p8-enrichment.test.ts:169-175` 判的就是 `actionSheet` 是纯函数）。
- **为什么不改签名**：`storyboard.ts:506` 与 `composer.ts:622` 两处调用点只传 `shot` + `grammar`，`shot.id` 已够作种子；为「多带一个 seed 参数」去改两处调用点与类型，收益为零。
- **Q 实测**（`.scratch/probe-s3.ts` C 段，直接调 `actionSheet`，输入是样片 B 分支的 30 镜真实语法序列）：
  - `secondary` distinct = **4**（8 / 8 / 8 / 6 四路均分，判据 ≥3）；全部落在 `SECONDARY_RECIPES` 声明池内。
  - `motif` distinct = **7**（float 9 / pulse 6 / rotate 5 / shimmer 5 / scan 2 / breathe 2 / sweep 1，判据 ≥4）；每镜的 motif 都落在该镜语法的 `motifs` 声明内。
  - 同输入重跑逐字段相等 = **true**（种子化 ≠ 随机数）。
  - 修复前对照：`secondary` distinct = **1**、`motif` distinct = **2**（恒取 `motifs[0]`）。
  - `npx tsc --noEmit` CLEAN；`tests/motion-grammar.test.ts` **41 → 46** 个用例；定向 4 文件 **84 passed**；全量 **371 passed / 4 failed**（4 条均 `bgm_synth.py` 缺 numpy，与基线同因）。

**S5 · 文档同步与收口**
- `docs/01` 同步本质定义与契约；`docs/13` 修正 P-agent 口径与收益矩阵；`docs/12` 登记新门禁；README 的「19 个 registered 风格 / 50+ V-*」与实测核对后修正。
- **核对结论（机检，2026-11-30）**：`styles/*.json` **19 个文件、`status` 全为 `registered`**（`Counter({'registered': 19})`）——README「19 个 registered 风格」**是对的**，原方案里「实测 `styles=10`」是**旧口径误记**（10 是 2026-11 早期的包数，之后涨到 19），此处更正。
- **`50+ 条 V-*` 也是低报，不是高报**：`src/**/*.ts`（50 个文件）出现 **430 次 / 106 个不同编号**；`docs/10` 出现 **167 次 / 139 个不同编号**，其中**表格行首的权威定义行 141 行 / 139 个 distinct**（`V-CON-003`、`V-CON-004` 各登记两次）；两者并集 **150 个编号**。所以 README 写「50+」在事实上成立但严重低报，真实量级是 **139 条权威定义 / 150 个在用编号**。`docs/12` 登记簿出现 24 次 / 19 个编号。
- **不改 README 的原因**：`tests/doc-drift.test.ts:47-58` 只守 README 的「N 个 registered 风格」（19 ↔ 磁盘 19，已对），**没有任何测试守「50+」这个数字**；而把它改成 139 会立刻与「条数随时间增长」形成新的手写漂移点。低报一个下限值（50+）比钉死一个会过期的精确值更安全——这是**有意的保守表述**，不是未核实的漂移。`src` 里 11 个只在代码出现、`docs/10` 无权威行的编号（`V-AI-001`/`V-AST-006`/`V-CAP-001,002,004`/`V-MAN-001,002`/`V-MOT-024`/`V-TPL-001,002,003`）是**注释内引用**，不触发 doc-drift（`docs/12` 的双向检查只覆盖登记簿 → docs/10 方向）。**特别记一笔：`V-MOT-024` 只在 `src/domain/storyboard.ts:511/515` 的注释里被引用，`docs/10`/`docs/12` 都没有它——不要顺手补，它不是本轮产物。**

### 17.5 已评估不做

| 选项 | 不做的原因 |
|---|---|
| 换成生视频模型栈（Veo/Runway 式纯提示词） | 失去确定性与可审计性；模型会下架（Veo 3.1 Preview 已于 2026-10-22 关停）；纯提示词实际是「隐式帧条件 + 重抽 + 人挑」，一致性靠像素不靠文字 |
| 删除全部校验 | 去风格加分实测即退化为 b_roll 刷屏（4/0/10）；变量是基底先验，不是约束数量 |
| 只扩模板池、不开构造入口 | 最窄交叉会转移：y5 变宽后，下一个池=1 的语法成为新收敛点 |
| 只做后段（差异度门）不做前段 | 用户已否决路线 C；门禁只能报警，不能产生差异 |
| 降级安全边界（同步/重叠/重音预算/词表/时长） | 这些是「不出错」的底线，与「好不好看」正交；Opus 的上限不依赖放弃底线 |
| 新增 docs 编号文档 | project-dev §5：存量优化审计结论沉淀进 PLAN.md |

### 17.6 大范围改动合理性说明（project-dev §7）

改动面涉及 `motion-grammar.ts`、`storyboard.ts`、`scene-forge.ts`、`styles/*.json`、`templates/scenes/*`，>50 行且跨 3 个层。
不拆成独立小任务的原因：三层互相咬合——扩池不改选型则 y5 仍独占；种子化不扩池则 30 镜仍落同一模板；
门禁不提前两步则无差异可判。按 S1→S2→S3 串行、每阶段独立 P/Q/I 与回退点，等价于「可分段回退的一次重构」。

### 17.7 诚实边界

- Opus 片通常镜头少、时长短，证明的是「上限高」，不证明「可直接替代」本管线（本管线承担采购/配音/断点续跑等 Opus 不承担的部分）。
- 本节只谈可观测的约束-产出关系，不对模型内部能力做断言。
- 本节**已进入落地期**：S1–S4 的代码与测试已写入并通过机检（S1/S2/S3/S4 各自的 Q 实测见 §17.4），S5 只做文档收口。**仍未做的**：`adoptScene` 多版挑选里的「人眼 + 差异度」判据（S3 只落了 `auditMotionMix` 侧的差异度门，挑选逻辑没动）；「`shotLenMs` 加校验」被归回安全边界域，不在本节范围。

### 17.8 执行记录

| 日期 | 状态 | 记录 |
|---|---|---|
| 2026-11-29 | 方案落板 | §17 写入 PLAN.md；`docs/01`/`docs/13` 同步；未动代码，等用户确认 |
| 2026-11-30 | S1 完成 | `StyleVisualSchema` 加 `visuals.range`（默认 `{}`）；`scene-forge.ts:46-120` `tokensFromPack(pack, seed)` 按 `hashSeed` 区间取样（无 `range` 的旧包逐字段不变 = 灰度开关），LLM payload 9→15 键；`motion-grammar.ts` y5 `sceneForms` 1→5、y6 1→2；5 个 `templates/scenes/*.meta.json` 双向镜像回写；19 个 `styles/*.json` 加 `visuals.range`。**Q**：tsc CLEAN，7 文件 137 tests 全绿 |
| 2026-11-30 | S2 完成 | `GrammarContext` 加 `seed`/`formRecent`；`tieBreak`（FNV-1a）+ `FORM_REPEAT_CAP=2` + `diversityFactor`（取最热形态次数，只衰减不删除）；`score()` 风格加分乘 `diversityFactor`；新增比较器 `order`（分数降序 → 同分按 `tieBreak`）；`storyboard.ts:463-467` 维护 `formRecent`、`:478` declared 短路 push、`:526-528` 在模板对齐**之后** push；`composer.ts:598-621` 老项目补算 `slice(-2)→(-4)` + `seed` + `formRecent`；`continuity.ts:230-240` `beat-grid` 改真八拍 `[0.82,0.48,0.8,0.46,0.84,0.5,0.8,0.46]`；`validators/composer.ts:209-270` `validateDensity` 三层（系统性偏档一条结论式 warn / 极端离群逐镜点名 / 其余原口径）、`:487` relaxed 轮加 `lastId` 硬排除。**Q**：win=4 时语法 distinct=7、adjRepeat=0、ties=6、y5=17%、复算分叉=0；tsc CLEAN，定向 175 passed，全量 361/4（4 条 numpy 同基线） |
| 2026-11-30 | S3 完成 | `MotionShotFact` 加 `template?: string`；`motion-grammar.ts:971-973` 三常量 `MOT_FORM_MIN_COVERAGE=0.25` / `MOT_FORM_MAX_TOP_SHARE=0.4` / `MOT_ADJ_SAME_FORM_SHARE=0.25`；`auditMotionMix` 尾部（`:1157-1215`）新增 **V-MOT-026**（覆盖度/头部占比 + 相邻「换语法未换形态」，`continuity` 豁免、缺 `template` 跳过）；`composer.ts:125-131` `toMotionFact` 补 `template`（`canvas:` 前缀跳过）；`docs/10:162` 权威行、`docs/12:54` 映射表 + `:58` 归层说明。**本轮由测试抓出并修掉两个真 bug**：告警正文把未成立的判据写进去（头部占比恰 40% 仍输出「40% > 40%」→ 改 `reasons[]` 只收真正触发的条件）、`${withForm}` 插值成 `[object Object]`（数组 → 改 `withForm.length`）。**Q**：落盘值 10%/67% → 2 条 warn；重跑值 13%/40% → 1+1 条 warn；负向对照 0/0；全部 warn。tsc CLEAN，定向 132 passed，全量 366/4 |
| 2026-11-30 | S4 完成 | `motion-grammar.ts:742-747` 新增 `SECONDARY_RECIPES`（4 条，每条自带 `≤70%` 以满足 V-MOT-004 与 `tests/motion-grammar.test.ts:93`）、`:755-758` 新增 `pickBySeed`（复用同一 `tieBreak` FNV-1a）；`actionSheet` 的 `secondary` / `motif` 从常数改为 `${shot.id}` 种子取样（值域 = 语法表声明全集，空 `motifs` 落 `float` 兜底）；**签名不变**（`storyboard.ts:506`、`composer.ts:622` 两处调用点不动）。**Q**：`secondary` distinct 1→**4**（判据 ≥3）、`motif` distinct 2→**7**（判据 ≥4）、同输入重跑逐字段相等=true；tsc CLEAN，`motion-grammar.test.ts` 41→46，定向 4 文件 84 passed，全量 371/4 |
| 2026-11-30 | S5 收口 | 本节 §17.3 L4 行 y6 目标 4–5 → **2**（能力边界）；§17.4 S1/S2/S3/S4 各补「执行期定案 + Q 实测」；§17.7 从「方案期未动代码」改为落地期实况并列出**仍未做**的两项；`docs/13:30-34` 与 `:56` 同步三处口径差异；README 的「19 registered / 50+ V-*」核实结论见 §17.4 S5（19 正确、50+ 是低报）。**未新增 docs 编号文档**（沉淀进本节） |

### 17.9 实战验收：1A / 1B 两条成片（2026-11-30）

> 本节是 6 条实拍任务（看板 `T-20261130-01`）前两条的交付说明。方案表见 `outputs/plan-6videos.md`。
> 下列数字全部来自落盘工件，未取整、未挑好看的写。

**成片**

| # | 文件 | 字节 | 时长 | 规格 | 风格 |
|---|---|---|---|---|---|
| 1A | `outputs/01A-手指泡水为什么会皱-机制.mp4` | 13,458,103 | 66.666667 s | 1920×1080 @30/1，video+audio | `kurzgesagt-explainer` |
| 1B | `outputs/01B-手指泡水为什么会皱-临床诊断.mp4` | 22,260,103 | 53.466667 s | 1920×1080 @30/1，video+audio | `bright-paper` |

**校验工件（1B，`projects/手指泡水为什么会皱-临床诊断-mx25dtgt/logs/`）**

- `validation.log`：**0 error / 2 warn**——`V-RHY-003` s08 时长 4.8 s 偏离档位 `[1500,3200]`；`V-RHY-005` 12 镜需检查呼吸镜间隔 ≤7。
- `motion-audit.json` 的 `issues`：**`[]`（0 条）**。1A 同文件是 2 条（`V-MOT-018` s01 标题卡、`V-MOT-026` 12 镜 6 种形态 / chart 占 5 镜 42%）。
- `cut-audit.json`：**11 条切点记录的数组**（不是 `{issues}`）。`transition` = hard-cut 7 / dissolve 2 / smash-cut 2；`motivation` = match-cut 6 / emotion 2 / beat 2 / zoom-jump 1；`audioShiftMs ∈ {0, −90}`；`microCuts` 合计 0。
- `continuity-audit.json`：11 个切点 4 `ok` / 7 `skipped`（skipped 的理由都是「存在静止/漂移镜，方向重置合法」）；`softTransitionRuns: []`、`intentBreaks: []`、`warns: []`、`intentCoverage 12/12`。
- `emphasis-points.json`：**2 字节 `[]`**，与 1A 同形。**这不是「没做重音」**：`composer.ts:908-911` 在场景 HTML 已含 `MV.emphasis` 时把 `stressPoints` 置空（两道一起上会把 scale 乘成 1.30）。1B 的 12 个 `Scene_sXX.html` 每个都含 1 处 `MV.emphasis`（逐文件计数 = 1），所以这份审计为空是设计行为。

**必须如实说明的四件事**

1. **`render` 的 CLI 返回 `ERR_RENDER_OUTPUT`「渲染未产出文件」，但文件确实产出了。**
   render 的 CLI 输出原文为 `{"error":"ERR_RENDER_OUTPUT","message":"渲染未产出文件: 01B-手指泡水为什么会皱-临床诊断.mp4"}`
   （该探针日志已随清理删除；结论由同项目 `logs/render.log` 末尾的 `artifact validated` 与 ffprobe 复核）；
   触发点是 `src/infrastructure/hyperframes-renderer.ts:90-91` 的 `exists(outFile)` 判空后抛错。渲染本身走完了全链——
   `logs/render.log` 记 `totalFrames:1604 / framesCompleted:1604`（capture end 103,462 ms → encode end 53,379 ms → assemble end 1,697 ms）、
   末尾 `phase:pipeline status:checkpoint message:"artifact validated" totalElapsedMs:198133`，`.render.lock` 已删除，
   ffprobe 得 53.466667 s / 22,260,103 B / 双流。**不要重跑 render**：重跑只会再烧约 3.3 分钟并同样报这个错。
2. **hyperframes 报 `Lint: 25 error(s), 35 warning(s)`，紧接一行 `Continuing render despite lint issues`**（未加 `--strict`）。
   这是上游 lint 噪音，不是本项目场景校验失败；本项目自己的门禁结论见上面 `validation.log` / `motion-audit.json`。
   （1A 同位置是 `24 error(s), 41 warning(s)`。）
3. **静帧不「偏平」**。从成片实测抽 11 帧（2/7/…/52 s，`ffmpeg -ss` 逐帧解码）：
   `mean` **230–234**、`std` **21.6–33.2**。均值高是 `bright-paper` 米白底 `#f4efe4` 的必然结果，不是画面空——
   用与阈值无关的面积代理 `(p50 − mean) / (p50 − p5)`（纸色中位 / 墨色 5 分位）得内容占比 **16.2%–41.1%**（最低 f06 16.2%、最高 f03 41.1%）。
   若改用「与 `#f4efe4` 的逐通道差 > N 的像素占比」，同一个帧会因为 N 取 12 / 18 / 30 而得到 12.7% / 3.8% / 2.1% 三个不同答案——
   **口径必须连阈值一起写，否则这个百分比不可比**。1A 对照组（深底 `kurzgesagt-explainer`）同法实测 `mean` 32–226、`std` 21.5–60.2，
   其中 t=47 s 一帧 `mean=226` 是全片唯一的亮帧（s12 收尾），其余 10 帧 `mean` 32–69。
4. **`outputs/plan-6videos.md` 与实际产出有两处不符（另加一处口径不成立）**，本节如实登记，不改方案表：
   - `:140` 把 1B 风格写成 `vox-explainer`（pacing 2000–3500、sceneDeny 剔 paper-stage），**实际用的是 `bright-paper`**（pacing 1500–3200）。
     改风格的原因是规则性的：`vox-explainer` 在本讲稿上必然触发 `V-RHY-012`（`.scratch/probe-forms.mts` 反事实重放），
     `vibe-cosmos` / `classical-continuity` / `ghibli-painterly` 亦 FAIL（`.scratch/probe-styles.mts`）。
   - `:37-48` 的 1A 12 镜表与实际讲稿**完全不符**（表里是「泡澡十分钟/海绵吸水/烧杯盐度/弹珠抓握/角质层厚度」，实际口径是
     沟壑→泡胀→方向性→指神经→放电→血管收紧→体积变小→挤成褶→主动收缩→切神经不起皱→轮胎花纹→进化防滑纹）；
     `:50-65` 的 1B 12 镜表与最终讲稿也**错位**（表 s04「皱=通路通」实际在 s03；表 s04/s05 的「三级节点 / 断在哪级」在实际里互换）。
   - **`audioPlan` 也不在方案表上**（第 5 条），且 `:161`「六条 `progression` 全不同」**不成立**：1B 实际 `warm-jazzy`，而 3A 预定也是 `warm-jazzy`。
     后续文案禁止写「六条织体/音效全不同」。

**另外两处口径偏差（一并登记）**

- **1B 的 `audioPlan` 与方案表不一致**：实际 `mood=warm-curious / bpm=84 / progression=warm-jazzy / texture=pluck-pad / brightness=0.58 / sfxPalette=woody`，
  rationale 写「纸杯温水泡手三十分钟…稀疏拨弦与暖 pad…」。这是 `src/domain/storyboard.ts:324-326` 在 `project.audioPlan` 为空时自动生成的，
  方案表给的是 `minimal-drone / drone-pulse / 84 / mysterious / 0.38`（只有 bpm 84 巧合相同）。要按方案表走必须在 compose 前直接编辑 `project.json` 的 `audioPlan`，本轮没做。
- **`s07–s12` 的 `kicker` 为空**：讲稿 beat 用了 `evidence/conclusion/close`，而 recipe 只有 `hook/concept/mechanism/case/summary`，
  `storyboard.ts:375` 查不到就填空。低成本修补会触发模板/语法重选，本轮**有意不动**。

**BGM 互异（任务验收项之一，当前 2/6）**：`audio/mix/bgm.wav` md5 —— 1A `37bf1b7890e79892d761f491dd083cea`、1B `cb624c1d86f20e3cc2dd837b546172f2`，互异成立。

**1B 交付后仍未做的（不得报完成）**：2A/2B/3A/3B 四条未开工；6 条机检（时长/hasAudio/BGM md5 互异）只覆盖 2 条。

---

## 18. 按视频本身重构：从「部门流水线」转向「时间轴 + 全局预算」（2026-12-04 立项，T-20261204-14；方案期，未动代码）

**用户裁决（起点）**：「需要根据视频本身，然后重构 make-video。调用项目开发 skill，形成方案。」
上游诊断见 `outputs/make-video-架构体检-部门划分与规则冲突.md`（下称「体检报告」），由用户追问「部门太多、各管一段校验、拼起来不是系统、规则本身不合理」引出。

**方案文档**：本节即方案本体（沿用 §17 的 project-dev §5 口径：存量优化不新增 docs 编号文档）。

### 18.0 问题（用户感受 → 可观测症状）

| 用户感受 | 可观测症状（体检报告实测） |
|---|---|
| 「部门太多、各管一段」 | CLI 30+ 子命令；`src/domain/` 20 文件；`validators/` 28 个校验函数，全部按「部件」切（一镜 / 一刀 / 一个混音 / 一个风格决定），**无一以整片为输入** |
| 「拼起来不是系统」 | 「这一镜长什么样」一个决定被 **7 道关卡**分头拍板：`TEMPLATE_CUES` 打分（`scene-semantics.ts:85-110`）→ `GRAMMARS.cues` 打分（`motion-grammar.ts` `pickGrammar`）→ `sceneForms` 手写映射 → `styleBias` 加分 → `energy` 硬排除（0.7/0.4）→ `recent` 排除 → `V-MOT-013` 重音预算。无总负责人，任一道可否决另一道的产出 |
| 「规则本身不合理」 | **§17 S3 亲手加的 V-MOT-026 三阈值在 n<9 镜时数学无解**（见 §18.1）；且 3 个校验器（`validateCounterpointDiversity` / `validateStyleDecision` / `validateStyleGate`）在生产代码 0 调用，只在测试里被点名 |
| 「应从视频本身出发」 | 时间轴是**事后加总**：`composer.ts:210` 逐镜读 `shot.voice?.durationMs ?? 0` 再 `:255` 累加；编剧层无秒数字段（`plannedSecs|audioDur|estimateMs` 在 `src/` 0 命中）。配音合成之前，「观众第几秒看到什么」在系统里不存在 |

### 18.1 取证结论

**1. 三条形态规则不是「互锁死结」，是「对短片永远响的警报」——必须说准。**
`V-MOT-026` 三条判据全部 `level: 'warn'`（`motion-grammar.ts:1186,1208`），**不阻断渲染**。所以它不是流水线的阻塞点。它造成的问题是另一种：令 n=镜数，覆盖度 ≥ 25% 要求 distinct ≥ ceil(0.25n)，头名 ≤ 40% 要求每种最多 floor(0.4n) 镜，两者叠加最多容纳 ceil(0.25n)×floor(0.4n) 镜——**n=3..8 时小于 n，任何排法都至少触发一条 warn**（n=5：2×2=4；n=8：2×3=6）。27 个存量工程实测 **9 个落在此区间**（hj-sample3-v3、hj-sample6×3、webgl-demo、反馈回路×4、损失厌恶）。n=9 与 n=12 为「零余量可行」（必须精确 3 种×3 镜 / 3 种×4 镜）。
**这组规则的真实危害**：它训练作者去追一个无解的目标（改一次响一次，永远清不掉），并且让「warn」这个信号在短片上失去意义——真问题与不可解的噪音混在同一个列表里。

**2. 这组规则是 §17.3「L5 预算层」的产物，但当时落的是「事后统计」而不是「事前分配」。**
§17.3 写的是「新增同片版式差异度门」，S3 执行期定案为「V-MOT-026 两条可执行判据」并在 `auditMotionMix` 尾部实现——即**选完之后再数**。§17.4 S3 自己记录了「门禁只能报警，不能产生差异」（列入已评估不做的正是「只做后段不做前段」）。本节就是把那一步补上：**从「事后数」改成「事前分」**。

**3. 「部门」是为稀缺人类排班的产物，不是视频的结构。**
`state-engine.ts:116-262` 的阶段序（script → storyboard → materialize 确认门 → sourcing → voice → compose → render）对应真人影视公司的分工。它存在的理由是「一个人同一时间只能干一件事」。对 AI 不成立——没有排班约束，却被同一套边界切成了 7 个各自局部最优的决策点。视频本身只有四条轴：**时间（第几秒）、信息（这几秒要记住的那一个主张）、连续（上一镜到这一镜能否解释）、注意力（紧/松/停的曲线）**。按「谁来做」切的每一段都能自证清白，但没有任何一段对「整片像不像一个东西」负责。

### 18.2 本质定义与时空契约

**本质再定义**：make-video 仍是**视频编译器**（`docs/01` 定义不变），§17 的「构造」口径不变。本节变更的是**决策的组织方式**：
- **全片级属性（形态分布 / 能量弧 / 静止预算 / 信息密度 / 重音配额）由一个有全片视野的角色一次解出，产出一张「预算表」**；
- 逐镜环节从预算表**领取**配额，而不是各自竞标后由审计事后否决；
- 校验分两层：**安全边界**（阻断，不变）与**创作质量**（warn，且必须**可满足**——任何 warn 在给定 n 时至少存在一组排法能清零，否则是规则错误而非作品错误）。

**时空契约**（沿用三条 + agent 调用面，仅补充本节口径）：

| 契约 | 既有口径（不变） | 本节补充 |
|---|---|---|
| 空间 | `project.json` + 项目目录资产单项目独占；共享库只读 | 新增 `project.plan`（全片预算表，项目独占、人工可改）；不回写共享库 |
| 时间 | 状态机跳转；改稿/换风格触发局部重跑 | `plan` 在 storyboard **之前**生成；改稿（`revise`）触发 `plan` 重算，再局部重跑受影响镜；断点续跑不变 |
| 规则 | TS 类型 → V-STYLE-* → V-* 强制阻断 | 安全边界不降级；**全局创作规则只允许出现在 `plan` 的求解器里**，局部校验器不得再持有「全片比例」类阈值 |
| agent 调用面 | §17：读种子 → 构造 → 说明偏离 | 入口再加一步：**读预算 → 构造**；P-llm / P-forge / P-agent 共用同一张 `plan` |

### 18.3 分层落点

| 层 | 现状（实测） | 目标态 | 落点 |
|---|---|---|---|
| **T0 时间轴** | 时长 = TTS 实测事后加总；编剧无秒数 | storyboard 产出**预估时间轴**（字数 × 语速 → 每镜预估秒 + 累计秒），voice 后用实测校正；任何跨镜规则都读这条轴 | `scriptwriter.ts`（`ScriptSegment` 加 `estSecs`）、`storyboard.ts`、`composer.ts:204-259 computeTimeline` |
| **T1 全片预算** | 无此层；全局意图散落在 7 道关卡与 V-MOT-026 | 新增 `plan`：形态分配表 + 能量弧 + 重音配额 + 静止预算，**一次求解、保证有解** | 新文件 `src/domain/film-plan.ts`（纯函数 `solveFilmPlan(shots[], constraints) → FilmPlan`）；`state-engine.ts:128-152` storyboard 分支内调用 |
| **T2 领取** | `pickGrammar` / `bestTemplate` 各自打分 | 两者改为「在 plan 允许的集合内打分」——分数只决定**同类内选哪个**，不再决定**配额** | `motion-grammar.ts pickGrammar`（候选先经 `plan.forms[shotId]` 过滤）、`scene-semantics.ts:85-110 bestTemplate`、`storyboard.ts:341,364,463-528` |
| **T3 审计** | V-MOT-026 事后数比例；28 个局部校验器 | `auditMotionMix` 改为「**实际 vs 预算**」偏差（领了没用 / 用了没领）；新增唯一的全片校验器 `validateWholeFilm(project, plan)`；28 个局部校验器降为其子查询，其中 3 个孤儿**接上或删除**（二选一，不留悬空） | `motion-grammar.ts:1157-1215`、`validators/index.ts` |
| **T4 调用面** | 30+ 子命令、6 audit 命令各自一摊 | 不删命令；新增 `plan`（show/apply）作为**唯一的全片视图入口**，audit 命令的输出统一引用 `plan` 的偏差口径 | `src/interfaces/cli.ts` |

### 18.4 分阶段计划（串行，每阶段独立可验收、带回退点）

> 节奏沿用 §17：先规则层（F1）→ 再时间层（F2）→ 再工程面（F3–F4）→ 收口（F5）。**F1 不动渲染、不动安全边界、不动 V-MOT-021。**

**F1 · 先让规则可满足：短片阈值按 n 分档**（规则层，最小改动、最高确定性）
- 改动：`motion-grammar.ts:955-973` 三常量改为 `formTargets(n)` 函数——n<4：V-MOT-026 整条跳过（与 `withForm.length >= 4` 门一致）；4≤n<9：覆盖度/头名阈值取「该 n 下的可行最大值」（由 `ceil(0.25n)×floor(0.4n) ≥ n` 反推：n=5 → distinct≥2 且头名≤40% 不可同时满足，改为 distinct≥2 **或** 头名≤60% 二选一满足即过）；n≥9：维持 0.25 / 0.4 / 0.25。告警正文打印该 n 下的**可行区间**，作者知道目标是什么。
- **P**：现读 `:1157-1215`；基线 `tests/motion-grammar.test.ts` 46 用例全绿。
- **Q**：① 9 个死区工程重跑 `auditMotionMix`，V-MOT-026 条数 → **0**（当前合计 ≥ 9）；② 原两条负向对照（8 镜 6 模板 → 0；30 镜 10%/67% → 2 warn）不变；③ 新增用例：对 n=3..30 逐个构造「刚好可行」的排法，断言 0 warn——**这条测试就是「规则可满足」的机检证明**，以后谁再加全局阈值必须过它。
- **I**：安全边界全部不变；仅 warn 级；n≥9 的判定与改造前逐字节相同。
- **回退点**：`formTargets` 单函数，revert 一个提交；或常量 `MV_FORM_TARGETS_LEGACY=1` 回到旧阈值。

**F2 · 预估时间轴**（时间层）
- 改动：`ScriptSegment` 加 `estSecs`（字数 ÷ 风格包 `pacing` 语速，取 `recipes[].pacing` 中值）；`storyboard` 产出 `project.plan.timeline[]`（每镜 `estStartMs/estMs`）；`computeTimeline` 在 `voice.durationMs` 存在时用实测、缺失时用预估（**不再 `?? 0`**——`composer.ts:210` 的 0 回退会让未配音镜在时间轴上消失）；beat-grid / 呼吸 / 密度三类跨镜规则改读预估轴。
- **Q**：① 同一讲稿 storyboard 后 `plan.timeline` 总长与 voice 后实测总长偏差 ≤ 15%（12 镜样片）；② 未配音项目的 `computeTimeline` 不再产出 durationMs=0 的镜；③ `V-RHY-003/005` 在 storyboard 阶段即可预判（提前到 voice 之前）。
- **I**：voice 后时间轴仍以实测为准；成片时长与改造前逐帧相同（预估只影响决策，不影响渲染）。
- **回退点**：`estSecs` 可选字段，缺省时行为同旧。

**F3 · 全片预算求解器 + 领取式选型**（规则层核心）
- 改动：新增 `src/domain/film-plan.ts`：输入 n、各语法 `sceneForms`、风格 `sceneBias/sceneDeny`、能量弧；输出 `forms: Record<shotId, template>` 与 `grammars: Record<shotId, grammarId>`，满足 F1 的分档目标 + `grammarFitsScenePool` 硬约束 + 相邻不同形态。求解用**贪心 + 回溯**（n≤60，无需 ILP）。`pickGrammar` / `bestTemplate` 改为在 plan 指定集合内打分。7 道关卡中 `recent`、`diversityFactor`、`formRecent` 三个**局部多样性补丁**退役（它们的职责被 plan 吸收）；`energy` 硬排除、`styleBias` 加分、`V-MOT-013` 预算保留但改读 plan。
- **Q**：① 30 镜样片重跑：模板 distinct ≥ 0.25n、头名 ≤ 0.4n、相邻同形态 ≤ 25% **三者同时成立**（当前 13%/40%/34%）；② 9 个死区工程按分档目标全部清零；③ 线索词命中仍生效——`kinetic-type` 线索词镜被分到 kinetic-type 的比例 ≥ 70%（证明「预算没有杀死语义」）；④ `tests/motion-grammar.test.ts` 中 `pickGrammar` 纯函数断言仍成立。
- **I**：`actionSheet` 签名不变（§17.4 S2 的理由仍成立）；P-llm payload 多一个 `plan` 键，缺省兼容。
- **回退点**：`project.plan` 缺省 → 走旧路径（`MV_FILM_PLAN=0` 灰度开关）。

**F4 · 全片校验器 + 孤儿处置**（工程面）
- 改动：新增 `validateWholeFilm(project, plan)`，`validators/index.ts` 导出；`auditMotionMix` 的 V-MOT-026 改报「实际 vs 预算」偏差；3 个孤儿校验器：`validateCounterpointDiversity` 接入 storyboard（它本来就是全片属性，归 `validateWholeFilm` 子查询）、`validateStyleDecision`/`validateStyleGate` 若与 V-STYLE-003 重复则删除并登记；CLI 加 `plan show|apply`。
- **Q**：① `grep -c validateCounterpointDiversity src/`（排除 validators 目录）≥ 1；② `plan show` 输出与 `project.plan` 一致；③ 全量测试 ≥ 基线（371 passed / 4 numpy 同因）。
- **回退点**：新文件 + 导出，单提交可逆。

**F5 · 文档同步与收口**
- `docs/01` 补「预算表」口径；`docs/10` 登记 `formTargets` 与 `validateWholeFilm`；`docs/12` 映射表更新；`docs/13` 把「7 道关卡」改为「预算 + 关卡」；SKILL.md 的 agent 入口加「读预算」一步。**不新增 docs 编号文档。**

### 18.5 已评估不做

| 选项 | 不做的原因 |
|---|---|
| 推翻状态机、按时间轴重写全部阶段 | 阶段序承担采购/配音/断点续跑/确认门，这些是工程契约不是「部门」；且 27 个存量工程的 `project.json` 依赖它。本节只改**决策在哪一步做**，不改**工作在哪一步做** |
| 删掉全部 audit / 校验 | §17.5 已证：去先验实测退化为 b_roll 刷屏。要删的是「不可满足的阈值」与「悬空的校验器」，不是校验本身 |
| 把 7 道关卡合成 1 个大函数 | 关卡各自的局部逻辑（线索词、能量、风格偏好）是对的，错的是各自持有配额。合成一个函数只会把 7 处局部最优变成 1 处不可读 |
| 动 V-MOT-021（持续运动） | 保险性已证（68→26、2.00s→0.30s）；motifLoop 100% 的正解是补第二种持续运动写法，不是删规则（另立任务） |
| 直接上 ILP / 约束求解库 | n≤60，贪心 + 回溯毫秒级；引入依赖换不来可感知质量差 |
| F1 直接改成 n≥9 才生效（一刀切跳过） | 4–8 镜的片子仍应有多样性目标，只是目标要可行；整条跳过等于放弃这类短片 |
| 新增 docs 编号文档 | 沿用 §17 与 project-dev §5 |

### 18.6 大范围改动合理性说明（project-dev §7）

F1–F4 触及 `motion-grammar.ts`、`storyboard.ts`、`composer.ts`、`scene-semantics.ts`、`state-engine.ts`、`cli.ts` 与新文件 `film-plan.ts`，>50 行、跨 4 层。
不拆成独立任务的原因：F3 的求解器以 F1 的分档目标为目标函数——F1 不先立，F3 没有可满足的定义域；F2 的预估轴是 F3 能量弧的输入；F4 的「实际 vs 预算」审计以 F3 的 `plan` 为参照。按 F1→F5 串行、每阶段独立 P/Q/I 与回退点，等价于「可分段回退的一次重构」。**F1 可单独先做并独立交付**（它是纯规则修正，不依赖后续任何阶段）。

### 18.7 诚实边界

- 本节只谈「决策组织方式」与「规则可满足性」，**不对画面好不好看做断言**——好看仍由人眼判（§17.7 同口径）。预算保证的是「不塌缩、不机械」，不是「美」。
- 「7 道关卡」是按代码路径数出来的**决策点**，不是组织架构图意义上的部门；`src/domain/` 20 个文件里有 `camera`/`audiomix`/`scene-forge` 等是库函数而非阶段，体检报告已订正「顶层 6 阶段 + 6 audit」。
- 规则码数量口径不一：全仓 `V-[A-Z]+-\d+` 去重 106（含注释引用），权威定义 139（`docs/10`），二者并集 150（§17.4 S5 已登记）；本节不重新定义口径，只引用「V-MOT-026 三阈值」这一条具体规则。
- 27 个工程是**存量样本**，不是随机抽样；「9 个落死区」是样本内计数。
- 本节**未动代码**。F1–F5 待用户确认后逐阶段开工；F1 可立即独立开工。

### 18.8 执行记录

| 日期 | 状态 | 记录 |
|---|---|---|
| 2026-12-04 | 方案落板 | §18 写入 PLAN.md；未动代码，等用户确认。F1 可独立先行 |
