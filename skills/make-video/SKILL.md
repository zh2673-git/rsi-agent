---
name: make-video
description: 自动生成视频 skill：输入主题/讲稿/素材，按电影部门制流水线（编剧→导演→美术摄影→采购→声音→剪辑→渲染）产出代码绘制的动态视频成片。支持既有风格选用、参考素材风格沉淀、用户素材同权混合、断点续跑与单镜重试。
---

# make-video — 代码绘制优先的视频编译器

> **单一发布源**：本项目独立维护在 <https://github.com/zh2673-git/make-video>（public）。
>
> 依赖关系是**单向**的：独立仓库是唯一事实源，`rsi-agent/skills/make-video` 只是它的本地检出（checkout），
> 随独立仓库更新而更新。所以——
>
> - **改代码、提交、打 tag、发 release 一律在独立仓库这一侧完成**，不要在本目录里改完就完事；
> - 本目录里的改动必须推回独立仓库（见下方「与独立仓库同步」），
>   否则下一次从仓库拉取会把本地改动覆盖掉；
> - 本目录**不存放任何项目产物**（`projects/` 已 gitignore）：视频案例、渲染帧、素材属于用户数据，
>   只放 `outputs/`，不进仓库、不进 skill。
>
> 本 SKILL.md 随仓库一起版本化，所以「更新 skill 文档」= 在仓库里改 `SKILL.md` 并推送。

## 与独立仓库同步

```bash
# 首次：在 rsi-agent 根目录，把 skills/make-video 换成独立仓库的检出
git clone https://github.com/zh2673-git/make-video.git skills/make-video

# 日常：拉取上游更新（本目录就是仓库工作区）
cd skills/make-video && git pull --ff-only

# 在本地做了改动（修 bug/加能力）→ 验证后推回发布源
cd skills/make-video && npm test && git add -A && git commit -m "fix: ..." && git push
```

判定标准：任何在本目录产生、却**没有**出现在 <https://github.com/zh2673-git/make-video> 的改动，
都视为未完成——下次 `git pull` 时它就是隐患。

## 何时触发本 skill

- 用户要做视频（科普/故事/广告/教程/新闻/观点/纪录/儿童教育……），给主题、讲稿或素材；
- 用户说"用 XX 风格/感觉做"（周星驰、教父、苹果发布会、Kurzgesagt……）；
- 用户给参考视频/图片说"想要这种"；
- 对已有项目改稿、换素材、重渲染、续跑。

## 核心心智模型（先读这三句）

1. **这是编译器，不是黑盒**：`project.json` 是唯一状态真源，一切决策（素材/风格/
   对位/状态）落 IR；人工精修改 IR 后局部重生。
2. **电影部门制**：7 个部门（编剧/导演/美术摄影/采购/声音/剪辑/工程）+ 14 份工件
   （A1-A14）在部门间交接；LLM 只按表格填空，不自由发挥——翻译损耗由此管理。
3. **风格三层**：规范笼子（10，不许做什么）/ 风格包（11，参数+部门指令集）/
   类型配方（11，十类场景组装）。**registered 风格按登记指令执行，禁止逐镜
   重新解释**（V-STYLE-007）。
