import { normalizeCameraToken, type Project, type Timeline } from '../schema.js';
import { SYNC_TOLERANCE_MS } from '../constants.js';
import { err, warn, type Issue } from './types.js';

export function validateTimelineSync(shots: Project['shots'], timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  let acc = 0;
  timeline.shots.forEach((t, i) => {
    if (Math.abs(t.startMs - acc) > SYNC_TOLERANCE_MS) {
      issues.push(
        err(
          'V-CMP-001',
          `第 ${i + 1} 镜 startMs=${t.startMs} 与前序时长累加 ${acc} 偏差超 ${SYNC_TOLERANCE_MS}ms`,
        ),
      );
    }
    const shot = shots.find((s) => s.id === t.shotId);
    if (shot?.voice && Math.abs(t.durationMs - shot.voice.durationMs) > SYNC_TOLERANCE_MS) {
      issues.push(
        err(
          'V-CMP-001',
          `镜头 ${t.shotId} 时长 ${t.durationMs} ≠ 旁白实测 ${shot.voice.durationMs}`,
        ),
      );
    }
    acc += t.durationMs;
  });
  return issues;
}

// V-RHY-002 心理眨眼铁律（修订）：禁止"按字数均分"的无动机切镜。
// 句中切必须给出理由——句读停顿 / 切点动机 / 景别或色温变化 / 重音词落点，四者任一即可。
export function validateCutPoints(shots: Project['shots'], timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  for (let i = 1; i < timeline.shots.length; i += 1) {
    const prev = timeline.shots[i - 1];
    const cur = timeline.shots[i];
    if (!prev || !cur) continue;
    const prevShot = shots.find((s) => s.id === prev.shotId);
    const curShot = shots.find((s) => s.id === cur.shotId);
    if (!prevShot) continue;
    if (/[，。！？；.!?;]$/.test(prevShot.narration.trim())) continue;
    const hasMotivation = Boolean(cur.motivation);
    const zoomChange = prevShot.zoom !== (curShot?.zoom ?? prevShot.zoom);
    const tempChange = prevShot.colorTemp !== curShot?.colorTemp;
    const emphasisCut = (curShot?.visual.params['emphasisLanding'] as boolean) === true;
    if (!hasMotivation && !zoomChange && !tempChange && !emphasisCut) {
      issues.push(
        err('V-RHY-002', `剪切点 ${prev.shotId}→${cur.shotId} 落在句中且无切点动机（按字数均分切镜）`),
      );
    }
  }
  return issues;
}

// V-RHY-010 全片运动配比（修订）：静止是合法选择，但不能成为默认。
// 专业依据：静止构图 + 镜内表演是成熟的镜头语言（Bordwell《电影艺术》；
// 小津、北野武、死板喜剧），"幻灯片"的问题是**画面里什么都不动**，而不是没有外层机位。
// 因此不再逐镜告警，只统计两件事：静止占比过高（>60%）、全片运动式 <2 种（切点必然机械）。
export function validateIntraShotMotion(
  timeline: Timeline,
  opts: { maxStaticRatio?: number } = {},
): Issue[] {
  const issues: Issue[] = [];
  const total = timeline.shots.length;
  if (total === 0) return issues;
  const maxRatio = opts.maxStaticRatio ?? 0.6;
  const staticIds: string[] = [];
  const moves = new Set<string>();
  for (const t of timeline.shots) {
    const move = normalizeCameraToken(t.camera) ?? 'static';
    if (move === 'static') staticIds.push(t.shotId);
    else moves.add(move);
  }
  if (staticIds.length / total > maxRatio) {
    issues.push(
      warn(
        'V-RHY-010',
        `静止镜 ${staticIds.length}/${total} 超过 ${Math.round(maxRatio * 100)}%（${staticIds.slice(0, 4).join('/')}…）：静止是选择，不该是默认`,
      ),
    );
  }
  if (total >= 6 && moves.size < 2) {
    issues.push(
      warn('V-RHY-010', `全片机位运动单一（仅 ${[...moves].join('/') || '全静止'}），切点必然机械`),
    );
  }
  return issues;
}

