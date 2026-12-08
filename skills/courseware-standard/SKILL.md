---
name: courseware-standard
description: 按 U8 标杆新做英语课件：8 种固定页型 + 手写 OOXML 动效 + 音视频通道 + 机检门，python-pptx 秒级生成。触发：按同样标准做新课时课件、课件放映像静态 PDF。
origin: candidate
tools: tools.json
---

# 按标杆水准新做课件（courseware-standard）

**一句话**：把「一份好课件为什么好」变成可机检的标准 + 一个只会按标准出活的生成器。
输入是新课时内容（教学设计 docx / 课文 pdf），输出是同等水准的 pptx。

## 与其它技能的边界（先看这条，别做错）

| 技能 | 管什么 | 什么时候用 |
|---|---|---|
| **courseware-standard**（本技能） | 按标杆**新做**：页型、动效、音视频通道、机检 | 有新内容要出一份新课件 |
| `pptx-replicate` | **保真搬运**现成 pptx 成可编辑副本 | 手上有一份好 pptx，要一模一样再来一份 |
| `teach-material` | 内容结构（学习目标/概念依赖/练习/check） | 先把教学设计想清楚 |
| `media-gen` | 产出配图/视频/配乐文件 | 缺素材，先造素材 |

**最容易犯的错**：把它做成复制技能。复制是 `pptx-replicate` 的活（用 COM `InsertFromFile`）；
本技能从空白页按标准搭，用 python-pptx + 手写 XML，不走 COM。

## 五条铁律

1. **标准是数据**。唯一标准源 `standards/u8-baseline.json`；`check_deck.py` 只读它。
   改 json = 改标准，必须同时重跑「标杆自检 + 变异测试」。
2. **标准必须让标杆自己跑通**。标杆上残留的 ERROR 只能来自 `known_defects`，
   多一条即检查器误判——先修检查器，不许改标杆迁就规则，也不许加豁免硬掰成 PASS。
3. **检查器必须自证不空转**：① 采到 0 个对象 → FATAL；② `tests/mutate_test.py`
   故意破坏副本，对应规则必须 FAIL。只跑标杆 PASS 等于自说自话。
4. **版式不许自由发挥**。只有 8 种页型、每种一种排法；spec 只给内容不给坐标。
5. **素材不自造、先借用**。新内容的配图/视频/配乐由 `media-gen` 产出后填进 spec。

## 工作流

```
① 采标准（只做一次）  scripts/profile_tags.py <标杆.pptx> → 标签实测画像
                      scripts/check_deck.py --deck <标杆> → 必须 PASS
② 写 spec             从 references/07 的翻译法起步，照 templates/deck.spec.json
                      按 8 种页型填内容（只填内容，不填坐标）
③ 生成               scripts/build_deck.py --spec s.json --out x.pptx
④ 机检               scripts/check_deck.py --deck x.pptx → 必须 PASS
⑤ 自证检查器          tests/mutate_test.py --deck <标杆> → 8/8
⑥ 人验               templates/交付核对清单.md 逐条打勾
```

技能工具版（供宿主直接调用，不必记路径）：`deck_build{spec,out}` / `deck_check{deck,json_out}`。
`build_deck.py` 每次启动先跑 `assert_std_consistent()`：本地 `STD` 常量与
`standards/u8-baseline.json` 只要有一项对不上（filters / 字号阶梯 / 画布 EMU / 字数上限）
就当场退出，不生成半成品——两份源不许悄悄漂移。

## 文件地图

| 要做什么 | 看哪 |
|---|---|
| 知道「同等标准」具体是多少 | `references/01-标杆解剖.md` |
| 挑页型、知道每页怎么排 | `references/02-八种页型.md` |
| 写/改动效 | `references/03-动效引擎.md` |
| 加音频、修「点不出来」 | `references/04-音视频通道.md` |
| 检查器报错看不懂、要改规则 | `references/05-机检九条与口径陷阱.md` |
| 机器查不了什么、环境要求 | `references/06-环境约束与不可机检项.md` |
| 手上是教学设计，要变 spec | `references/07-从教学设计到spec.md` |
| 抄一份能跑的 spec | `templates/deck.spec.json` |
| 交付前逐条核 | `templates/交付核对清单.md` |

