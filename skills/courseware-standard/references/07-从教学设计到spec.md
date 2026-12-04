# 07 从教学设计到 spec：翻译法

> 前六篇讲「怎么做得跟标杆一样好」，这篇讲**怎么把一份教学设计变成 spec**。
> 这是最容易跑偏的一步：教学内容写得很全，翻成课件却变成一节讲稿。

## 输入决定输出

| 手上有什么 | 能做到什么 |
|---|---|
| 教参 + 教学设计 docx | 最好。能抄到能力目标、活动名、时间分配 |
| 只有课文 pdf | 能做出课件，但活动顺序要自己按教材教法排 |
| 只有主题词（"食品安全"） | 只能先走 `teach-material` 把结构想清楚，再来 |

**本技能不替代教学设计。** 它的输入是「已经想清楚的教学流程」，
输出是「按标杆水准物化的课件」。教学设计没想清楚就开工，
最后得到的一定是一堆好看的排版 + 一条看不清的教学线——比没有课件更糟。

## 第一步：从设计文档里挖四样东西

拿 U8 的 `U8 第二课时设计.docx` 举例，要挖的是：

### 1. 能力目标（写进封面/结语页，不进正文）

> 原文：「能小组合作完成 **Compare and say** 活动，用英语比较并表达两个节日的相同点和不同点」

挖法：**扫出每一个「能……」「会……」句式，看里面有没有动作名。**
这一句里挖出了两样：
- 一个标签语汇 `Compare and say`（→ 进语汇表第 18 条，标准里已经收了）
- 一个页型需求：需要一页韦恩图（比较相同/不同）

### 2. 环节顺序（决定 slide 的先后）

U8 第二课时的环节：`Warm up → Lead-in → Presentation → Practice → Production → Summary`

每个环节拆成 1~4 页。**一个环节一页是不够的**——Presentation 里有「看视频/听录音/读课文/学新词」
四件事，硬塞一页就成了一页讲稿。

### 3. 教参指定的活动名（直接就是标签）

教学设计里凡是引号引起来、或原文加粗的英文短语，几乎都是教参指定动作名：
`Listen and circle`、`Watch and sing`、`Read and answer`……

**这些不要改写。** 老师拿着教参照着上课，标签跟教参不一致，他就找不到。

### 4. 素材清单（决定媒体页）

设计文档里提到的「听录音」「看动画」「跟读」，每一处对应一个媒体。
把它们列成清单，标上「教材配套有 / 没有」——没有的才去 `media-gen` 造。

## 第二步：把环节翻成页型

一张对照表，照着填就不会错：

| 教学设计里的动词 | 页型 | 为什么 |
|---|---|---|
| 看动画、听录音 | `media` | 整屏媒体，学生注意力集中在一处 |
| 听后填空、听音写词 | `fill` | 空要逐条点出，跟着学生的反应走 |
| 读课文回答问题 | `read` | 左边课文右边问题，一眼能对照 |
| 选择、判断 | `choose` | 选项先出、答案后出，才有"选"的过程 |
| 比较两个东西 | `venn` | 左/右/交集，比表格直观 |
| 环节切换、宣布任务 | `section` | 标签 + 环节名，学生知道现在在干什么 |
| 开场 | `cover` | 单元 + 课时 |
| 收束 | `end` | 一句话，不写"谢谢观看" |

**一个环节里出现两个动词，就拆两页。** 这是唯一需要判断的地方，
判断依据是「学生要不要停下来做一个动作」。

## 第三步：写 spec 的顺序（别按页面顺序写）

按**页型**写，不按页面顺序写：

1. 先写 `cover` 和 `end`（定主题）
2. 再写所有 `section`（定环节骨架，这一遍能看出环节够不够）
3. 再写 `media`（定素材，这一遍能看出缺什么素材，尽早去要）
4. 最后写 `fill` / `read` / `choose` / `venn`（最费时间的正文内容）

原因：`section` 阶段发现少一个环节，改起来只是加一页；
写到正文才发现，前面全体的页码都要挪。

## 第四步：文字怎么裁

### 课件不是讲稿