// V-RHY-011 切点动机：镜间切必须声明动机（match-cut/action/eye-line/emotion/beat/zoom-jump）；
// 转场词只说明「怎么接」，不说明「为什么切」，因此不计入动机；缺失聚合成一条 warn 防刷屏
export function validateCutMotivation(timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  const kinds = new Set<string>();
  const missing: string[] = [];
  for (let i = 1; i < timeline.shots.length; i += 1) {
    const cur = timeline.shots[i]!;
    if (!cur.motivation) {
      missing.push(cur.shotId);
      continue;
    }
    kinds.add(cur.motivation);
  }
  if (missing.length > 0) {
    const head = missing.slice(0, 4).join('/');
    const more = missing.length > 4 ? ` 等 ${missing.length} 处` : '';
    const total = Math.max(1, timeline.shots.length - 1);
    const pct = Math.round((missing.length / total) * 100);
    issues.push(
      warn('V-RHY-011', `剪切点未声明动机 ${missing.length}/${total}（${pct}%）：${head}${more}`),
    );
  }
  if (timeline.shots.length >= 6 && kinds.size < 2) {
    issues.push(warn('V-RHY-011', `全片切点动机单一（${[...kinds].join('/') || '无'}）`));
  }
  return issues;
}

/**
 * V-RHY-013 场内/场间转场双规则（P13 表达层，提案表3）：
 *   规则1 场内切点（sceneScope=intra）只许「接」的动机 —— action/eye-line/beat/match-cut/oneshot
 *         （V-RHY-011 动作词表的场内子集 + 一镜到底）。emotion/zoom-jump 的裁决落地是溶解/甩镜
 *         类操作（同根因，见规则2），故只许在场间使用；
 *   规则2 溶解/遮挡类转场词（dissolve/crossfade/wipe/slide/page-turn/fade-black）只许场间 ——
 *         场内是同一物理空间，观众刚建立的连续性不许被模糊掉（动作接/视线接必须干净利落）。
 * 只读 timeline 派生字段（sceneScope 由 computeTimeline 单点派生：scenes[] 编组优先，segmentId 回退），
 * 不依赖项目结构 —— 校验器保持纯函数、core 不反向依赖 domain。
 * 现状：场内双违规均 warn（统计层永不拦单镜），试点验证后再升 error。
 */
const DISSOLVE_LIKE = new Set(['dissolve', 'crossfade', 'wipe', 'slide', 'page-turn', 'fade-black']);
/** 场内允许的切点动机（V-RHY-011 动作词表的场内子集 + 一镜到底） */
const INTRA_MOTIVATIONS = new Set(['action', 'eye-line', 'beat', 'match-cut', 'oneshot']);
export function validateSceneTransition(timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  const intraMotive: string[] = [];
  const intraDissolve: string[] = [];
  for (let i = 1; i < timeline.shots.length; i += 1) {
    const cur = timeline.shots[i]!;
    const prev = timeline.shots[i - 1]!;
    if ((cur.sceneScope ?? 'inter') !== 'intra') continue;
    const cut = `${prev.shotId}→${cur.shotId}`;
    // 规则1：动机必须落在场内允许集（V-RHY-011 子集）
    const m = cur.motivation ?? '';
    if (m && !INTRA_MOTIVATIONS.has(m)) intraMotive.push(`${cut}（${m}）`);
    // 规则2：声明/裁决出的有效转场不得是溶解/遮挡类（dissolve 别名在声明层已归一）
    const kind = DISSOLVE_LIKE.has((cur.transition ?? '').trim().toLowerCase())
      ? (cur.transition ?? '').trim().toLowerCase()
      : null;
    if (kind) intraDissolve.push(`${cut}（${kind}）`);
  }
  if (intraMotive.length > 0) {
    issues.push(
      warn(
        'V-RHY-013',
        `场内切点动机越集 ${intraMotive.length} 处（${intraMotive.slice(0, 3).join(' ')}${intraMotive.length > 3 ? ' 等' : ''}）——场内只许 action/eye-line/beat/match-cut/oneshot 接`,
      ),
    );
  }
  if (intraDissolve.length > 0) {
    issues.push(
      warn(
        'V-RHY-013',
        `场内使用溶解/遮挡类转场 ${intraDissolve.length} 处（${intraDissolve.slice(0, 3).join(' ')}${intraDissolve.length > 3 ? ' 等' : ''}）——溶解只许场间，场内请改 hard-cut/smash-cut/whip-pan`,
      ),
    );
  }
  return issues;
}