4. **字幕策略**（V-CAP-001/002/004）：风格包可声明 `subtitlePolicy`——
`full`=整句条（关键词句内高亮，不再叠加独立黄词条）；`keyword`=关键词梗卡
（贴纸式卡片、微倾角+水平错位、按场景主语位置放对侧避让主体）；`word`=逐词
卡拉OK（词点亮节奏按字位比例换算，重音词整词金色脉冲，vibe 知识大赏签名形式）；
`off`=无画面字幕（srt 仍全量导出）。project.json 顶层 `"subtitlePolicy"` 可覆写。
5. **转场按词表裁决，不默认设置**（docs/08 ④ + V-MOT-008）：`hard-cut` /
   `smash-cut` / `dissolve` / `whip-pan` / `wipe` / `slide` / `page-turn` /
   `fade-black` 八类（`continuity` 是一镜到底的结构声明，不算转场）；
   除硬切外均为 300-600ms，溶解/擦除/横推/翻页通过**视觉轨重叠**实现（两镜同框交叠），
   **禁止淡到黑再亮起**；`fade-black` 只给显式声明它的风格包用；
   `page-turn`（翻页）只给显式声明它的风格包用（韦斯·安德森式）；
   音频仍按原剪切点入。
   风格包 `transitions` 之外的词一律回退并写审计日志。
   **转场由切点动机裁决**：每镜 `motivation` 写清这一刀为什么切（match-cut / 动作 /
   视线 / 情绪 / 节拍 / 景别跳）；`transition` 留空或写 `auto` 时按动机自动选型
   （情绪→溶解，动作·节拍→冲击切，其余硬切）；相邻镜 `exitAnchor == enterAnchor`
   自动判 match-cut 硬切。动机来源三级：导演文案 > match-cut 锚点 > 结构关系反推
   （景别跨两档/同场方位反转/笑点落镜）；审计落 `logs/cut-audit.json`（含
   `motiveSource` 与缺失比例，V-RHY-011）。
6. **一镜可以是一张图，也可以是一次机位运动**（docs/05 camera-rig + V-CAM-002/010）：
   动不动由你决定——`static/none` 是真静止（定帧 + 镜内表演，Lumet「没有理由就不动机位」），
   不是漏填。要动时外层机位按景别 × 镜长给行程、`.subject` 给焦点、构图定方向，三段式
   「进入 settle → 主体漂移 → **减速落定**」；急推收势（`cameraPunchOut`）是标点，
   全片 ≤2 次。逐镜可用 `cameraAmp`（0-2.5）调行程、`cameraDir` 定方向。
   长镜可用 `coverage` 声明镜内换机位点（重音词自动派生默认关闭，需 `autoCoverage: true`），
   X12 起切点不进机位轨（任何片子里都没有镜头抖动）——只留审计与转场裁决；
   强调用画面内元素动效与字幕高亮表达。同场景换机位是「覆盖」，整场换画布才是「转场」。
   轨迹落 `logs/camera-rig.json`。软转场默认 J-cut：旁白提前 90ms 入（`audioShiftMs`），
   只移音频 clip 落点，不动时间线时长（V-CMP-001 不破）。
7. **素材三档：默认全画 → 用户点名才找 → 生图必须先问**（P5）。
   - 用户没说「找素材/真实照片/真实场景」时，`assetPolicy=auto` 全片代码绘制，不联网、不调生图；
   - 用户点名要真实素材时，先跑 `material-plan` 出逐镜需求单（`need/query/type/mustHave/avoid/reason`），
     agent 用自己的检索工具按需求单在互联网找，**不绑定固定图库**；抽象概念与数据段一律 `none`，
     继续代码绘制；
   - 找回来的候选**先给用户确认**再入库（`add-material --tags --url --license` 带上语义标签与溯源），
     入库即校验 V-AST-006：宽 <1280 拒绝，宽 <1920 / 比例偏离 16:9 / 视频 <1.5s 只告警；
   - AI 生图是付费能力，**调用前必须问用户**，非必要不用；用户同意后 `confirm --allow-ai` 写
     `meta.aiConsent`，未授权时 `compose` 直接以 V-AI-001 拦下。
   视频素材走帧序列真实播放（抽帧 + GSAP 帧驱动，`MV_MEDIA_FPS` 默认 24），不允许退回首帧静图。
8. **风格决定素材，不只是配色**（docs/11 `visuals` + V-STYLE-008）：风格包声明
   `dimension`（2d / css3d / mixed）、签名母题、偏好与禁用形态；分镜候选池先按
   `sceneDeny` 剔除、`sceneBias` 前置，LLM 只能在池内选。`css3d` 风格用
   `MV.depth/orbit/tilt3d/card3d/spin3d` 做真透视（父级必须 `perspective` +
   `preserve-3d`），2D 风格不得混入 3D 痕迹——漂移会被 V-STYLE-008 记录。