| 该放 | 不该放 |
|---|---|
| 问题、答案、关键词 | 老师的讲解词 |
| 需要学生看的原文（可长，≤900 字） | 教师的批注、教学反思 |
| 标签、指令 | 「请同学们思考一下刚才我们……」 |

判据：**这一句如果投影出来念，学生会不会觉得被当傻子。**
会 → 删。老师的话用嘴说，不用屏幕说。

### 英文原文不动

课文、单词、答案照抄教参。**一个词都不许"润色"。**
机检查不出抄错一个 `vegetable`，但学生会学到错的。

### 中文只在必要时出现

标杆 7758 字里，中文极少：只有环节名和必要的指令。
英语课上满屏中文，学生就不看英语了。要解释就口头解释。

## 第五步：动效跟着教学动作走

动效不是装饰，是**控制信息释放的节奏**。

| 教学动作 | 动效 | 为什么 |
|---|---|---|
| 「先别看答案，想一想」 | 答案 `click`，不 `after` | 等学生想完再点 |
| 「跟老师读一遍」 | 句子 `click` 逐条 | 读一条点一条 |
| 「听录音，然后回答」 | 媒体 `play_media`，问题 `click` | 先听，再出问题 |
| 「一起看这个空」 | 空答案 `click wipe(down)` | 下擦除 = "填进去"的感觉 |
| 环节过渡 | 标题 `after fade` | 自动出，不占老师的点击 |

反面：一页 8 个答案全设成 `after`（自动连播）——技术上合规、`effect-coverage` 满分，
课堂上学生来不及想，老师也来不及点。这是本技能唯一不能机检的质量项，
所以 `skill.json` 里 `a4` 是 `human`。

## 第六步：交付前对一遍

`templates/交付核对清单.md` 是逐条打勾的表，二十项左右。
其中**只有三项必须人做**（放映、目标机打开、教材对词），其余都能机检。

## 一个完整的翻译实例

教学设计原文：
> 1. Warm up: sing the song "We wish you a merry Christmas"
> 2. Lead-in: 看图猜节日
> 3. Presentation: 看动画，回答 What festivals? 
> 4. Practice: 听录音填空 When is the Spring Festival?
> 5. Production: 小组比较春节和圣诞节（Compare and say）
> 6. Summary

翻成 spec：

```json
[
  {"type": "cover",   "title": "Unit 8  We love festivals", "sub": "Period 2  Story time"},
  {"type": "section", "tag": "Watch and sing",  "step": "Step 1", "name": "Warm up"},
  {"type": "media",   "tag": "Watch and sing",  "media": {"src": "song/christmas.mp4", "mime": "video/mp4", "dur_ms": 62000}},
  {"type": "section", "tag": "Listen and guess","step": "Step 2", "name": "Lead-in"},
  {"type": "choose",  "tag": "Listen and guess","question": "Which festival is it?", "options": ["A. Spring Festival", "B. Christmas", "C. Halloween"], "answer": "B"},
  {"type": "section", "tag": "Watch and circle","step": "Step 3", "name": "Presentation"},
  {"type": "media",   "tag": "Watch and circle","media": {"src": "video/story.mp4", "mime": "video/mp4", "dur_ms": 98933},
                      "question": "What festivals does the story talk about?",
                      "answers": ["The Spring Festival.", "Christmas."]},
  {"type": "read",    "tag": "Read and answer", "passage": "...", "question": "...", "answers": ["...", "..."]},
  {"type": "section", "tag": "Listen and fill", "step": "Step 4", "name": "Practice"},
  {"type": "fill",    "tag": "Listen and fill", "question": "When is the Spring Festival?",
                      "lines": ["It is in ______ or ______ ."], "answers": ["January", "February"]},
  {"type": "section", "tag": "Compare and say","step": "Step 5", "name": "Production"},
  {"type": "venn",    "tag": "Compare and say","question": "What do they both have?",
                      "left": ["red packets", "dumplings"], "right": ["presents", "turkey"], "both": ["family dinner"]},
  {"type": "end",     "text": "Festivals bring families together."}
]
```

6 个环节 → 13 页。

**注意 Step 1 用了两页**（section + media）：如果合成一页，
标签和视频挤在一起，视频会缩到一半大。这是「一个环节出现两个动词就拆」的实例。