/**
 * V-RHY-003 密度校验（I-05 重写）：告警指向真正的因，而不是 compose 无权修改的量。
 *
 * 旧判据：durationMs 偏离风格包档位 [minMs, maxMs] 就 warn。但镜长=配音实测时长
 * （V-CMP-001 钉死，compose 期不可改）——16 镜全偏档时 warn 刷了 16 条，
 * 没有一条可执行：要么改旁白、要么改配音，档位本身帮不上忙。
 *
 * 新判据：按语速评估。中文口播舒适区 ≈ 3.5-5.5 字/秒（Broadcast Council 经验值）：
 * - > 5.5 字/秒：旁白塞太满，观众读不完画面 → 建议删句或拆镜（**这是生硬感的真正来源**：
 *   每镜都在赶词，动效再好也只是「快速的模板」）；
 * - 档位偏移仍记，但降为聚合一条（数量+极值），并注明「镜长随配音实测」，
 *   不再逐镜刷屏——它是风格表态的记账，不是每镜的过错。
 */
export function validateDensity(
  timeline: Timeline,
  minMs: number,
  maxMs: number,
  shots?: Project['shots'],
): Issue[] {
  const issues: Issue[] = [];
  // 语速过载（唯一可执行的逐镜告警）
  if (shots) {
    const rushed: string[] = [];
    for (const t of timeline.shots) {
      const shot = shots.find((s) => s.id === t.shotId);
      const chars = shot?.narration.replace(/\s/g, '').length ?? 0;
      const cps = chars / (t.durationMs / 1000);
      if (cps > 5.5) rushed.push(`${t.shotId}:${cps.toFixed(1)}字/s`);
    }
    if (rushed.length > 0) {
      issues.push(
        warn(
          'V-RHY-003',
          `${rushed.length} 镜旁白超语速（>5.5 字/秒：${rushed.slice(0, 4).join(' ')}）——删句或拆镜，镜长随配音实测不由 compose 改`,
        ),
      );
    }
  }
  // 档位偏移：聚合记账（风格表态，不是逐镜过错）
  //
  // S2 重写（原逻辑见 git 历史）：原判据是 `off.length > 2 ? 聚合一条 : 逐镜 warn`，
  // 于是**偏离越多，信号越弱**——13 镜 >6.5s（上限 5600）时整片只留一行 log，
  // 而只偏 1 镜时反而逐个点名。这与「让作者看见问题」的目的正好相反。
  //
  // 新判据分三层，按可执行性排序：
  //   ① 系统性偏档（过半镜、且全在同一侧）→ 一条结论式 warn：这是**风格包档位
  //      与内容密度对不上**，不是剪辑过错。给出中位数与倍数，并点名两个真正可做的动作。
  //      （为什么不判 error：镜长=配音实测时长，compose 期无权改；判 error 只会
  //      拦住出片，属于降级安全边界，不做。）
  //   ② 极端离群单镜（> 上限 2 倍或 < 下限一半）→ 逐镜点名，不因数量多而被折叠。
  //   ③ 其余零散偏档 → 保持原口径（>2 镜聚合一条，否则逐镜）。
  const total = timeline.shots.length;
  const isBelow = (ms: number): boolean => ms < minMs - 300;
  const isAbove = (ms: number): boolean => ms > maxMs + 1500;
  const off = timeline.shots.filter((t) => isBelow(t.durationMs) || isAbove(t.durationMs));
  if (off.length === 0) return issues;

  const sorted = timeline.shots.map((t) => t.durationMs).sort((a, b) => a - b);
  const medianMs = sorted[Math.floor((sorted.length - 1) / 2)] ?? 0;
  const sameSide = off.every((t) => isAbove(t.durationMs)) || off.every((t) => isBelow(t.durationMs));
  const share = off.length / total;
  if (sameSide && share > 0.5) {
    const above = off.every((t) => isAbove(t.durationMs));
    const maxChars = Math.floor(((above ? maxMs : minMs) * 5.5) / 1000);
    issues.push(
      warn(
        'V-RHY-003',
        `系统性偏档 ${off.length}/${total} 镜（${Math.round(share * 100)}%）全部${above ? '长于' : '短于'}档位 [${minMs},${maxMs}]：中位 ${(medianMs / 1000).toFixed(1)}s、最长 ${(sorted.at(-1)! / 1000).toFixed(1)}s` +
          `（上限的 ${(sorted.at(-1)! / maxMs).toFixed(1)} 倍）——这不是剪辑过错：镜长=配音实测，compose 无权改。` +
          `可做的两件事：① 删句/拆镜，把每镜旁白压到 ≈${maxChars} 字以内；② 换一份档位与内容密度匹配的风格包`,
      ),
    );
  }
  const extremes = off.filter(
    (t) => t.durationMs > maxMs * 2 || t.durationMs < Math.max(200, minMs * 0.5),
  );
  for (const t of extremes) {
    issues.push(
      warn(
        'V-RHY-003',
        `镜头 ${t.shotId} 时长 ${(t.durationMs / 1000).toFixed(1)}s 极端偏离档位 [${minMs},${maxMs}]（超上限 2 倍或不足下限一半）——单独点名：这一镜的旁白长度或停顿需要处理`,
      ),
    );
  }
  const rest = off.filter((t) => !extremes.includes(t));
  if (rest.length > 2) {
    issues.push(
      warn(
        'V-RHY-003',
        `档位 [${minMs},${maxMs}] 偏移 ${rest.length}/${timeline.shots.length} 镜（${rest[0]!.shotId}:${(rest[0]!.durationMs / 1000).toFixed(1)}s…）——镜长随配音实测，整片偏档是节奏风格表态，非逐镜过错`,
      ),
    );
  } else {
    for (const t of rest) {
      issues.push(
        warn('V-RHY-003', `镜头 ${t.shotId} 时长 ${(t.durationMs / 1000).toFixed(1)}s 偏离档位区间 [${minMs}, ${maxMs}]`),
      );
    }
  }
  return issues;
}