9. **动效落在该落的词上，不是每句都砸**（P7，docs/10 §5.3 + `motion-grammar.ts`）。
   这是「动效丰富」与「动效廉价」的分界线：丰富来自**每一镜都有明确的主动作**，
   廉价来自**每一镜都砸**。
   - **选语法再选模板**：`pickGrammar()` 按旁白语义打分（这段在讲什么 → 选画法），
     并**硬排除**冲突项；**11 种语法**见 docs/10 §5.3（真实名单以 `make-video capability` 为准）。不要让模型自由发挥。
   - **重音预算是硬约束**：带 `slam/punch/whip` 的镜头 **≤ 总数 1/3**，超了 compose 直接拦
     （V-MOT-013）。全篇都加粗 = 没有重点。
   - **动作谱八字段**落 `visual.params.actionSheet`：对应口播 / 主体 / 准备 / 主动作 /
     刹停收势 / 配角让位 / 相机路径 / 声音落点。写不出第八项的镜头说明还没想清楚。
   - **人物是一条主线**（可选）：项目根放 `presenter.json`
     （`{"image":"canvas/avatar.png","corner":"br","width":196,"mode":"hero-to-corner",
     "heroAnchor":{"x":76,"y":46,"width":24}}`）即让卡通头像出镜；
     `hero-to-corner` 是**同一元素**开头大窗、随后改尺寸/位置收到角标，
     不是每镜重新淡入（那会在快切里闪）。
   - 审计落 `logs/motion-audit.json`；**28 个动效原语**见 `templates/motion/motion-lib.js`（白名单与实现必须一一对应，由 tests/catalog.test.ts 守护）。

## 风格菜单（用户叫法 → 风格包）

用户说不出参数，只会说名字和感觉。命中即用；未命中走沉淀（见下）。

**下表是唯一可选项**（`styles/` 里真实存在的 style 包，共 19 个）。
菜单里没有的风格就是没有——不要照记忆或旧版本文档点名，`getStyle` 会以 `STYLE_UNKNOWN` 拦下。

| 用户可能说 | style id | 一句话气质 | 适合 | 维度 |
|---|---|---|---|---|
| vibe/知识大赏/粒子聚字/金色线条/知识短视频 | `vibe-cosmos` | 深黑底金线粒子聚字，逐词卡拉OK字幕 | short-vibe/科普快讲 | 2d |
| 苹果发布会/极简/高级感 | `keynote-minimal` | 纯黑舞台，一屏一事，大字留白 | promo/tutorial | 2d |
| Kurzgesagt/科普/扁平插画 | `kurzgesagt-explainer` | 鲜艳矢量，复杂系统可视化 | science-explainer | 2d |
| 片头风/图形字/Saul Bass | `bass-graphic` | 网格化字体运动，高对比 | news/opinion | 2d |
| 韦斯·安德森/对称/童话感 | `anderson-symmetry` | 完美居中，pastel，玩具盒 | story/kids | 2d |
| 黑色电影/noir/暗调悬疑 | `noir-contrast` | 低 key 明暗，百叶窗阴影 | story/opinion | 2d |
| 霓虹科技/赛博/科技产品 | `neon-tech-cinematic` | 深底青光，真实界面×数据流 | promo/news | 2d |
| 周星驰/无厘头/星爷 | `comedy-pop` | 庄重形式×trivial 内容，破功有真心 | comedy/科普(辅) | css3d |
| 亮调/纸感/清爽 | `bright-paper` | 高调纸面，柔和投影，留白呼吸 | tutorial/科普 | 2d |
| 电影感/纪录/暗调质感 | `cinematic-dark` | 低照度纵深，真实素材承担证据 | story/纪录 | mixed |
| 新海诚/天光/青春/光斑微粒 | `shinkai-atmosphere` | 通透天光×光斑微粒，凝视与留白 | story/纪录 | 2d |
| 吉卜力/手绘/水彩纸感/自然光 | `ghibli-painterly` | 水彩纸感手绘云，风与自然光 | story/kids | 2d |
| 皮克斯/卡通/角色表演 | `pixar-2d` | 圆润形体，夸张表演，暖调 | story/kids | 2d |
| Vox/解释型新闻/单一强调色 | `vox-explainer` | 扁平矢量信息图，单一强调色编码 | science-explainer/news | 2d |
| 塔可夫斯基/极慢/诗性长镜 | `tarkovsky-pacing` | 极慢长镜**节奏预设**（母题只约束提示词，模板无硬编码视觉） | documentary-mood | 2d |
| 古典剪辑/连续性/正反打 | `classical-continuity` | 180°线/视线匹配，无痕叙事 | story/interview | 2d |
| 口播/大字幕/梗图/逐词强调 | `talking-head-punch` | 动态排版逐词击打，梗卡强调 | short-vibe/news-brief | 2d |
| 王家卫/抽帧/慢门/霓虹 | `wongkar-wai` | 浓艳霓虹×慢门拖影，偏心构图 | documentary-mood/short-vibe | 2d |
| MV/卡点/混剪/强拍切 | `mtv-beat` | 强拍切点×频闪分屏，速度渐变 | short-vibe/promo | 2d |