## 8 种页型

| 页型 | 用途 | 必需的动效 |
|---|---|---|
| `cover` | 封面 | 标题 entr |
| `section` | 环节过渡 | 标题 entr |
| `media` | 整屏媒体（看/听） | 媒体 `play_media` |
| `fill` | 听/读后填空 | 每个空 `entr` 逐条点出 |
| `read` | 阅读问答 | 答案 `entr`，按行展开 |
| `choose` | 选择题 | 选项逐个 `entr`，正确项高亮 |
| `venn` | 韦恩图对比 | 左/右/交集 三段 `entr` |
| `end` | 封底 | 一句话 `entr` |

## 上工前必须记住的四件事

- **动效只能手写 XML**：`anim.py` 只暴露 `click/after/with_/exit_/play_media/attach`，
  filter 白名单只有 `wipe(left) wipe(down) wipe(up) fade`，entry 恒 500ms。
  `attach()` 是**整块替换** `p:timing`——python-pptx 的 `add_movie()` 会塞一个
  `p:video>p:cMediaNode` 进去，不被覆盖就会两套播放控制打架。细节见 `references/03`。
- **音频通道两处同时改**：节点 `<a:videoFile>`→`<a:audioFile>`（**按 shape id 限定**，
  视频也是 videoFile），且 `slideN.xml.rels` 那条关系的 `Type` 改 `.../audio`。
  只改一处 = PowerPoint 提示修复。细节见 `references/04`。
- **只数顶层形状**：组合 `grpSp` 已聚合子孙文字，再逐个算一遍文字量会翻倍
  （p16: 607→1023），越界也会凭空几十条。覆盖率分母是**内容页**不是全篇。
  画布用整数 EMU `12192000`，别拿 `13.333 in` 反算（少 305 EMU）。见 `references/05`。
- **机检绿 ≠ 能上课**：动效顺序是否符合教学节奏、放映时有没有切字、目标机的字体与
  音频编解码，都是如实登记的 human 项。交付前必须放映走一遍。见 `references/06`。

## 验收

`skill.json` 四条，两条 assert 两条 human：

- **a1** 新课件 `check_deck.py` exit 0（未归因 ERROR=0，WARN 允许）。
- **a2** 同一套标准在标杆上 exit 0，且残留 ERROR 与 `known_defects` 逐条对应。
- **a3** `tests/mutate_test.py` 8/8 命中（证明检查器不空转）。
- **a4** human：PowerPoint 里能正常放映——动效逐条点出、音视频可播放、无「需要修复」。

```bash
python scripts/check_deck.py --deck outputs/xx.pptx    # exit 0 = PASS
python tests/mutate_test.py --deck <标杆.pptx>          # exit 0 = 检查器不空转
```

两条都 exit 0 才算这个技能是活的；只跑第一条等于自说自话。

## 如实登记：不做的与不可机检的

- **不产互动课件**：本技能输出放映型 pptx（页内动效控节奏），没有作答采集/判分。
  要做自动批改是另一个技能的事。
- **`off-canvas` 只能是 WARN**：标杆自身 45 处越界全是出血设计；从 XML 分不清
  「故意出血」与「事故切字」，判 ERROR 只会逼出豁免名单，最后连真事故一起豁免。
- **`tag-vocab` 只能是 WARN**：新课时会有新的教学动作（`Listen and imitate` 就差点被漏掉），
  语汇表是建议集不是法律。
- **五项不可机检**（动效节奏/切字/字体可用性/音频编解码/教学正确性）见 `references/06`。

## 触发范围（完整描述）

> 目录页只保留一句摘要（单条 120 字符预算，见 `runtime/crates/agent-loop/src/skills.rs`
> 的 `clamp_desc`）。以下是原先写在 frontmatter `description` 里的全文，逐字保留：

按 U8 标杆水准新做一份英语课件（不是复制现成 pptx）：8 种固定页型 + 手写 OOXML 动效引擎 + 音视频通道 + 机检门。python-pptx 生成、秒级完成、可挂看板 cmd check。Invoke when 用户要「按同样标准做新课时课件」「新主题做成这个水准的课件」「做一份带动效/视频/配乐的英语课件」，或问课件为什么放映像静态 PDF、媒体点不出来、标签位置不统一。