export function validateBreath(timeline: Timeline, every: number): Issue[] {
  const issues: Issue[] = [];
  if (timeline.shots.length >= every) {
    issues.push(warn('V-RHY-005', `共 ${timeline.shots.length} 镜，需检查呼吸镜间隔 ≤${every}`));
  }
  return issues;
}

export function validateContinuity(shots: Project['shots']): Issue[] {
  const issues: Issue[] = [];
  const byScene = new Map<string, Project['shots']>();
  for (const s of shots) {
    const scene = String(s.visual.params['scene'] ?? s.id);
    byScene.set(scene, [...(byScene.get(scene) ?? []), s]);
  }
  for (const [scene, list] of byScene) {
    if (list.length < 2) continue;
    const dirs = new Set(list.map((s) => String(s.visual.params['side'] ?? 'center')));
    if (dirs.size > 1 && !list.every((s) => s.gag)) {
      issues.push(
        err('V-CON-001', `场景「${scene}」跨镜主体方位不一致（轴线违规且未声明 gag）`),
      );
    }
  }
  return issues;
}

export function validateSfxLanding(timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  const cutSet = new Set(timeline.shots.map((t) => t.startMs));
  for (const sfx of timeline.sfx) {
    const near = [...cutSet].some((c) => Math.abs(c - sfx.atMs) <= SYNC_TOLERANCE_MS);
    if (!near) {
      issues.push(err('V-CMP-005', `音效 ${sfx.file} 落点 ${sfx.atMs} 未对齐任何剪切点`));
    }
  }
  return issues;
}