菜单未命中 → 先按六轴找最近 recipe+style（匹配优先），差异大才走沉淀。
**素材语言速查**：`comedy-pop`=css3d（立体字/转台卡阵只在梗落点）；`cinematic-dark` / `wongkar-wai`
=mixed（纵深合成）；其余 **16 个包=2d**（含新海诚/吉卜力/皮克斯/Vox/塔可夫斯基/古典连续性/口播/MV），
并禁用立体舞台/纵深模板。用户点名「要 3D/立体/空间感」而所选风格是 2d 时，
先建议换到 css3d/mixed 包或走风格沉淀，不要私自越维。
**新需求组装公式：成品 = recipe（结构）× style（部门指令）× override（参数覆写）**
（示例：迪士尼童话 = story-narrative × 高亮彩插 + 借纸感 override）。

**风格选择纪律**：无默认风格；决策必须带 source + rationale 写 IR；无法论证
必须问用户。组合三级：recipe 预绑（常规）→ 参数 override（过校验器）→ 自由组合
（必须用户确认）。

## 新风格沉淀（用户给了参考视频/图片/口述）

五步：**① 输入解析**（ffmpeg 抽帧 + agent 视觉分析，不可用则用户口述）→
**② 匹配优先**（像既有包就建议 override，不像才新建）→ **③ 解剖填空**
（按 anatomy 部门键生成草稿包，展示解剖卡给用户确认）→ **④ 小样对拍**
（草稿包渲染测试片 vs 参考帧并排 review）→ **⑤ 上架**（registered + grade +
provenance 归档）。

铁律：提取**语法**（构图/色彩关系/节奏结构），不提取素材；参考帧禁止进入成片。
`make-video style absorb --from <源>` 触发。

## 类型菜单（十类 recipe）

science-explainer / story-narrative / product-promo / tutorial-howto /
news-brief / opinion-essay / documentary-mood / kids-education。
归不上类按六轴（信息密度/叙事强度/意图极性/情感基调/受众专业度/时长档位）
找最近 recipe + 覆写；还不行就问用户（给 2 个候选）。

## CLI 速查

