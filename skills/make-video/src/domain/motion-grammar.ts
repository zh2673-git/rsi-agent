/**
 * 动效语法层（M4 美术摄影部 · P7：吸收阿杜 adu-motion-video + 花叔 huashu-art-motion）
 *
 * 为什么需要这一层：分镜只决定「这一镜画什么」，剪辑只决定「怎么接」，
 * 中间还缺「怎么动」。缺这一层的结果是——画面很稳但很素，或者很炫但和文案没关系。
 * 语法层把「这段口播在干什么 → 用哪种画法动」这件事变成可判定、可审计的纯函数。
 *
 * 三个出口：
 *   pickGrammar(narration, ctx)      → 语法 id（选型，纯函数）
 *   actionSheet(shot, grammar)       → 八字段动作谱（阿杜的动作谱方法）
 *   auditMotionMix(timeline, byShot) → 混剪审计（花叔的硬 lint）
 *
 * 数据归属：语法表是本模块的只读常量；每镜落成的动作谱写 project.json
 * 的 shots[].visual.params.actionSheet（项目独占，人工可改）。
 */

import { PUSH_CAMERAS } from '../core/validators/scene.js';

export type GrammarId =
  | 'y1_flat_explainer' // Kurzgesagt：扁平无描边、尺度穿行
  | 'y2_collage' //        Vox：剪报、红线、荧光笔
  | 'y3_whiteboard' //     白板：笔尖揭开线稿，最后拉远看全图
  | 'y4_story' //          故事型简笔：换姿势 0.1s 快切后定住，笑点靠反应特写
  | 'y5_kinetic_type' //   动态文字：字是演员，关键词踩重音砸进来
  | 'y6_mechanism' //      机制拆解（P8）：外壳打开→部件逐个点亮→力传导到结果
  | 'y7_system_map' //     系统地图（P8）：全貌定场→局部放大→回望全图
  | 't1_3b1b' //           3Blue1Brown：一个对象形变成下一个，几乎不切
  | 't2_keynote' //        发布会：一屏一件事，产品/截图当主角
  | 't3_finance' //        财经图表：先搭坐标系，再让数据长出来
  | 'b_roll'; //           兜底：无形式可依时的实拍/氛围镜

export interface GrammarSpec {
  id: GrammarId;
  /** 用户叫法/语义触发词（命中即加分，不看顺序） */
  cues: string[];
  /** 这段口播在讲什么（选型理由，写进 IR 让决策可追溯） */
  when: string;
  /** 什么情况别选它（花叔选型表右列） */
  avoid: string;
  /** 典型动作序列：本质是「这一镜的动作剧本」，场景作者照此写 MV.* */
  motionBeats: string[];
  /** 机位偏好（v3 词表内的值；punch-in/whip-pan 是标点，受预算约束） */
  cameraBias: string[];
  /** 文字主导镜占比上限（花叔：文字主导 ≤30%） */
  textShare: number;
  /** 这一派「画要一直是活的」用的母题（环境层，与主动作分离） */
  motifs: string[];
  /**
   * 该语法能由哪些场景模板承载（L2 场景 ↔ L3 语法的映射）。
   *
   * 为什么必须有这一层（2026-11-16，P12 阶段2）：
   * 此前语法与模板之间**没有任何映射**——语法说「怎么动」，模板说「画成什么样」，
   * 两边各自选型，选出来的组合可能互不兼容（y5 动态文字落到「对比舞台」上）。
   * 有了 sceneForms，选型时就能保证「选中的语法有模板能接」。
   *
   * 值的来源：`templates/scenes/<kind>.meta.json` 的 `grammar` 字段（模板契约层）。
   */
  sceneForms: string[];
  /**
   * 该语法的能量档（0-1）：这一镜「该有多快/多猛」。
   *
   * 此前这张表住在 `continuity.ts` 的 GRAMMAR_ENERGY 里，与语法本体分居两处——
   * 加语法时忘了同步，就是一次静默漂移。现在并进 GrammarSpec 本体。
   */
  energy: number;
}

/**
 * 十一种语法（y1-y7 / t1-t3 + b_roll 兜底）。
 * motionBeats 里的箭头 = 动作的先后关系，不是时间刻度——
 * 阿杜的要点是「保留动作之间的关系比照抄总秒数更重要」。
 */