// V-RHY-001 剪切点候选集审计：每个剪切点必须落在 {句读停顿, 重音词, 景别变化点, 色温变化点}
export function validateCutCandidates(shots: Project['shots'], timeline: Timeline): Issue[] {
  const issues: Issue[] = [];
  for (let i = 1; i < timeline.shots.length; i += 1) {
    const prev = timeline.shots[i - 1]!;
    const cur = timeline.shots[i]!;
    const prevShot = shots.find((s) => s.id === prev.shotId);
    const curShot = shots.find((s) => s.id === cur.shotId);
    if (!prevShot || !curShot) continue;
    const atSentenceEnd = /[，。！？；.!?;]$/.test(prevShot.narration.trim());
    const atZoomChange = prevShot.zoom !== curShot.zoom;
    const atTempChange = prevShot.colorTemp !== undefined && prevShot.colorTemp !== curShot.colorTemp;
    const atEmphasis = (curShot.visual.params['emphasisLanding'] as boolean) === true;
    // 声明了切点动机（动作/视线/情绪/节拍/match-cut）同样是合法候选：剪辑语言优先于句读对齐
    const atMotive = Boolean(cur.motivation);
    if (!atSentenceEnd && !atZoomChange && !atTempChange && !atEmphasis && !atMotive) {
      issues.push(
        err('V-RHY-001', `剪切点 ${prev.shotId}→${cur.shotId} 不在候选集（句读/重音词/景别/色温/切点动机）`),
      );
    }
  }
  return issues;
}

// V-RHY-004 重音载体（修订）：字幕高亮 / 主体反应 / 机位或覆盖切，三路里至少两路。
// 为什么不再要求三路全中：重音靠"切、表演、光、声"任一路都能落地（Murch：情绪优先）；
// 静止镜没有机位腿时，主体 pulse + 高亮已足以把重音送到观众眼里。
export function validateEmphasisTriangle(
  shots: Project['shots'],
  timeline: Timeline,
  scenePulse: Map<string, boolean>,
): Issue[] {
  const issues: Issue[] = [];
  for (const t of timeline.shots) {
    const shot = shots.find((s) => s.id === t.shotId);
    if (!shot) continue;
    const hasHighlight = timeline.subtitles.some(
      (c) => c.shotId === t.shotId && c.keywords.length > 0,
    );
    const hasPulse = scenePulse.get(t.shotId) === true;
    const moving = (normalizeCameraToken(shot.camera) ?? 'static') !== 'static';
    const hasCamera = moving || (t.coverage?.length ?? 0) > 0;
    const carriers = [hasHighlight, hasPulse, hasCamera].filter(Boolean).length;
    if (carriers < 2) {
      const missing = [
        !hasHighlight ? '字幕高亮' : '',
        !hasPulse ? '主体pulse' : '',
        !hasCamera ? '机位运动/覆盖切' : '',
      ]
        .filter(Boolean)
        .join('/');
      issues.push(
        err(
          'V-RHY-004',
          `镜头 ${t.shotId} 重音落点不足（${carriers}/3 路载体，缺：${missing}）——至少两路`,
        ),
      );
    }
  }
  return issues;
}

// V-RHY-006 每 2-3s 一次视觉变化（doc 定级 warn）：节拍数须覆盖镜头时长
export function validateVisualChange(timeline: Timeline, sceneBeats: Map<string, number>): Issue[] {
  const issues: Issue[] = [];
  for (const t of timeline.shots) {
    const beats = sceneBeats.get(t.shotId) ?? 0;
    const required = Math.ceil(t.durationMs / 3000);
    if (beats < required) {
      issues.push(
        warn('V-RHY-006', `镜头 ${t.shotId} ${t.durationMs}ms 仅 ${beats} 个节拍（需 ≥${required}，每 2-3s 一次视觉变化）`),
      );
    }
  }
  return issues;
}

// V-SND-001 三层声音各司其职：混音计划必须含 vo/bgm/sfx 且 ducking 生效
export function validateMixPlan(
  plan: { tracks: Array<{ kind: string }>; duckRatio: number } | undefined,
): Issue[] {
  if (!plan) return [err('V-SND-001', '缺少混音计划工件（MixPlan）')];
  const kinds = new Set(plan.tracks.map((t) => t.kind));
  const missing = ['vo', 'bgm', 'sfx'].filter((k) => !kinds.has(k));
  if (missing.length > 0) {
    return [err('V-SND-001', `混音计划缺层：${missing.join('/')}`)];
  }
  if (plan.duckRatio <= 0 || plan.duckRatio >= 1) {
    return [err('V-SND-001', `ducking 比例非法: ${plan.duckRatio}`)];
  }
  return [];
}