```
make-video init <主题> [--aspect 16:9|9:16] [--duration-tier 0-5|5-10|10+]
                    [--genre <id>] [--style <id>] [--script <file>]
                    [--materials <dir>] [--asset-policy auto|ask|code-first|real-first]
make-video doctor                              # 环境体检（动手前先跑）
make-video add-material <文件|目录> [--shot sXX] [--tags a,b] [--url <来源页>]
                    [--license <许可>] [--credit <署名>] [--strict]   # 入库即校验 V-AST-006
make-video material-plan [--project <id>] [--style <id>]   # 逐镜素材需求单（给 agent 检索）
make-video storyboard                          # 导演批注+分镜+确认表（一次确认）
make-video draw [--shot sXX]                   # 场景代码生成（模板兜底）
make-video scene --shot sXX --from <html>      # agent/人工原创场景接入（默认工作方式）
make-video import --shot sXX --from <源>       # 素材导入（外部视频抽帧/他项目资产）
make-video stock <关键词> [--project <id>] [--type image|video] [--count N]
                    [--download] [--shot sXX]     # 真实素材检索/下载（需 key，默认关闭）
make-video voice [--shot sXX] [--from <文件>]  # 旁白（TTS 或用户录音，实测时长=时间真源）
                    # MV_TTS=qwen3|edge-py|edge|silent|sovits；qwen3 为定档克隆音色
                    # （配置固化在 scripts/run-voice.mjs，参考音频存个人文档不入库；
                    #   sovits 走 GPT-SoVITS 零样本，MAKEVIDEO_SOVITS_URL/REF_AUDIO/PROMPT_TEXT 三件套）
make-video compose                             # 质量闸门+时间线+合成项目
make-video render [-o out.mp4]                 # 渲染（doctor+锁+输出校验）
make-video run                                 # 全自动（确认点暂停）
make-video status                              # 阶段/镜头/素材缺口/风格决策/验收门
make-video retry [--shot sXX] [--stage XX]     # 局部重跑
make-video clean                               # 回收中间产物（保留成片与 IR）
make-video style list | show <id> | absorb --from <源> | promote <id>
make-video confirm [--allow-ai]                # 确认分镜表，放行采购；--allow-ai 授权云端生图
# recipe-save（好项目沉淀为新配方）为 P2 规划，尚未实现
```

## 工作规则（每次必守）

0. **正式开始前的双向提示确认（铁律）**：接到一个视频任务时，**先不要动手生成任何工件**。
   先把本次的「制作提示词方案」整理成一张表发给用户过目，得到明确确认后才进入流水线。
   表里至少写清五件事，**每次开工前一并发给用户、缺一不可**——
   ① 主题理解与讲稿口径；② **编剧结构方案**（结构完全按本片主题独创：怎么开头/展开/收束
   只由这一主题的讲法决定，不存在任何预设骨架或必填格子；列出本片实际段落结构供确认，
   用户据此判断是不是套模板）；
   ③ 视觉方案（风格包 id + 每镜主动作怎么画、关键元素、禁用形态）；
   ④ **配乐方案**（随本片主题/风格/元素/动效选的和弦气质、BPM 区间、织体与音色倾向，以及为什么这样配）；
   ⑤ **音效方案**（转场/重音用什么音色、为什么）。
   用户没确认这五项之前，不 init、不写场景、不合成音频。这是「双向提示」——
   不能让模型拿着只有自己知道的解释闷头做完整片才给用户看；用户有权在开工前就否决
   生硬的编剧结构、生硬的配乐/音效与 PPT 化视觉。用户确认后把这张表写进 IR（`directorNotes` 或
   `project.json` 的 `audioPlan`），后续每步都对照它执行，不私自换方案。

   **开工引导话术（模型必须把下面这段作为开工第一条消息原样发给用户，再等确认——这是提醒你自己的
   硬约束，不是给用户出的题）**：要求用户"按铁律执行、逐条落实、不得自行简化"，并向用户复述
   你承诺遵守的七条——① 先交制作方案表，确认前不 init/不写场景/不合成音频；② 先样片确认再全片，
   每批 6 镜发静帧自检图（contact sheet），用户明确说"继续"才进下一批，禁止一次性做完全片才给看；
   ③ 逐镜读旁白、先写一句 mustShow（这镜必须画出哪个数学/知识动作）再手写独立 HTML 经
   `scene --from` 过闸，禁止一个函数/一份 BASE_CSS 批量灌、禁止"静态示意图+淡入+微幅循环"当动效，
   静帧拼九宫格像"一组同版式配图"就重画；④ 知识段必须画面真实讲对本质，不能用大字/标签/装饰粒子
   代替可视化证明；⑤ 配乐随主题/情绪弧变化、不要全片一首万能 bed，转场音效不要每个切点都是
   同一条 whoosh，方案写进 `audioPlan`；⑥ 机检 ALL_PASS 只证明语法/结构，不等于用户验收，必须让
   用户看过图才算确认；⑦ 渲染失败保留现场路径并报明确错误，禁止伪造结果，全程中文交互。
   用户若直接说"按默认来/你看着办"，仍要把这段 + 五列表发出去等一次确认，不得据此跳过确认门。