export const GRAMMARS: GrammarSpec[] = [
  {
    id: 'y1_flat_explainer',
    cues: ['尺度', '里面是什么', '机制', '结构', '系统', '细胞', '宇宙', '原子', '层', '放大', '缩小', '组成', '原理'],
    when: '讲一个概念、一个机制，需要一个能无限缩放的具体对象',
    avoid: '没有真实材料可贴时用 y2 会变成假档案；讲自己经历时用 y4',
    motionBeats: ['主体淡入定场', '→ 环境母题开始循环', '→ 尺度推进（推/拉揭示内部）', '→ 关键部件逐个点亮', '→ 拉远交代全貌'],
    cameraBias: ['push-in', 'dolly-in', 'pull-out'],
    textShare: 0.3,
    motifs: ['float', 'pulse', 'rotate'],
    sceneForms: ['atmosphere', 'chart', 'depth-layers', 'iso-stage', 'typography'],
    energy: 0.55,
  },
  {
    id: 'y2_collage',
    cues: ['证据', '截图', '新闻', '档案', '报道', '对比', '前后', '资料', '原文', '记录', '出处', '调查'],
    when: '有真实材料、截图、原话，观众要亲眼看到出处',
    avoid: '没有真实材料时用它会长出假档案',
    motionBeats: ['桌面/画布铺开', '→ 材料以冲印件落下（错峰）', '→ 高亮扫过要读那一行', '→ 红线连接两件材料', '→ 拉远看全桌'],
    cameraBias: ['pan', 'pan-left', 'push-in'],
    textShare: 0.25,
    motifs: ['shimmer', 'sweep'],
    sceneForms: ['compare-stage', 'paper-stage'],
    energy: 0.65,
  },
  {
    id: 'y3_whiteboard',
    cues: ['为什么', '推导', '一步一步', '推理', '论证', '因为', '所以', '得出', '证明', '怎么算'],
    when: '边讲边推导，说一句写一句，最后拉远看全图',
    avoid: '一次整屏切换的快剪段落',
    motionBeats: ['白板留白', '→ 笔尖擦除式揭出第一行（maskReveal）', '→ 相机跟到论证点（横移）', '→ 逐行追加', '→ 结尾拉远看全图'],
    cameraBias: ['pan', 'pan-left', 'dolly-out'],
    textShare: 0.35,
    motifs: ['shimmer', 'scan'],
    sceneForms: ['paper-stage', 'process-track'],
    energy: 0.45,
  },
  {
    id: 'y4_story',
    cues: ['我', '那次', '结果', '翻车', '笑', '尴尬', '没想到', '后来', '然后我', '亲身', '经历'],
    when: '第一人称讲经历、翻车、笑点；观众要的是「这个人」',
    avoid: '自带好消息情绪的产品发布用它会被压住',
    motionBeats: ['角色姿势快切后定住（0.1s）', '→ 反应特写跳近', '→ 笑点那一下闭嘴+定格', '→ 停顿后再接下一句'],
    cameraBias: ['static', 'punch-in', 'tilt-up'],
    textShare: 0.2,
    motifs: ['pulse', 'settle'],
    sceneForms: ['comic-symbol', 'comparison', 'talking-head'],
    energy: 0.35,
  },
  {
    id: 'y5_kinetic_type',
    cues: ['第一步', '第', '个', '三点', '清单', '阶段', '总结', '金句', '关键', '记住', '只有', '从来', '本质'],
    when: '清单、几个要点、几个阶段、一句金句；信息是结构不是画面',
    avoid: '有能变形的对象时用 t1 更有说服力',
    motionBeats: ['关键词整词砸入（slam）', '→ 主词拉开字距定住', '→ 辅助词错峰跟上', '→ 色带/擦除换场', '→ 数字滚动落定'],
    cameraBias: ['punch-in', 'static', 'drift'],
    textShare: 0.7,
    motifs: ['shimmer', 'float', 'scan'],
    sceneForms: [
      // S1-B（PLAN §17.4）：池 1 → 5。此前 y5 只有 kinetic-type 一个承载形态，
      // 而 30 镜样片里 20 镜选了 y5 → 画面 20 镜全是同一张动态大字。
      // 依据不是「谁长得像」，而是**这 4 个模板的 HTML 真的调用了 y5 的三条动作要求**
      // （slam|emphasis|punch + staggeredIn|counter + motifLoop，实测逐个 MV.* 清单）：
      //   flow           slam / staggeredIn / motifLoop
      //   compare-stage  punch / staggeredIn / motifLoop
      //   hierarchy-stack punch / staggeredIn / motifLoop
      //   process-track  punch / staggeredIn / motifLoop
      // 只加「真的做到了」的模板——否则 V-MOT-023 会把正常的镜判 error（这正是
      // 本轮之前 y5 机械失败的原因）。
      'kinetic-type',
      'flow',
      'compare-stage',
      'hierarchy-stack',
      'process-track',
    ],
    energy: 0.85,
  },
  {
    id: 'y6_mechanism',
    cues: ['原理', '机制', '内部', '拆开', '拆解', '怎么运作', '怎么工作', '组成部分', '零件', '模块', '协作', '传导', '触发', '驱动'],
    when: '讲一个东西内部怎么运作：拆开外壳、部件逐个上场、力传导到结果',
    avoid: '只是罗列部件名称而没有「怎么动起来」时，用 y1 讲尺度更清楚',
    motionBeats: ['外壳/整体先定场（maskReveal 揭出）', '→ 部件逐个点亮（staggeredIn 错峰）', '→ 关键部件高亮 + 位移到联动位', '→ 力传导：A 动→B 跟→结果出现', '→ 收回到整体（morphTo 合拢）'],
    cameraBias: ['push-in', 'crane-up', 'drift'],
    textShare: 0.25,
    motifs: ['float', 'rotate', 'compress'],
    sceneForms: [
      // S1-B：池 1 → 2。y6 要求五项原语齐全（maskReveal + staggeredIn|counter +
      // highlight|emphasis + morphTo + motifLoop），15 个模板里**只有这两个**同时具备
      // （逐个 MV.* 实测）：deep-stage（maskReveal/staggeredIn/highlight/morphTo/motifLoop）、
      // paper-stage（maskReveal/cards/highlight/morphTo/staggeredIn/motifLoop）。
      // 池到不了 4–5 不是选择，是存量模板的能力边界：硬把别的模板算进来，
      // V-MOT-023 会立刻把该模板判 error（它的画面里根本没有 morphTo）。
      'paper-stage',
      'deep-stage',
    ],
    energy: 0.8,
  },
  {
    id: 'y7_system_map',
    cues: ['系统', '全局', '整体', '架构', '地图', '全貌', '生态', '之间', '关系', '层级', '脉络', '链路', '拓扑'],
    when: '讲多个主体之间的关系/一张地图：先看全貌，再放大关键局部，最后回望全图',
    avoid: '只有一个主体时用 t1/y6——地图至少要三件事物才成立',
    motionBeats: ['全貌定场（整张地图淡入）', '→ 关系线逐条描出（maskReveal）', '→ 推进到关键局部（punch-in 停住）', '→ 局部细节点亮 + 数字/名词落定', '→ 拉远回望全图（pull-out 收束）'],
    cameraBias: ['pull-out', 'push-in', 'crane-down'],
    textShare: 0.3,
    motifs: ['float', 'pulse'],
    sceneForms: ['compare-stage', 'hierarchy-stack'],
    energy: 0.6,
  },
  {
    id: 't1_3b1b',
    cues: ['变成', '转成', '映射', '矩阵', '梯度', '概率', '网络', '函数', '向量', '输入', '输出', '训练'],
    when: '讲一个机制怎么一步步变成另一个东西；颜色=概念名，几乎不切',
    avoid: '没有能变形的对象时（清单/金句）用它',
    motionBeats: ['黑底只放正在讲的那一个对象', '→ 用 morphTo 变成下一个概念', '→ 停在结论上让它读', '→ 镜头穿越到细节', '→ 概念接力'],
    cameraBias: ['drift', 'push-in', 'dolly-out'],
    textShare: 0.25,
    motifs: ['shimmer', 'breathe'],
    sceneForms: ['deep-stage', 'iso-stage'],
    energy: 0.4,
  },
  {
    id: 't2_keynote',
    cues: ['产品', '功能', '发布', '上线', '版本', '参数', '规格', '界面', '演示', '教程', '设置', '一键'],
    when: '产品/功能发布、版本更新、教程步骤、参数公布；一屏一件事',
    avoid: '玻璃和光斑不承载逻辑，别用来讲机制',
    motionBeats: ['一屏一件事定场', '→ 主角（截图/实物）推近', '→ 名词与数字在口播说到时落定', '→ 相邻功能卡压后', '→ 换屏'],
    cameraBias: ['push-in', 'dolly-in', 'static'],
    textShare: 0.35,
    motifs: ['float', 'pulse'],
    sceneForms: ['kinetic-type', 'talking-head', 'typography'],
    energy: 0.6,
  },
  {
    id: 't3_finance',
    cues: ['增长', '下降', '百分', '%', '倍', '营收', '份额', '数量', '人均', '成本', '每年', '数据', '统计', '翻'],
    when: '讲数字、增长、走势、对比；观众会截图较真',
    avoid: '一段里只有一个数——用 t2/y5 的大数字，不画图表',
    motionBeats: ['先搭坐标系（轴线擦出）', '→ 数据自己长出来（counter/描线）', '→ 只标一件事（高亮扫过）', '→ 缓推该数据点约 1s', '→ 拉回全图'],
    cameraBias: ['push-in', 'pull-out', 'dolly-in'],
    textShare: 0.3,
    motifs: ['shimmer', 'sweep'],
    sceneForms: ['chart', 'compare-stage'],
    energy: 0.9,
  },
  {
    id: 'b_roll',
    cues: [],
    when: '无形式可依的氛围/过渡镜',
    avoid: '能用前八种讲清时别用它（它是兜底不是风格）',
    motionBeats: ['主体定场', '→ 环境母题循环（画一直是活的）', '→ 慢漂', '→ 收在可读的静止'],
    // C1（P13 阶段2）：第三位曾是 'slow-drift'——但 normalizeCameraBias 把
    // slow-drift 归一为 drift（本文件 :588 附近），cameraBias[2] 永远到不了
    // 任何词表（actionSheet 只取 cameraBias[0]），是纯幽灵值。删除，防「词表里有
    // 一个永远不生效的词」式声明腐烂（与 page-turn 事故同类，见 TransitionKind 注）。
    cameraBias: ['drift', 'static'],
    textShare: 0.15,
    motifs: ['float', 'pulse', 'rotate', 'breathe'],
    sceneForms: ['atmosphere', 'depth-layers', 'iso-stage'],
    energy: 0.3,
  },
];

export function getGrammar(id: GrammarId | string): GrammarSpec {
  const found = GRAMMARS.find((g) => g.id === id);
  return found ?? GRAMMARS[GRAMMARS.length - 1]!;
}

export interface GrammarContext {
  /** 这一镜是否有真实素材（截图/录屏/照片） */
  hasRealMaterial?: boolean;
  /** 这一镜画面是否以文字为主（导演声明） */
  textLed?: boolean;
  /** 前两镜用过的语法（防连用） */
  recent?: GrammarId[];
  /** 本镜是否只有一个数字（花叔兜底二：不画图表，用大数字） */
  singleNumber?: boolean;
  /**
   * 风格包的 sceneBias（语法必须能在该风格的素材语言里落地）。
   *
   * **P12 阶段2 起真正生效**：此前这个字段定义了但全仓 0 消费——
   * 语法选型完全不看风格，于是「科技风格 + 科普内容」会选出与科技无关的语法。
   * 现在它作为**硬排除**：语法没有任何 sceneForm 落在风格偏好池里，就不能选它。
   */
  styleBias?: string[];
  /**
   * 可用的场景模板池（风格筛过的候选池 + 配方模板）。
   *
   * 与 styleBias 的分工：styleBias 是「这一派偏好的形态」，
   * scenePool 是「这一镜实际能用的形态」。真正的硬边界是 scenePool——
   * 语法选出来必须有模板能接，否则画面与动效对不上。
   */
  scenePool?: string[];
  /** P8-T6 文字主导闸：前文 y5 已超配额时抑制 y5（硬排除而非扣分） */
  suppressTextLed?: boolean;
  /** 死板清除 X2（2026-11-14）：上一镜已落 b_roll 时抑制 b_roll 兜底（成对氛围镜=不会选型的默认） */
  suppressBroll?: boolean;
  /**
   * T1c 全片节奏曲线（2026-11-14）：本镜所处幕的能量目标（0-1）。
   * ≥0.7 偏向高能量语法（t3/y5/y6），≤0.4 偏向低能量（b_roll/y4/t1）——
   * 「先快后慢再收束」从文案变成参数，选型时看得见全片形状。
   */
  energy?: number;
  /**
   * 选型种子（S2）：通常传镜头 id。
   *
   * 为什么需要它：`.sort((a,b)=>b.score-a.score)` 在 V8 里是稳定排序，
   * 于是**同分一律退回 GRAMMARS 的声明序**——30 镜样片里 `y1 t2 y5` 反复十轮，
   * 不是模型的选择，是「同分 + 稳定排序」的必然。有了种子，同分时按
   * `hash(seed|grammarId)` 排序：同一镜永远同一语法（纯函数不变），
   * 不同镜即使旁白措辞雷同也会落到不同语法。
   */
  seed?: string;
  /**
   * 最近几镜**实际落成的画面形态**（模板 id，即 sceneForm 名）——多样性目标的输入。
   *
   * 为什么不能从 `recent`（语法 id）反推：y5 与 t2 都承载 kinetic-type，
   * 两镜语法不同、画面却是同一个模板——用语法 id 反推会看不见这次重复，
   * 而「20/30 镜同一张模板」恰恰就是这么发生的。
   */
  formRecent?: string[];
}

const NUMBER_RE = /\d|百分|千|万|亿|倍|成|个点/;
const COMPARE_RE = /比|相比|而|反而|却|不是|而是|以前|现在|从前/;

/**
 * 语法 → 场景模板的相容性判定。
 *
 * 判据（按强度排序）：
 *   ① 语法声明的 sceneForms 与可用的 scenePool **有交集** → 相容；
 *   ② scenePool 为空（未知） → 相容（不因缺信息而排除）；
 *   ③ 语法没有声明 sceneForms → 相容（老语法不因新字段被误杀）。
 *
 * 为什么是「排除」而不是「加分」：如果语法选出来没有模板能承载，
 * 那一镜的动效与画面必然对不上——这是结构性错误，不是偏好差异。
 * 用加分的话，线索词一压就把不相容的语法选回来了。
 */
export function grammarFitsScenePool(g: GrammarSpec, ctx: GrammarContext): boolean {
  const pool = ctx.scenePool;
  if (!pool || pool.length === 0) return true;
  if (!g.sceneForms || g.sceneForms.length === 0) return true;
  return g.sceneForms.some((f) => pool.includes(f));
}

/**
 * 语法 → 风格偏好池的相容性判定（比 scenePool 更软）。
 *
 * 与 scenePool 的分工：scenePool 是**能不能**，styleBias 是**像不像**。
 * styleBias 命中给加分（风格偏好应当被尊重），
 * 但不命中不排除（风格池与语法池不是同一套，硬排除会把所有风格打死）。
 */
export function grammarFitsStyleBias(g: GrammarSpec, ctx: GrammarContext): boolean {
  const bias = ctx.styleBias;
  if (!bias || bias.length === 0) return true;
  if (!g.sceneForms || g.sceneForms.length === 0) return true;
  return g.sceneForms.some((f) => bias.includes(f));
}

/**
 * 平局打破：内容哈希（S2）。
 *
 * 为什么必须做：`.sort((a, b) => b.score - a.score)` 是**稳定排序**，同分时
 * 顺序就等于 GRAMMARS 的声明序——30 镜样片里 `y1 t2 y5` 交替十轮，
 * 每一轮里 y1 与 t2 都是 4 分并列、y1 因声明在前而胜出，接着两者都进
 * `recent` 被排除、y5 以 3 分补位。这不是导演的选择，是「同分 + 声明序」
 * 的算术结果。改按内容哈希排，同分也会因旁白/镜号不同而分散。
 *
 * 纯函数契约不变：同一 (seed, narration, grammarId) 永远同一排序键。
 */