1. **先 `doctor` 后动手**；环境不全直接报告，不硬跑。
2. **云端生成前每次重新 `connect_cloud_service` 取凭证**，禁缓存复用。
3. **分镜前一次确认**：编剧结构方案 + 素材决策 + 风格决策 + 配乐/音效方案（`project.audioPlan`）+ 导演批注摘要合成一张表；
   确认事件未到，不进入采购/写场景/合成音频；这张表就是规则 0 说的「制作提示词方案」落地。
4. **素材按项目目录隔离**；用户素材复制入库，禁引用原路径、禁写共享目录。
   项目专属代码同理：画布库/逐镜程序放 `projects/<id>/canvas`（compose 时叠加到 `remotion/canvas`），
   生成器与一次性工具放 `projects/<id>/tools`；`templates/` 只放通用预置，`scripts/` 只放跨项目工具。
5. **长命令落脚本文件执行**（Windows/PowerShell 内联变量会被剥离）。
6. **全程中文交互**；进度到 stderr，结果 JSON 到 stdout。
7. **禁止伪造结果**：生成/渲染失败必须报明确错误，保留现场路径。
8. **逐镜原创是默认（铁律）**：配音完成后、合成前，agent 必须**逐镜亲手作画**——
   读该镜旁白 + 导演批注，为每一镜设计专属构图与动效（HTML + MV.* 原语），
   经 `make-video scene --shot sXX --from <html>` 过校验器落盘；不过闸就按反馈改。
   `draw` 的模板 forge 与语义轮转只是**无 agent 时的兜底**，禁止拿它交差——
   镜头画面的意义对位（"根据剧本拍电影"）不可外包给轮转模板。
   已落盘场景受幂等保护，重生成须显式 `make-video clean`。
   **反 PPT 捷径（血泪教训）**：曾出现「用一个 Python 函数 + 一份 BASE_CSS 套出全部镜头、
   主体是静态 SVG、只靠 `motifLoop` ±1.5° 微动、再走 `scene --from 落盘」的做法——
   origin 显示为「原创」，V-SCENE-007 也拦不住，但成片就是 PPT，被用户两次打回。
   **禁止用统一模板函数批量灌镜头，禁止把「静态示意图 + 入场淡入 + 微幅循环」当动效**。
   每镜的主体必须真的在动（点沿圆走、图形变形、数值生长、笔迹沿路径画出），
   运动幅度要让 1080p 肉眼可见；`motifLoop` 的环境循环只是陪衬，不能是画面的全部动作。
   一条自检：若把本片静帧拼成九宫格看起来像「一组同一版式的配图」，就是不合格，重画。
9. **配乐与音效是叙事的一部分，不是全片固定的背景（铁律）**：
   BGM **必须随本片的主题、风格、元素、动效而不同**——不同风格包、不同题材
   用不同的和弦气质 / BPM / 织体 / 音色；同一风格的不同段落也随情绪弧变化，
   **禁止所有片子都是同一首「万能 bed」**。音效同理：转场/重音的音色按风格
   与动作类型选用，**禁止全片每个切点都是同一条 `whoosh`（「嗖嗖嗖」是生硬感主因）**。
   配乐与音效方案在开工确认时写进 `audioPlan`，compose 按它参数化合成，不得在
   混音阶段只调 ducking 音量就当作「改了配乐」。
   验收要**真的听**：成片静音掉 VO 单听 BGM，要能听出情绪起伏与段落差异；
   连续两个切点的音效不应听起来一模一样。只做到机检 green 而配乐单一是失职。
   `audioPlan` 缺失时由 storyboard 阶段按讲稿主题/情绪弧/节奏自动生成建议（见
   `AUDIO_PLAN_SYSTEM_PROMPT`），用户/确认门显式填写的 `project.audioPlan` 优先；
   离线兜底按题材选 progression，不默认全片 `warm-jazzy`。渲染样片/重渲时，
   HyperFrames 读的是 `remotion/audio/` 下的音频副本，**不是项目根 `audio/`**；
   换 BGM 必须覆盖 `remotion/audio/bgm.wav` 并清 `remotion/.hyperframes` 与项目
   `cache/`，否则渲染器复用旧音频、成片音轨 md5 不变。可用
   `ffmpeg -i <成片> -map 0:a -c copy -f md5 -` 对比前后确认真的换乐。
9.5 **知识正确性铁律（按内容触发，不限于知识类 recipe）**：
   只要讲稿段落涉及知识/概念/原理/公式/数据（命中"定义、原理、机制、关系、变化、
   数字"等信号），编剧必须为每个知识段填 `knowledgeAnchor{coreConcept,mustShow,forbidden}`
   （V-SCP-009 warn / V-SCP-010 error，docs/10 权威）。`mustShow` 是**画面存在的理由**，
   必须写成可直接变成画面动作的可视化命题（"圆上点纵坐标随时间拉出正弦波"），
   不是"展示概念"这类空话。导演批注 A3 与 shot 原样透传该锚点，A4 确认表逐镜显示
   "必须画出/禁止"给用户核对；画师场景完成前逐条自检 mustShow 是否真实画出。
   **禁止用大字/标签/装饰粒子/无关动画替代可视化证明**；数学/知识类画面必须
   知识对象明确、关系真实正确、主体动画直接体现本质。
   **必须按"先样片确认、再全片"推进**：全片机检通过不等于用户验收通过——
   三角函数 v2 两次退回（元素镜头乱动、脱离 sin/cos、为阐述而阐述），
   就是跳过样片对齐 + 用装饰糊弄知识本质的结果。先出 1-3 镜/约 15 秒样片，
   用户确认视觉/音频/节奏方向后再铺开。
10. **切点与机位自检**：合成后看 `logs/cut-audit.json`——每个切点必须带动机或落的候选集，
   全片动机不得只剩一种；看 `logs/camera-rig.json`——末段应减速落定（`power2.out`），
   静止镜应是 `segments: []`（真静止），全片静止占比 ≤60%、运动式 ≥2 种。
   任一条不满足，先改分镜/动机，不要靠换转场词糊过去。
11. **素材自检**：合成前确认每镜模板在风格池内（`visuals.sceneDeny` 未命中），
    `css3d` 风格的场景真的调用了 3D 原语、`2d` 风格没混进 3D；V-STYLE-008 的
    warn 要么修画面，要么改风格声明，不允许「配色像、素材不像」的混搭交差。
    真实素材镜另查三件：入库时 V-AST-006 无 error、视频帧序列已落
    `remotion/media/<shotId>/frames/`、成片抽帧画面在变（不是首帧定格）；
    素材溯源（sourceUrl/license/credit）随索引保存，报告里不得留空。
12. **克隆换声验收**：换参考音频或换克隆引擎后，必须用本地 ASR（FunASR）对合成旁白
    逐句转写，与讲稿逐字比对**全对才采纳**（语速档位同样过这道闸，防变速压字）；
    不过闸就换参考音频或换引擎，禁止带错音出片。
13. **内容验收不可省**（v1.1.1 血泪）：形式全绿 ≠ 成片能看。出片前必须做两件事——
   ① 确认真的在用 LLM：`doctor` 里 LLM 引擎是 `api` 而不是 `template`；若讲稿里出现
   `【离线占位】` 标记，内容门 V-SCP-015 会直接报错，**此时不许交付**，去配
   `LLM_BASE_URL`/`LLM_MODEL`（本地端点可不填 key）后重跑。
   ② 读一遍讲稿与逐镜画面：30 段要真有 30 条不同信息（V-SCP-011 重复率 <20%）、
   无套话（V-SCP-012）、主题词落地（V-SCP-013）、画面形态不按周期轮转（V-RHY-011）。
   只跑通、不看内容就宣布完成，等于把「一张图反复放」当成交付。

## 验收标准（出片前逐条打勾）

成片可交付，当且仅当下列机检全绿、且人眼复核无异议：

| # | 判据 | 怎么核 | 不过怎么办 |
|---|---|---|---|
| 1 | 内容门零 error | `make-video gate` 输出 `errors: []`（V-SCP-011/012/013/015、V-RHY-011、V-STYLE-008 等） | 改讲稿/分镜，不许降级声明糊过去 |
| 2 | 真在用 LLM | `doctor` 里 LLM 引擎为 `api`；讲稿无 `【离线占位】` | 配 `LLM_BASE_URL`/`LLM_MODEL` 后重跑 |
| 3 | 逐镜原创 + 分批确认 | 每镜都有 agent 手写的 HTML 经 `scene --from` 落盘、无模板 forge 交差；每批静帧自检图已发用户且留痕到「继续」确认才进下一批 | 按校验器反馈逐镜重画；未拿到该批确认不许铺下一批 |
| 4 | 切点有动机 | `logs/cut-audit.json` 每切点带动机/落候选，全片动机不止一种 | 改分镜与动机，不换转场词糊 |
| 5 | 机位合规 | `logs/camera-rig.json` 末段减速落定（`power2.out`）、静止镜 `segments: []`、静止占比 ≤60%、运动式 ≥2 种 | 改分镜 |
| 6 | 素材可溯 | V-AST-006 无 error、视频帧序列在 `remotion/media/<shotId>/frames/`、成片抽帧画面在变、sourceUrl/license/credit 非空 | 重入库或换素材 |
| 7 | 换声逐字对 | 本地 ASR（FunASR）转写与讲稿逐字全对 | 换参考音频或换引擎，不带错音出片 |
| 8 | 现场可追 | 渲染失败保留现场路径并报明确错误；全程中文交互，结果 JSON 走 stdout | — |

反例（一律判不合格）：只跑通不看内容就宣布完成；拿 `draw` 的轮转模板当逐镜原创；`【离线占位】` 状态下交付；素材溯源留空。

## 方案文档树（深入设计与理论锚点）

```
program.md                    制片人工件：目标/P/Q/I/约束/时空契约
docs/01-项目方案.md           总纲：本质+双视角+部门划分+工件链
docs/02-职能分工总论.md       11 角色谱系/职责矩阵/工件登记表/反模式组织
docs/03-编剧部.md … 09-工程部.md   七个部门的模块四层+工件+校验域
docs/10-视觉与剪辑规范.md      V-* 不变量（公共法律，唯一权威登记处）
docs/11-风格库与类型配方.md    风格包 schema/沉淀流水线/十类配方/分类轴
docs/12-架构总览.md           分层/数据流/技术选型/ADR-1~11/CLI/测试
docs/13-优化落点地图.md        六层落点×三条路径的收益矩阵/判定速查/防腐机制（改哪里有用）
docs/14-真实素材与地图主轴.md   地理类题材骨架/地图落点投影/分级标注(region·flow·marker)/两个渲染陷阱
```