function tieBreak(seed: string, narration: string, id: string): number {
  const s = `${seed}|${narration}|${id}`;
  let h = 2166136261;
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/** 同一形态在窗口内重复到第几次开始衰减（S2 多样性目标） */
const FORM_REPEAT_CAP = 2;

/**
 * 多样性系数（S2）：风格加分不再是一个定值，而是**随重复次数衰减的权重**。
 *
 * 为什么保留加分而不删：实测删掉风格加分会退化为 b_roll 刷屏（4/0/10）——
 * 风格先验是基底，不是噪音。但它原先只有「命中/不命中」两态，于是
 * vibe-cosmos 的 sceneBias（kinetic-type / deep-stage / typography / atmosphere）
 * 让 y1(+4)、t2(+4)、y5(+3) 三家的相对次序**恒定不变**，30 镜就只剩这三家。
 *
 * 现在：命中仍加分，但这一语法承载的形态在最近几镜里已被用到第 3 次起
 * 按 `cap / 最热形态次数` 衰减——**只衰减不删除**（系数恒 > 0）。
 * 取「最热形态」而不是求和：语法只要有一个承载形态已经饱和，
 * 选它就会再画一张同样的画面，这才是要压的那件事。
 */
function diversityFactor(forms: string[], formRecent: string[]): number {
  if (forms.length === 0 || formRecent.length === 0) return 1;
  let worst = 0;
  for (const f of forms) {
    let c = 0;
    for (const r of formRecent) if (r === f) c += 1;
    if (c > worst) worst = c;
  }
  if (worst <= FORM_REPEAT_CAP) return 1;
  return FORM_REPEAT_CAP / worst;
}

/**
 * 语法选型（纯函数：同一输入永远同一语法）。
 *
 * 分两轮：先按硬规则排除候选，排空了再放宽——这样「不许连用」和
 * 「只有一个数不画图表」是**排除**而不是扣分（扣分会被线索词淹没：
 * 「增长了百分之三十」的线索词得分远高于 -2 的惩罚，等于没生效）。
 *
 * 第一轮候选（硬规则）：
 *   - 前两镜用过的语法排除（花叔：同一个模板不要连续用两次）
 *   - singleNumber 时排除 t3（花叔兜底二：一个数用大数字，不画图表）
 *   - hasRealMaterial 时排除 y3（白板不贴真实截图）
 *   - **P12 阶段2**：语法必须有一个 sceneForm 落在可用场景池里（否则画面接不住）
 * 第二轮打分（在候选内）：线索词命中 + 结构关系 + 风格偏好；都 0 分 → b_roll。
 *
 * 为什么不给「默认语法」：默认就是「每镜都一样」的根源。
 */
export function pickGrammar(narration: string, ctx: GrammarContext = {}): GrammarSpec {
  const text = narration.toLowerCase();
  const recent = ctx.recent ?? [];

  const isExcluded = (g: GrammarSpec): boolean => {
    if (g.id === 'b_roll') return !ctx.suppressBroll; // 兜底永远可选；上镜已 b_roll 时抑制（X2）
    if (recent.includes(g.id)) return true;
    if (ctx.singleNumber && g.id === 't3_finance') return true;
    if (ctx.hasRealMaterial && g.id === 'y3_whiteboard') return true;
    // P8-T6 文字主导闸：y5 是重音大户（slam 受 V-MOT-013 预算），
    // 导演声明文字主导或显式降低 y5 权重时，把它移出候选而不是靠扣分（扣分会被线索词淹没）
    if (ctx.suppressTextLed && g.id === 'y5_kinetic_type') return true;
    // P12 阶段2：场景池相容性（硬排除）——选出来的语法必须有模板能承载
    if (!grammarFitsScenePool(g, ctx)) return true;
    // T1c 能量曲线：低能量幕排掉高能量语法（反之亦然）——但只排到「次优候选」层，
    // 全排除会让候选池空转 b_roll（那才是真死板）。b_roll 已在上面按 suppressBroll 处理。
    if (ctx.energy !== undefined) {
      // 能量判定改用 GrammarSpec.energy 本体（原先是 continuity.ts 里另立的一张表，
      // 加语法忘同步就是一次静默漂移）
      const e = g.energy;
      if (ctx.energy >= 0.7 && e <= 0.4) return true;
      if (ctx.energy <= 0.4 && e >= 0.8) return true;
    }
    return false;
  };

  const score = (g: GrammarSpec): number => {
    let s = 0;
    for (const cue of g.cues) {
      if (cue && text.includes(cue.toLowerCase())) s += cue.length >= 3 ? 2 : 1;
    }
    // 结构关系（不依赖线索词，只看句子形状）
    if (g.id === 't3_finance' && NUMBER_RE.test(narration)) s += 2;
    if (g.id === 'y2_collage' && COMPARE_RE.test(narration)) s += 1;
    if (g.id === 'y5_kinetic_type' && /[：:]|一是|二是|三是/.test(narration)) s += 1;
    if (g.id === 'y4_story' && /我|我们/.test(narration)) s += 1;
    // 素材兜底：有真实素材时优先能给材料位置的语法
    if (ctx.hasRealMaterial && (g.id === 't2_keynote' || g.id === 'y2_collage')) s += 3;
    // P12 阶段2 + S2：风格偏好加分（不是排除）——「这一派偏好的形态」应当被尊重。
    // 加 3 分 = 与线索词同级：风格与语义冲突时，语义赢；
    // 语义无明显倾向时，风格赢（这正是用户要的「整体像同一派」）。
    //
    // S2 改动：加分再乘**多样性系数**（见 diversityFactor）。原先是定值
    // 3 + min(2, hit-1)，对 vibe-cosmos 而言 y1/t2/y5 的相对次序恒定不变，
    // 于是风格先验变成「只有这三家可选」。现在同一形态在最近几镜里被用得多，
    // 这一家就衰减（不删除），窗口一过自动恢复。
    if (grammarFitsStyleBias(g, ctx)) {
      const bias = ctx.styleBias ?? [];
      const hit = g.sceneForms.filter((f) => bias.includes(f)).length;
      if (hit > 0) {
        const base = 3 + Math.min(2, hit - 1);
        s += base * diversityFactor(g.sceneForms, ctx.formRecent ?? []);
      }
    }
    return s;
  };

  // 平局打破（S2）：分数降序 → 同分按 hash(seed|narration|grammarId) 升序。
  // 没有 seed 时退回 hash(narration|grammarId)：仍是纯函数，只是同镜号同旁白的两镜
  // 会取到同一语法（这正是「同一输入永远同一语法」契约的要求）。
  const seed = ctx.seed ?? '';
  const order = (a: { g: GrammarSpec; score: number }, b: { g: GrammarSpec; score: number }): number => {
    if (b.score !== a.score) return b.score - a.score;
    return tieBreak(seed, narration, a.g.id) - tieBreak(seed, narration, b.g.id);
  };

  const strict = GRAMMARS.filter((g) => !isExcluded(g) && g.id !== 'b_roll');
  const ranked = strict
    .map((g) => ({ g, score: score(g) }))
    .filter((x) => x.score > 0)
    .sort(order);
  if (ranked[0]) return ranked[0].g;

  // 放宽：只有「连用」是软规则（可以放宽一次），singleNumber / hasRealMaterial 是硬规则不放宽。
  // suppressBroll 在放宽轮仍然生效（X2 的目的就是不让 b_roll 成对）——放宽后仍无候选
  // 才落回 b_roll（192 行兜底），此时是「真没有任何语法可讲」而不是「成对偷懒」。
  // P12 阶段2：场景池相容性在放宽轮仍然生效——放宽的是「连用」，不是「画面接不住」。
  //
  // S2：放宽的是**窗口 4 的多样性**，不是「相邻不重复」这条原始规则。
  // 二者要分开：窗口 4 是这一轮新加的表达质量目标（可以退让），
  // 而「同一语法不连用」是选型层从第一天就有的硬规则（花叔原话：同一个模板不要连续用两次）。
  // 之前两轮都用 `recent.includes` 判，放宽轮于是把「相邻」也一起放宽了——
  // 实测 win=4 序列里仍出现一次 `y1 y1` 相邻重复（第 26/27 镜），
  // 正是「相邻」被当成可退让项的结果。现在放宽轮只把相邻那条留着。
  const lastId = recent.at(-1);
  const relaxed = GRAMMARS.filter(
    (g) =>
      !(ctx.suppressBroll && g.id === 'b_roll') &&
      !(ctx.singleNumber && g.id === 't3_finance') &&
      !(ctx.hasRealMaterial && g.id === 'y3_whiteboard') &&
      !(ctx.suppressTextLed && g.id === 'y5_kinetic_type') &&
      !(lastId !== undefined && g.id === lastId) &&
      grammarFitsScenePool(g, ctx),
  )
    .map((g) => ({ g, score: score(g) - (recent.includes(g.id) ? 1 : 0) }))
    .filter((x) => x.score > 0)
    .sort(order);
  return relaxed[0]?.g ?? getGrammar('b_roll');
}

/**
 * 动作谱（阿杜八字段）：这一镜的动作剧本。
 * 写进 project.json 的 visual.params.actionSheet，是场景作者的施工图，
 * 也是「这一镜到底怎么动」的可审计凭据（V-MOT-019 读它判主动作是否齐全）。
 */
export interface ActionSheet {
  grammar: GrammarId;
  /** 对应口播（这一镜在讲什么） */
  line: string;
  /** 主体是谁 */
  subject: string;
  /** 准备动作：主动作之前的反向位移/蓄势（V-MOT-002 anticipation） */
  prepare: string;
  /** 主动作：这一镜唯一的主角动作 */
  main: string;
  /** 刹停/收势：落定方式（禁硬停，V-MOT-003 follow-through） */
  settle: string;
  /** 配角让位：非主语怎么退 */
  secondary: string;
  /** 相机路径（v3 词表内的值） */
  cameraPath: string;
  /** 声音落点：音效挂在哪个动作上 */
  soundCue: string;
  /** 环境母题：让画面「一直是活的」，与主动作作用在不同元素 */
  motif: string;
  /**
   * P8-T5：这一语法要求的必选原语（白名单内的 MV.*）。
   * scene-forge 校验场景 HTML 必须真的调用它们（error 级）——
   * 动作谱只有变成约束才不是废纸；requiredPrimitives 里必有 motifLoop（画面一直是活的）。
   */
  requiredPrimitives: string[];
}

/**
 * 动作要求 → 可接受的**等效原语组**（P12 阶段3）。
 *
 * 为什么需要（这是本轮最容易被忽略、也最伤的一处设计错误）：
 *
 * `REQUIRED_BY_GRAMMAR` 用「原语名单」表达「动作要求」，于是
 * 「y5 动态文字要求重音」被写成「必须调 MV.emphasis」，
 * 而它的专属模板 kinetic-type 实际用的是 `MV.slam`（同样是重音标点）——
 * 结果 y5 的专属模板**机械地不合格**，永远过不了 V-MOT-023。
 *
 * 根因：**同一意图可以用不同原语组合达成**。
 * 重音可以是 slam，也可以是 emphasis；错峰可以是 staggeredIn，也可以是 cards。
 * 用原语名单去卡画面，必然误伤。
 *
 * 所以这里把「动作要求」单独建模：一个要求 = 一组**任一命中即可**的原语。
 * 校验时按组判（组内任一命中即满足），不再按名单逐个判。
 */
export interface ActionRequirement {
  /** 动作要求的 id（用于错误信息与审计） */
  id: string;
  /** 人话描述这一要求（给错误信息与 LLM 看） */
  label: string;
  /** 可接受的等效原语（任一命中即满足） */
  anyOf: string[];
  /**
   * 骨架代表（P13 阶段1 · B1 单源化）：写进 `REQUIRED_BY_GRAMMAR` 与提示词的那个原语，
   * 缺省取 `anyOf[0]`。
   *
   * 为什么需要这个例外位：`anyOf` 的顺序表达的是「语义上的首选」，而骨架表达的是
   * 「每镜都必须真的调用」。两者在 y5 分歧——`slam` 是重音要求的语义首选，但它受
   * V-MOT-013「全片重音镜 ≤1/3」预算约束（16 镜只有 5 个配额），骨架若点 slam 会与
   * 预算闸死锁；所以 y5 的骨架必须是 `emphasis`（卡点跟随，不计入重音预算）。
   *
   * 历史：这两张表此前各自手写，于是 y3/y7 骨架点死 `maskReveal` 而语义表接受
   * `maskReveal|staggeredIn`，提示词口径 ≠ 校验口径（审计发现 B1）。现在骨架表
   * 从语义表派生，例外只能写在这里、有名字、可被测试枚举。
   */
  skeleton?: string;
}

/**
 * 语法 → 动作要求表。
 *
 * 与 REQUIRED_BY_GRAMMAR 一一对应，但表达的是「要什么动作」而不是「调哪个函数」。
 * 两张表并存：前者是给老代码与文档看的名单，后者是校验用的**语义判据**。
 */
export const REQUIREMENTS_BY_GRAMMAR: Record<string, ActionRequirement[]> = {
  // 主体入场 + 环境一直在动（画面不能死）
  y1_flat_explainer: [
    { id: 'enter', label: '主体入场', anyOf: ['MV.enter', 'MV.staggeredIn', 'MV.maskReveal'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 材料落下（错峰）+ 环境母题。高亮可选（很多 y2 镜只有一个待读对象）
  y2_collage: [
    { id: 'stagger', label: '材料错峰落下', anyOf: ['MV.staggeredIn', 'MV.cards', 'MV.counter'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 白板擦除揭示 + 环境母题
  y3_whiteboard: [
    { id: 'reveal', label: '擦除揭示', anyOf: ['MV.maskReveal', 'MV.staggeredIn'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 主体入场 + 表演微动 + 环境母题
  y4_story: [
    { id: 'enter', label: '主体入场', anyOf: ['MV.enter', 'MV.staggeredIn'] },
    { id: 'perform', label: '表演微动', anyOf: ['MV.performance', 'MV.idle'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 关键词重音（slam 或 emphasis 都算）+ 错峰 + 环境母题
  // 这一组是「等效组」价值的最好例子：kinetic-type 用 slam，不是 emphasis。
  //
  // skeleton 例外（B1 单源化后唯一一处，见 ActionRequirement.skeleton）：语义首选是 slam，
  // 但 slam 是**戏剧标点**，受 V-MOT-013「全片重音镜 ≤1/3」约束（16 镜只有 5 个配额，
  // 见 accent-budget.ts），骨架若点 slam 必然与预算闸死锁。卡点跟随（emphasis）才是每镜
  // 都该有的东西，且它不计入重音预算。
  y5_kinetic_type: [
    {
      id: 'accent',
      label: '关键词重音落下',
      anyOf: ['MV.slam', 'MV.emphasis', 'MV.punch'],
      skeleton: 'MV.emphasis',
    },
    { id: 'stagger', label: '辅助词错峰跟上', anyOf: ['MV.staggeredIn', 'MV.counter'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 拆开 → 部件逐个点亮 → 高亮 → 合拢 + 环境母题
  y6_mechanism: [
    { id: 'reveal', label: '外壳擦除揭示', anyOf: ['MV.maskReveal'] },
    { id: 'stagger', label: '部件逐个点亮', anyOf: ['MV.staggeredIn', 'MV.counter'] },
    { id: 'highlight', label: '关键部件高亮', anyOf: ['MV.highlight', 'MV.emphasis'] },
    { id: 'morph', label: '形变合拢', anyOf: ['MV.morphTo'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 关系线描出 + 环境母题
  y7_system_map: [
    { id: 'reveal', label: '关系线描出', anyOf: ['MV.maskReveal', 'MV.staggeredIn'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 形变接力 + 环境母题
  t1_3b1b: [
    { id: 'morph', label: '连续形变', anyOf: ['MV.morphTo'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 一屏一件事错峰 + 环境母题
  t2_keynote: [
    { id: 'stagger', label: '要素错峰就位', anyOf: ['MV.staggeredIn', 'MV.enter', 'MV.counter'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  // 数字生长 + 高亮 + 环境母题
  t3_finance: [
    { id: 'counter', label: '数字生长', anyOf: ['MV.counter'] },
    { id: 'highlight', label: '高亮扫过', anyOf: ['MV.highlight', 'MV.emphasis'] },
    { id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] },
  ],
  b_roll: [{ id: 'alive', label: '环境母题循环', anyOf: ['MV.motifLoop'] }],
};

/**
 * 判定一个场景 HTML 是否满足某语法的全部动作要求。
 *
 * @returns 未满足的要求（空数组 = 全部满足；**语法未注册时也为空**，见下方警告）
 *
 * ⚠️ 未注册语法返回空数组是历史遗留的静默行为（审计发现 A1）：新语法若漏写语义表，
 * 调用方拿到的「空数组」与「全部满足」不可区分——整条动作校验就这么蒸发，测试还全绿。
 * 调用方必须先问 `isRequirementsRegistered()` 再决定怎么解释这个空数组；
 * tests/catalog.test.ts 另有一层守护，把「每条语法都登记了语义表」钉死。
 */
export function unmetRequirements(
  grammarId: string,
  html: string,
): ActionRequirement[] {
  const reqs = REQUIREMENTS_BY_GRAMMAR[grammarId];
  if (!reqs) return [];
  return reqs.filter((r) => !r.anyOf.some((p) => html.includes(p)));
}

/**
 * 该语法的语义需求表是否已登记（P13 阶段1 · A1）。
 *
 * 为什么单独立一个函数而不是让 `unmetRequirements` 抛错：这个文件的读者有两类——
 * 校验器（要判「校验是否失效」）与提示词生成（要判「骨架从哪来」），
 * 让查询保持无副作用、把裁决留给调用方，才不会在提示词路径上意外抛错。
 */
export function isRequirementsRegistered(grammarId: string): boolean {
  const reqs = REQUIREMENTS_BY_GRAMMAR[grammarId];
  return Array.isArray(reqs) && reqs.length > 0;
}

/** 某语法的动作要求（给提示词与文档用） */
export function requirementsFor(grammarId: string): ActionRequirement[] {
  return REQUIREMENTS_BY_GRAMMAR[grammarId] ?? [];
}

/**
 * 语法 → 必选原语（P8-T5 约束表）**从语义表派生**（P13 阶段1 · B1 单源化）。
 *
 * 为什么不再手写：这两张表此前各自维护，于是漂移——y3/y7 骨架点死 `maskReveal`，
 * 语义表却接受 `maskReveal|staggeredIn`；提示词（`actionSheet.requiredPrimitives`）
 * 按骨架说「必须调 maskReveal」，校验器按语义组判「maskReveal 或 staggeredIn 都行」，
 * 两套口径对同一张画面给出不同结论（审计发现 B1）。
 *
 * 派生规则：每个动作要求取 `skeleton ?? anyOf[0]`。`motifLoop` 全语法必选
 * （阿杜/花叔共同铁律「画面一直是活的」= V-MOT-021），由语义表各语法的 `alive` 要求保证。
 *
 * 唯一的例外（y5 的 accent → emphasis）写在语义表的 `skeleton` 字段里，有名字可枚举；
 * tests/catalog.test.ts 断言「骨架表与语义表零漂移」，除了这个具名例外。
 */
export const REQUIRED_BY_GRAMMAR: Record<string, string[]> = Object.fromEntries(
  Object.entries(REQUIREMENTS_BY_GRAMMAR).map(([gid, reqs]) => [
    gid,
    reqs.map((r) => r.skeleton ?? r.anyOf[0]!),
  ]),
);

/**
 * 机位偏好落成词表值（b_roll 的 slow-drift 是别名 → drift）。
 * 死板清除 X3（2026-11-14）：cameraBias 补上 v3 新机位词（dolly/crane），让语法认领
 * 每类运镜——此前新词只被人工作业随手用，语法永远给老四类，全片机位分布贫瘠。
 */
export function normalizeCameraBias(bias: string): string {
  if (bias === 'slow-drift') return 'drift';
  return bias;
}

/**
 * 语法 → 收势措辞。与 REQUIRED_BY_GRAMMAR 一样是「新增语法必须同时登记」的表，
 * 缺项由 settleText() 显式告警（不再静默回退成「减速落定」）。
 */
export const SETTLE_BY_GRAMMAR: Record<string, string> = {
  y1_flat_explainer: '尺度推进落定在可读尺度，减速 power2.out',
  y2_collage: '材料落下后回弹 3%，再静止给读字留白',
  y3_whiteboard: '笔尖停住，等下一句再动',
  y4_story: '定格 + 挤压回弹（0.1s expo.out 后定住）',
  y5_kinetic_type: '砸入 0.94 → 1.0 回弹后完全静止，焦点唯一',
  y6_mechanism: '部件合拢回整体（morphTo 收束）后完全静止',
  y7_system_map: '拉远回望全图，停在可读的全貌上',
  t1_3b1b: '形变完成即停，结论留在画面上被读',
  t2_keynote: '名词/数字落定即静止，不叠滑入',
  t3_finance: '数据长完标一件事，镜头停住',
  b_roll: '慢漂自然收住',
};

/**
 * S4：`actionSheet.secondary` 的措辞池（配角让位）。
 *
 * 为什么不能只有一条（PLAN §17.4 S4）：此前 30 镜的 secondary 是同一个字符串，
 * 也就是「每镜配角都按同一种方式退」——动作谱号称逐镜施工图，这一栏却是常数。
 * 四条覆盖四种真实让位方式（原地压暗 / 反向让位 / 先静后随 / 分批退），
 * 都由 V-MOT-004（非主语透明度 ≤70%）约束，所以每条都必须带这个上限。
 * 取值按镜头 id 种子化：同一讲稿重跑结果一致，不同镜之间才拉开。
 */
export const SECONDARY_RECIPES: readonly string[] = [
  '非主语元素透明度 ≤70%、压后 180ms，且在主动作落点前不动',
  '配角反向让位：主体推进时背景层反向位移 ≤2%，透明度 ≤70%，压后 120ms',
  '配角先静后随：主动作开始即 hold（透明度 ≤70%），落点后再补 240ms 跟随',
  '配角分批退：远景层先淡到 ≤70% 并压后 300ms，近景层留到落点后 120ms 才退',
];

/**
 * 按种子从池里取一个（稳定：同 seed 同结果）。
 *
 * 复用 S2 的 `tieBreak`（FNV-1a）：同一套哈希、同一套复算口径，
 * 探针重放时不必再实现第二种随机。
 */
function pickBySeed(seed: string, pool: readonly string[]): string | undefined {
  if (pool.length === 0) return undefined;
  return pool[tieBreak(seed, '', 'pick') % pool.length];
}

/**
 * 由语法 + 镜头生成动作谱。
 * prepare/settle/secondary 的措辞按语法给具体值，不是模板套话——
 * 这三条正是「画面素」与「画面有戏」的差别所在。
 *
 * S4（PLAN §17.4）：secondary 与 motif 从「每镜同一个值」改成「按镜头种子在值域内取」。
 * 这两栏此前是常数（secondary 30 镜 1 种、motif 只有各语法的 motifs[0]），
 * 于是动作谱看着逐镜不同、实际只有 4 栏在变。
 */
export function actionSheet(
  shot: { id: string; narration: string; camera?: string; zoom?: string },
  grammar: GrammarSpec,
): ActionSheet {
  const beats = grammar.motionBeats;
  const bias = grammar.cameraBias[0] ?? 'static';
  const textLed = grammar.textShare >= 0.5;
  return {
    grammar: grammar.id,
    line: shot.narration,
    subject: textLed ? '画面主体是字（关键词/数字）' : '画面主体是一个具体物件',
    prepare: textLed ? '关键字先缩小到 1.2 倍外、留 120ms 蓄势' : '主体先反向位移 3%（60-100ms anticipation）',
    main: beats[Math.min(1, beats.length - 1)]!.replace(/^→\s*/, ''),
    settle: settleText(grammar.id),
    // S4：值域 = SECONDARY_RECIPES 全集（4 条），按镜头 id 种子取
    secondary: pickBySeed(`${shot.id}|secondary`, SECONDARY_RECIPES) ?? SECONDARY_RECIPES[0]!,
    cameraPath: shot.camera && shot.camera !== 'none' ? shot.camera : normalizeCameraBias(bias),
    soundCue: textLed ? 'hit 与砸入同帧' : 'whoosh 峰值落在动作启动帧',
    // S4：值域 = 该语法在语法表里声明的 motifs 全集（不再恒取 [0]）。
    // 取不到（语法没声明）才落 float——那是兜底，不是默认值。
    motif: pickBySeed(`${shot.id}|motif`, grammar.motifs) ?? grammar.motifs[0] ?? 'float',
    requiredPrimitives: requiredPrimitivesFor(grammar.id),
  };
}

/**
 * 缺省机位由该镜语法的机位偏好决定，不再一律 push-in（I-05「为了动而动」修复之一）。
 *
 * 旧兜底把漏填/none 一律落成 push-in：全片每镜都往里推，「静」这个合法语汇
 * 被机制性消灭——提示词自己写着「static 是合法选择」，兜底却从不产生它。
 * 现在按语法取 cameraBias[0]（b_roll→drift、y4→static、y2→pan…），
 * 机位语汇随语法分布，比全片一推更接近真实分镜。
 */
export function defaultCameraFor(grammarId: string | undefined): string {
  const g = grammarId ? GRAMMARS.find((x) => x.id === grammarId) : undefined;
  return normalizeCameraBias(g?.cameraBias[0] ?? 'static');
}

/**
 * 同语法相邻镜的机位变奏（死板清除 X1，2026-11-14）。
 *
 * 背景：storyboard 的 splitShots 用 `...shot` 展开 b 镜，机位原样继承——
 * 实测黄仁勋片 8 对拆分镜里 4 对机位完全相同（s01a/b 同 push-in、s04a/b 同
 * tilt-down…），观众看到的是「同一动作播两遍」。景别已由 nextZoomIn 变奏，
 * 机位却在照抄。这里在语法机位偏好里取一个与 prev 不同的值（确定性：按
 * bias 顺序取第一个不同的；全同则保持——不同语法镜间不该强行变奏）。
 *
 * P12 阶段2：新增 **V-MOT-014 前瞻**（连续 3 镜往里推）。
 * 此前这里只避开「与上一镜相同」，却不知道「上一镜和上上镜已经是推镜」——
 * 于是 y5 的偏好首选 `punch-in`（属推镜族）会在三连镜里连撞三次，
 * 整片在 compose 期被 V-MOT-014 判 error（实测 pipeline 测试红）。
 *
 * 修法：当已有连续 2 镜是推镜族时，本镜**不再选推镜**——
 * 不是报错（那会卡住出片），而是从偏好里退到第一个非推镜值。
 * V-MOT-014 是「不连三镜往里推」，所以第三镜必须让位。
 */
export function varyCameraFor(
  grammarId: string | undefined,
  prevCamera: string | undefined,
  opts: { pushRun?: number } = {},
): string {
  const g = grammarId ? GRAMMARS.find((x) => x.id === grammarId) : undefined;
  const bias = (g?.cameraBias ?? ['static']).map(normalizeCameraBias);
  const prev = prevCamera ?? '';
  const other = bias.find((c) => c !== prev);
  const pick = other ?? bias[0]!;
  // 已有两镜连续推镜 → 本镜让位（V-MOT-014 的前瞻）
  if ((opts.pushRun ?? 0) >= 2 && PUSH_CAMERA_WORDS.has(pick)) {
    const safe = bias.find((c) => !PUSH_CAMERA_WORDS.has(c));
    if (safe) return safe;
  }
  return pick;
}

/**
 * 推镜族词表（V-MOT-014 的「往里推」）。
 *
 * 唯一事实源在 `core/validators/scene.ts` 的 PUSH_CAMERAS（M3 合并）。
 * push-in 与 punch-in 都算「往里推」——punch-in 是短促急推，
 * 观众读到的仍是「画面在推进」。
 */
const PUSH_CAMERA_WORDS = new Set<string>(PUSH_CAMERAS);

/**
 * 新增语法时最容易漏的两处：REQUIRED_BY_GRAMMAR（骨架）与 settleByGrammar（收势）。
 * 以前它们用 `?? 默认值` 静默兜底——漏登记的新语法会得到「只有 motifLoop」的最松骨架，
 * 而且没有任何人知道，等于有语法没骨架。这里改成显式告警：缺登记照旧给默认值（不阻断
 * 出片），但一定在控制台留证，配合 tests/catalog.test.ts 的覆盖断言在 CI 阶段就红。
 */
const warnedGrammarGaps = new Set<string>();

function warnGrammarGap(kind: 'required' | 'settle', grammarId: string): void {
  const key = `${kind}:${grammarId}`;
  if (warnedGrammarGaps.has(key)) return;
  warnedGrammarGaps.add(key);
  console.warn(
    `[motion-grammar] 语法 ${grammarId} 未登记 ${kind === 'required' ? 'REQUIRED_BY_GRAMMAR（必选原语骨架）' : 'settleByGrammar（收势措辞）'}，` +
      `已按默认值继续——请补登记，否则这条语法等于没有${kind === 'required' ? '骨架约束' : '收势设计'}`,
  );
}

function requiredPrimitivesFor(grammarId: string): string[] {
  const hit = REQUIRED_BY_GRAMMAR[grammarId];
  if (hit) return hit;
  warnGrammarGap('required', grammarId);
  return ['MV.motifLoop'];
}

function settleText(grammarId: string): string {
  const hit = SETTLE_BY_GRAMMAR[grammarId];
  if (hit) return hit;
  warnGrammarGap('settle', grammarId);
  return '减速落定';
}

/* ------------------------------------------------------------------ */
/* 混剪审计（花叔硬 lint 的确定性实现）                                  */
/* ------------------------------------------------------------------ */

export interface MotionShotFact {
  shotId: string;
  durationMs: number;
  /** 运镜词（已归一化） */
  camera: string;
  /** 画面是否以文字为主 */
  textLed: boolean;
  /** 该镜用过哪些重音原语（MV.slam/punch/whip） */
  accents: string[];
  /** 该镜是否有主动作（动作谱 main 非空，或有任一 MV.* 动效原语） */
  hasMainAction: boolean;
  /** 构图 key（景别 + 侧位）：相邻镜相同即「没换构图」 */
  compositionKey: string;
  /** 语法 id（未落成时为空） */
  grammar?: string;
  /**
   * S3：该镜最终画成的场景模板（sceneForm id，如 `kinetic-type`）。
   *
   * 为什么必须单独带一个字段：`grammar` 是「怎么动」，`template` 是「画成什么样」，
   * 两者不是一一对应（y5 与 t2 都承载 kinetic-type）。V-MOT-026 判的是**画面重复**，
   * 只能看 template——拿 grammar 反推会把「两张一模一样的图、两种不同动效」判成有差异。
   *
   * 可选：老项目 / canvas 程序镜 / 测试构造的 fact 没有这个字段，
   * 缺失时 V-MOT-026 整条跳过（不因缺信息而误报）。
   */
  template?: string;
  /**
   * P8-T3：该镜 motifLoop 调用的母题种类（去重后的 kind 集）。
   * V-MOT-022 用它判「画面一直是活的」有没有真的发生——
   * 有调用但 amp 低到看不见，等于没有。
   */
  motifKinds?: string[];
  /**
   * P8-T3：该镜 motifLoop 的最小可见位移折算（px）。
   * float/drift 按位移算，pulse/breathe 等按缩放折算（amp/8 × 400px 基准）。
   * 低于 3px 视为「肉眼不可见」。
   */
  minMotifMotionPx?: number;
  /**
   * T3a 一镜到底：切入本镜的转场 kind = 'continuity' 时，本镜与上一镜是
   * 同一连续长镜的节拍段——「同语法连用」「相邻同构图」判据对它豁免
   * （一镜之内当然同构图同语法，那是连续性不是节拍器）。
   */
  continuity?: boolean;
  /**
   * A5 调度表：机位动机（follow/reveal/hold/emotion/setup）。
   * 缺省 = 该镜没有做机位决策，motion-audit 记入 intent 覆盖率。
   */
  intent?: string;
  /** A5 调度表：五轨动/静决策原文（用于「多轨齐动」统计） */
  staging?: {
    camera: { motion: string; what: string; why: string; intent: string };
    subject?: { motion: string; what: string; why: string };
    supporting?: { motion: string; what: string; why: string };
    environment?: { motion: string; what: string; why: string };
    subtitle?: { motion: string; what: string; why: string };
  };
}

/**
 * V-MOT-022 母题可见度阈值（P8-T3）。
 * 出处是渲染实测：float amp=0.32 → ±1.9px，720p 下等同静止，静止帧 88-93%。
 * 「调用了 motifLoop」不等于「画面活着」——动至少 3px 才算活。
 */
export const MOTIF_MIN_MOTION_PX = 3;

/**
 * V-MOT-026 同片版式差异度阈值（S3）。
 *
 * 为什么需要这条门：V-MOT-019 判的是**语法**多样性（怎么动），V-MOT-020 判的是
 * **相邻**构图变化。两者都看不见「整片 30 镜只画了 4 张图」——
 * S2 把语法 distinct 从 3 拉到 7 之后，模板 distinct 仍是 4（样片实测），
 * 也就是说「动效换着花样演同一批画面」，观众看到的重复并没有减少。
 *
 * 判据拆两维，都只 warn（创作质量域，不阻断出片）：
 *   ① **版式集中度**：distinct 模板 / 带模板镜数 < MIN_COVERAGE，或头部模板占比 > MAX_TOP_SHARE；
 *   ② **换语法没换画面**：相邻两镜模板相同、语法却不同（= 动了动效没动版式），
 *      次数 > ADJ_SAME_FORM_SHARE × (镜数-1)。
 *
 * 为什么不用「任两镜两两比较」：30 镜是 435 对，报出来是 435 个数字，
 * 作者无从下手。两个可执行的数（覆盖度、相邻同形态数）才对应两个可执行的动作
 * （加模板 / 换镜的版式），符合「门禁要给动作，不给分数」。
 */
export const MOT_FORM_MIN_COVERAGE = 0.25;
export const MOT_FORM_MAX_TOP_SHARE = 0.4;
export const MOT_ADJ_SAME_FORM_SHARE = 0.25;

export interface MotionIssue {
  rule: string;
  level: 'error' | 'warn';
  message: string;
}

const PUSH_SET = PUSH_CAMERA_WORDS;

/**
 * 混剪审计：把两家「哪些做法被判过坏片」的判据落成能数的比例。
 *
 * | 规则 | 判据 | 出处 |
 * |---|---|---|
 * | V-MOT-013 | 重音镜（用了 slam/punch/whip）≤ 镜头数 1/3 | 花叔 lint ⑯ |
 * | V-MOT-014 | 不连三镜往里推 | 花叔 lint ⑮ |
 * | V-MOT-015 | 推近次数/分钟 ≤ 8 | 花叔 film_gate 黄灯线 |
 * | V-MOT-016 | 文字主导镜 ≤ 30% | 花叔 SKILL.md 轨道档第 1 条 |
 * | V-MOT-017 | 单镜 2–6s（0-5 档位） | 花叔「一镜 2–6 秒」 |
 * | V-MOT-018 | 开头 3 秒是具体小场景 | 花叔「开头 3 秒不是标题」 |
 * | V-MOT-019 | 每镜 ≥1 主动作；同语法不连 ≥3 | 阿杜 motion-quality |
 * | V-MOT-020 | 相邻两镜换构图 | 花叔「相邻两镜换构图，不换画风」 |
 * | V-MOT-022 | 母题循环可见（动 ≥3px）且 ≥1 种 | P8：渲染实测 amp 0.3 = 静止 |
 */
export function auditMotionMix(shots: MotionShotFact[], totalMs: number): MotionIssue[] {
  const issues: MotionIssue[] = [];
  const total = shots.length;
  if (total === 0) return issues;

  // V-MOT-013 重音预算
  // 判据是「这一镜是否有一次重音标点」，不是「用了哪个模板」——
  // 一个模板可能在部分镜里只用入场+母题（无标点），那就没有抢重音资源。
  // 所以预算按场景实际调用的原语数（composer 已从 HTML 里数出 accents）。
  const accentShots = shots.filter((s) => s.accents.length > 0);
  if (total >= 4 && accentShots.length / total > 1 / 3) {
    issues.push({
      rule: 'V-MOT-013',
      level: 'error',
      message: `重音镜 ${accentShots.length}/${total} = ${Math.round((accentShots.length / total) * 100)}% > 33%（全篇都加粗等于没有重点）：${accentShots.slice(0, 5).map((s) => s.shotId).join('/')}`,
    });
  }
  // V-MOT-014 不连三镜往里推
  let run = 0;
  for (let i = 0; i < shots.length; i += 1) {
    const push = PUSH_SET.has(shots[i]!.camera);
    run = push ? run + 1 : 0;
    if (run >= 3) {
      issues.push({
        rule: 'V-MOT-014',
        level: 'error',
        message: `连续 ${run} 镜往里推（${shots.slice(i - run + 1, i + 1).map((s) => s.shotId).join('→')}）：推进去了要找机会拉出来或横移开`,
      });
      break;
    }
  }

  // V-MOT-015 推近频率
  const minutes = Math.max(totalMs, 1) / 60000;
  const pushCount = shots.filter((s) => PUSH_SET.has(s.camera)).length;
  if (minutes >= 0.2 && pushCount / minutes > 8) {
    issues.push({
      rule: 'V-MOT-015',
      level: 'warn',
      message: `推近 ${(pushCount / minutes).toFixed(1)} 次/分钟 > 8（全片一推一推的 zoom in 感）`,
    });
  }

  // V-MOT-016 文字主导占比
  const textShots = shots.filter((s) => s.textLed).length;
  if (textShots / total > 0.3) {
    issues.push({
      rule: 'V-MOT-016',
      level: 'warn',
      message: `文字主导镜 ${textShots}/${total} = ${Math.round((textShots / total) * 100)}% > 30%（信息是结构，但整片都靠字就是 PPT）`,
    });
  }

  // V-MOT-017 单镜时长
  const short = shots.filter((s) => s.durationMs < 1800);
  const long = shots.filter((s) => s.durationMs > 6500);
  if (short.length > 0) {
    issues.push({
      rule: 'V-MOT-017',
      level: 'warn',
      message: `过短镜头 ${short.length}（${short.slice(0, 4).map((s) => `${s.shotId}:${(s.durationMs / 1000).toFixed(1)}s`).join(' ')}）< 1.8s`,
    });
  }
  if (long.length > 0) {
    issues.push({
      rule: 'V-MOT-017',
      level: 'warn',
      message: `过长镜头 ${long.length}（${long.slice(0, 4).map((s) => `${s.shotId}:${(s.durationMs / 1000).toFixed(1)}s`).join(' ')}）> 6.5s`,
    });
  }

  // V-MOT-019 主动作齐全 + 语法多样性下限（I-05 新增后半）
  const noAction = shots.filter((s) => !s.hasMainAction);
  if (noAction.length > 0) {
    issues.push({
      rule: 'V-MOT-019',
      level: 'warn',
      message: `${noAction.length} 镜无主动作（${noAction.slice(0, 5).map((s) => s.shotId).join('/')}）：只有标题和一张不变的卡片不构成动画讲解`,
    });
  }
  // 语法多样性下限：语法只有一种（兜底 b_roll 除外）时，动作家族单一，
  // 观众 30 秒就能预测下一镜——「效果不丰富」的直接原因之一。
  // 阈值 0.55 取自「短频快片型至少两条语法交替」的经验线；长纪录片型靠 V-MOT-017 记账。
  const withGrammar = shots.filter((s) => s.grammar) as Array<MotionShotFact & { grammar: string }>;
  if (withGrammar.length >= 4) {
    const counts = new Map<string, number>();
    for (const s of withGrammar) counts.set(s.grammar, (counts.get(s.grammar) ?? 0) + 1);
    const top = [...counts.entries()].sort((a, b) => b[1] - a[1])[0]!;
    const share = top[1] / withGrammar.length;
    if (counts.size === 1 && top[0] !== 'b_roll') {
      issues.push({
        rule: 'V-MOT-019',
        level: 'warn',
        message: `全片只有一种语法 ${top[0]}（${withGrammar.length} 镜）：动作家族单一，观众很快能预测下一镜`,
      });
    } else if (share > 0.55) {
      issues.push({
        rule: 'V-MOT-019',
        level: 'warn',
        message: `语法 ${top[0]} 占 ${top[1]}/${withGrammar.length} = ${Math.round(share * 100)}% > 55%（一条语法讲全片，节拍器感）`,
      });
    }
  }
  let gRun = 1;
  for (let i = 1; i < shots.length; i += 1) {
    // T3a：continuity 切入的镜不累计「同语法连用」——一镜之内的节拍段本来就该同家族
    const isContinuity = shots[i]!.continuity === true;
    const same = !isContinuity && shots[i]!.grammar && shots[i]!.grammar === shots[i - 1]!.grammar;
    gRun = same ? gRun + 1 : 1;
    if (gRun >= 3) {
      issues.push({
        rule: 'V-MOT-019',
        level: 'warn',
        message: `语法 ${shots[i]!.grammar} 连续 ${gRun} 镜（同一种动作家族连用，观众感觉到节拍器）`,
      });
      break;
    }
  }

  // V-MOT-020 相邻换构图（T3a：continuity 节拍段豁免——同一连续长镜内当然不换构图）
  const sameComp: string[] = [];
  for (let i = 1; i < shots.length; i += 1) {
    if (shots[i]!.continuity === true) continue;
    if (shots[i]!.compositionKey && shots[i]!.compositionKey === shots[i - 1]!.compositionKey) {
      sameComp.push(`${shots[i - 1]!.shotId}→${shots[i]!.shotId}`);
    }
  }
  if (sameComp.length > Math.max(1, Math.floor(total * 0.4))) {
    issues.push({
      rule: 'V-MOT-020',
      level: 'warn',
      message: `${sameComp.length}/${total - 1} 处相邻镜构图未变（${sameComp.slice(0, 4).join(', ')}）：换构图不换画风`,
    });
  }

  // V-MOT-022 母题可见度（P8-T3）：「调用了 motifLoop」≠「画面活着」。
  // 判据：每镜至少 1 种母题，且最小可见位移 ≥ 3px（float amp=0.32 的 ±1.9px 是反例）。
  // b_roll 语法镜豁免种类要求（氛围镜允许单一母题），但可见性不豁免。
  const invisible = shots.filter(
    (s) => s.minMotifMotionPx !== undefined && s.minMotifMotionPx < MOTIF_MIN_MOTION_PX,
  );
  if (invisible.length > 0) {
    issues.push({
      rule: 'V-MOT-022',
      level: 'warn',
      message: `${invisible.length} 镜母题动幅不可见（${invisible.slice(0, 5).map((s) => `${s.shotId}:${s.minMotifMotionPx?.toFixed(1)}px`).join(' ')}）< ${MOTIF_MIN_MOTION_PX}px：动 1-2px 等于没动，调高 amp`,
    });
  }
  const noMotif = shots.filter(
    (s) => s.minMotifMotionPx === undefined || (s.motifKinds?.length ?? 0) < 1,
  );
  if (noMotif.length > Math.max(1, Math.floor(total * 0.3))) {
    issues.push({
      rule: 'V-MOT-022',
      level: 'warn',
      message: `${noMotif.length}/${total} 镜无母题循环：入场结束后画面全静止（阿杜/花叔铁律「画一直是活的」）`,
    });
  }

  // V-MOT-026 同片版式差异度（S3）
  //
  // 与 V-MOT-019/020 的分工：019 数「语法」、020 数「相邻构图」，
  // 026 数「整片到底画了几张不同的图」。样片实测：语法 distinct=7 而模板 distinct=4，
  // 前两条全绿、观众看到的重复一点没少——这就是需要 026 的空档。
  // 只在**有 template 信息**的镜上判（老项目 / canvas 程序镜没有该字段，整条跳过）。
  const withForm = shots.filter((s) => typeof s.template === 'string' && s.template !== '') as Array<
    MotionShotFact & { template: string }
  >;
  if (withForm.length >= 4) {
    const formCounts = new Map<string, number>();
    for (const s of withForm) formCounts.set(s.template, (formCounts.get(s.template) ?? 0) + 1);
    const coverage = formCounts.size / withForm.length;
    const topForm = [...formCounts.entries()].sort((a, b) => b[1] - a[1])[0]!;
    const topShare = topForm[1] / withForm.length;
    if (coverage < MOT_FORM_MIN_COVERAGE || topShare > MOT_FORM_MAX_TOP_SHARE) {
      // 只报**真正触发**的那一条：40% 恰好等于阈值时不能写成「40% > 40%」，
      // 否则告警正文会自称一个没成立的判据，作者按它改会白改。
      const reasons: string[] = [];
      if (coverage < MOT_FORM_MIN_COVERAGE) {
        reasons.push(`覆盖度 ${(coverage * 100).toFixed(0)}% < ${Math.round(MOT_FORM_MIN_COVERAGE * 100)}%`);
      }
      if (topShare > MOT_FORM_MAX_TOP_SHARE) {
        reasons.push(
          `「${topForm[0]}」独占 ${topForm[1]} 镜 = ${Math.round(topShare * 100)}% > ${Math.round(MOT_FORM_MAX_TOP_SHARE * 100)}%`,
        );
      }
      issues.push({
        rule: 'V-MOT-026',
        level: 'warn',
        message:
          `同片版式差异度不足：${withForm.length} 镜只用了 ${formCounts.size} 种画面形态（${reasons.join('，')}）：` +
          `语法换着花样演同一批画面——给配方补承载模板，或把重复镜改到别的版式`,
      });
    }
    // 换语法没换画面：相邻两镜语法不同、模板却相同。
    // 这是「看起来动了，其实没换景」的最直接证据——比全片覆盖率更接近观众的感受。
    const sameFormAdj: string[] = [];
    for (let i = 1; i < shots.length; i += 1) {
      const cur = shots[i]!;
      const prev = shots[i - 1]!;
      if (cur.continuity === true) continue;
      if (!cur.template || !prev.template) continue;
      if (cur.template === prev.template && cur.grammar && prev.grammar && cur.grammar !== prev.grammar) {
        sameFormAdj.push(`${prev.shotId}→${cur.shotId}(${cur.template})`);
      }
    }
    const adjLimit = Math.floor((shots.length - 1) * MOT_ADJ_SAME_FORM_SHARE);
    if (sameFormAdj.length > adjLimit) {
      issues.push({
        rule: 'V-MOT-026',
        level: 'warn',
        message:
          `${sameFormAdj.length}/${shots.length - 1} 处相邻镜换了语法但画面形态没变` +
          `（> ${Math.round(MOT_ADJ_SAME_FORM_SHARE * 100)}%：${sameFormAdj.slice(0, 4).join(', ')}）：` +
          `动效不同、版式相同，观众感到的是「同一张图反复动」`,
      });
    }
  }

  return issues;
}

/** 开头 3 秒判据（V-MOT-018）：第一镜必须是具体小场景，不是纯标题卡 */
export function auditOpening(shots: MotionShotFact[]): MotionIssue[] {
  const first = shots[0];
  if (!first) return [];
  if (!first.hasMainAction || first.textLed) {
    return [
      {
        rule: 'V-MOT-018',
        level: 'warn',
        message: `开头镜头 ${first.shotId} 是${first.textLed ? '标题卡' : '无动作画面'}：开头 3 秒要是一个具体的小场景（一双手/一个物在做和题目有关的事）`,
      },
    ];
  }
  return [];
}
