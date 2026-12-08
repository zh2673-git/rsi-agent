import path from 'node:path';
import type { Project, Shot, StylePack } from '../core/schema.js';
import { V } from '../core/index.js';
import { allocateAccentShots, accentAllowedFor } from './accent-budget.js';
import { defaultCameraFor, isRequirementsRegistered, unmetRequirements } from './motion-grammar.js';
import { mvError, ERR } from '../core/errors.js';
import { TEMPLATES_DIR, SCENE_LLM_RETRIES } from '../core/constants.js';
import type { ProjectStore } from '../infrastructure/project-store.js';
import { atomicWriteText, atomicWriteJson, exists, readJson } from '../infrastructure/fs-utils.js';
import {
  assembleContentValues,
  injectPlaceholders,
  loadTemplateContracts,
  sampleMarkup,
  type SlotIssue,
  type TemplateContract,
} from './template-contract.js';
import { contextForShot, deriveContent } from './template-content.js';

interface DesignTokens {
  primary: string;
  accent: string;
  neutral: string[];
  fontFamily: string;
  titleSize: number;
  bodySize: number;
  easing: string;
  durationMs: number;
  staggerMs: number;
  springStiffness: number;
  springDamping: number;
  maxElements: number;
  /** 信息密度（layout.density）：0=疏 1=密。P12 阶段2 起真的被消费 */
  density: number;
  /** 舞台内边距（%，由 density 派生）：密度越高留白越少 */
  stagePadding: number;
  /** 运动强度（motion.intensity）：0=克制 1=张扬。P12 阶段2 起真的被消费 */
  intensity: number;
  grain: number;
  vignette: number;
  letterbox: boolean;
  dof: number;
  bloom: number;
}

export function tokensFromPack(pack: StylePack, seed = 'style'): DesignTokens {
  const fx = pack.effects as Record<string, number | boolean>;
  const base: DesignTokens = {
    primary: pack.palette.primary,
    accent: pack.palette.accent,
    neutral: pack.palette.neutral,
    fontFamily: pack.type.families[0] ?? 'sans-serif',
    // type.scale 是相对画布高度的比例（如 title 0.11 → 1080p 下 119px）；此前误乘 100 导致 10px 小字
    titleSize: Math.round(pack.type.scale.title * 1080),
    bodySize: Math.round(pack.type.scale.body * 1080),
    easing: pack.motion.easing,
    durationMs: 600,
    staggerMs: pack.motion.staggerMs,
    springStiffness: pack.motion.spring.stiffness,
    springDamping: pack.motion.spring.damping,
    maxElements: pack.layout.maxElementsPerShot,
    // P12 阶段2：信息密度（此前零消费，F7）。口径：密度越高，留白越少。
    // 2026-11-29（第三轮）：`layout.whitespace` 已删——它和 density 是同一件事的两个来源，
    // 而 {{WHITESPACE}} 在 16 个模板里消费数为 0。留白只由 density 派生，单一真源。
    density: pack.layout.density,
    // 舞台内边距（%）：密度越高留白越少。0.15（疏）→ 10%；0.85（密）→ 4%。
    stagePadding: Math.round((10 - pack.layout.density * 7) * 10) / 10,
    // P12 阶段2：运动强度（此前零消费，F6）
    intensity: pack.motion.intensity,
    grain: Number(fx['grain'] ?? 0),
    vignette: Number(fx['vignette'] ?? 0),
    letterbox: Boolean(fx['letterbox'] ?? false),
    dof: Number(fx['dof'] ?? 0),
    bloom: Number(fx['bloom'] ?? 0),
  };
  // ── 种子化（PLAN §17.3 L3 / S1）：风格块从「定值」变成「范围」 ────────────
  // 为什么：30 镜样片里 grain 只有 1 个值（0.13）、vignette 1 个值（0.62）、
  // titleSize 由 type.scale 算出的数字 30 镜全同——同一部片子里每一镜的
  // 「皮肤」一模一样，观众看到的不是风格，是同一张贴图重复 30 次。
  // 怎么做：`visuals.range` 声明 `[min,max]`，这里用 (风格 id + 镜 id) 的
  // 哈希在区间内取一个值。**种子含镜 id**，所以逐镜不同；不含帧号，
  // 所以同一镜重渲染结果稳定（幂等：drawScene 对同 id 复用已落盘产物）。
  //
  // 覆盖的是 fx 层（effects → {{GRAIN}}/{{VIGNETTE}}/{{DOF}}/{{BLOOM}}）与排版
  // 连续量——这些正是模板真正消费的槽（GRAIN/VIGNETTE 15/15、TITLE_SIZE 15/15、
  // STAGE_PAD 12/15、INTENSITY 8/15）。`visuals.media.grain` 是真实素材镜的
  // 皮肤（composer 消费），是另一套，不在这里动。
  //
  // 向后兼容：没有 `range` 的存量风格包 → 空表 → 下面的循环一次都不跑，
  // 返回的 base 与改造前逐字段相同。这就是 §17.4 的灰度开关。
  const range = (pack.visuals?.range ?? {}) as Record<string, [number, number]>;
  const keys = Object.keys(range);
  if (keys.length === 0) return base;
  const out = { ...base } as DesignTokens & Record<string, unknown>;
  for (const key of keys) {
    const span = range[key];
    if (!span) continue;
    const [lo, hi] = span;
    if (!Number.isFinite(lo) || !Number.isFinite(hi)) continue;
    // 区间写反了就按大小重排，而不是抛错——风格包是手写 JSON，容错优于崩片
    const a = Math.min(lo, hi);
    const b = Math.max(lo, hi);
    const t = (hashSeed(`${pack.id}|${seed}|${key}`) % 10000) / 10000;
    const v = a + (b - a) * t;
    if (key === 'titleSize' || key === 'bodySize') {
      out[key] = Math.round(v);
    } else if (key === 'stagePadding') {
      out[key] = Math.round(v * 10) / 10;
    } else if (key === 'letterbox') {
      out[key] = v >= 0.5;
    } else {
      // grain / vignette / dof / bloom / intensity 等都是 0–1 的连续量，
      // 保留 3 位小数：模板里当 opacity 用，多余精度只是噪声
      out[key] = Math.round(Math.min(1, Math.max(0, v)) * 1000) / 1000;
    }
  }
  return out as DesignTokens;
}

export async function drawScene(
  store: ProjectStore,
  project: Project,
  shot: Shot,
  pack: StylePack,
  llm?: import('../infrastructure/index.js').LlmClient,
): Promise<{ file: string; issues: V.Issue[] }> {
  const dir = store.projectDir(project.meta.id);
  const out = path.join(dir, 'scenes', `Scene_${shot.id}.html`);
  const budget = allocateAccentShots(project);
  const accentAllowed = budget.allowed.has(shot.id);
  // V-STE-003 任务幂等 + docs/12「人可精修」：场景文件已存在（上轮产物或 agent/人工精修版）
  // 则不再覆盖——校验通过直接沿用；违规则带反馈报错（failReason 即给 agent 的修改意见）
  if (exists(out)) {
    let existing = await readTemplate(out);
    // 存量项目同样要过规范化：重音预算（V-MOT-013）是后来才有的判据，
    // 旧场景文件按旧提示词生成，超标是必然。就地降级后写回，
    // 让「已有精修版」与「新生成」收敛到同一条规则（幂等：合规文件不改动）。
    const fixed = normalizeSceneHtml(existing, { accentAllowed });
    if (fixed !== existing) {
      await atomicWriteText(out, fixed);
      existing = fixed;
    }
    const issues = validateSceneHtml(
      existing,
      shot,
      project,
      shot.visual.template ?? 'typography',
      pack.visuals?.dimension,
    );
    if (V.hasError(issues)) {
      throw mvError(
        ERR.SCENE_INVALID,
        `场景 ${shot.id} 已有精修版但未过校验（请修正或删除该文件后重跑）:\n${V.formatIssues(issues)}`,
      );
    }
    return { file: out, issues };
  }
  // LLM 个性化场景（docs/04：根据剧本拍电影）→ 校验失败带反馈重试 → 耗尽回退模板 forge
  if (llm) {
    const generated = await tryLlmScene(llm, project, shot, pack);
    if (generated.ok) {
      const issues = validateSceneHtml(
        generated.html,
        shot,
        project,
        generated.template,
        pack.visuals?.dimension,
      );
      if (!V.hasError(issues)) {
        const out = path.join(dir, 'scenes', `Scene_${shot.id}.html`);
        await atomicWriteText(out, generated.html);
        await writeArtifacts(store, project, shot, 'llm');
        return { file: out, issues };
      }
      // 走到这里说明「生成成功但终审又不过」——与内部重试的判据不同，必须留痕
      await logSceneOrigin(store, project, shot.id, 'forge', `终审打回：${V.formatIssues(issues)}`);
    } else {
      // v1.1.2：回退必须可见。旧实现静默 forge 兜底，30 镜只有 8 镜是 LLM 画的，
      // 而所有日志、所有校验、所有审计全绿——「整片降级成拼字板」在流水线上看不见。
      await logSceneOrigin(store, project, shot.id, 'forge', generated.reason);
    }
  } else {
    await logSceneOrigin(store, project, shot.id, 'forge', '未接 LLM（template 模式）');
  }
  const templateName = shot.visual.template ?? 'typography';
  // canvas:<program> → 程序化电影场景（templates/canvas/cinema.html）
  const isCanvas = templateName.startsWith('canvas:');
  const templateFile = isCanvas
    ? path.join(store.root, TEMPLATES_DIR, 'canvas', 'cinema.html')
    : path.join(store.root, TEMPLATES_DIR, 'scenes', `${templateName}.html`);
  if (!exists(templateFile)) {
    throw mvError(ERR.SCENE_INVALID, `场景模板不存在: ${templateName}`);
  }
  // 种子 = 镜 id：range 里的连续量逐镜取样（同镜稳定，不同镜不同）
  const tokens = tokensFromPack(pack, shot.id);
  // 重音预算（V-MOT-013）：按镜序号确定性地挑约 1/3 的镜头带标点。
  // 为什么在 forge 里分而不是在模板里随手砸：标点是全片资源，单镜看不见全片。
  // 为什么用镜序号的哈希而不是「每 3 镜一次」：固定节拍就是节拍器，
  // 打散后观众感觉不到规律，但总量仍受预算约束。
  const accentOn = accentBudget(project, shot.id);
  // 阶段1：模板契约 + 内容派生。契约说明「这个模板要哪些参数」，
  // 内容派生把旁白落到画面的具体位置（HERO_WORD / STOP1 / LEFT_NUM…）。
  // 两者合起来才让模板成为「换个文案就能再做一遍」的模板，而不是一次性样片。
  const contracts = await loadTemplateContracts(store.root);
  const contract = contracts.get(templateName);
  const contractGrammar = contract?.grammar ?? [];
  const content = deriveContent(templateName, contextForShot(project, shot));
  // 阶段0：契约接线判据（素材槽/容量/变体）在这里承接，随后与场景校验汇流——
  // 这样「导演填了超长文案」「选了不存在的变体」会以 error 出现在同一条失败信息里。
  const wiringIssues: V.Issue[] = [];
  const html = renderTemplate(await readTemplate(templateFile), {
    shot,
    project,
    tokens,
    sceneId: shot.id,
    contract,
    content,
    issues: wiringIssues,
  });
  const issues = [
    ...wiringIssues,
    ...validateSceneHtml(
      html,
      shot,
      project,
      templateName,
      pack.visuals?.dimension,
      // P12 阶段3：**forge 路径也过动作要求校验**。
      // 口径说明：校验用的是**模板自己声明的语法**（契约里的 grammar 字段），
      // 而不是分镜选出的语法——因为 forge 的画面就是模板的画面，
      // 用模板的声明来核对才自洽（分镜选出的语法可能与模板不匹配，
      // 那属于选型问题，由 V-MOT-024 在别处报）。
      { enforceActionSheet: true, templateGrammar: contractGrammar },
    ),
  ];
  if (V.hasError(issues)) {
    throw mvError(ERR.SCENE_INVALID, `场景 ${shot.id} 校验失败:\n${V.formatIssues(issues)}`);
  }
  await atomicWriteText(out, html);
  await writeArtifacts(store, project, shot, 'forge');
  return { file: out, issues };
}

/**
 * 场景版本史（T1a 精修闭环，2026-11-14）：
 * 任何一次会覆盖 Scene_<id>.html 的写入（adoptScene 采纳 / revise --file）之前，
 * 把旧版拷进 scenes/.history/ 并登记 versions.json——精修必须可回滚，
 * 「改坏了想回到上一版」不该靠翻备份文件夹。
 */
export async function snapshotSceneVersion(
  dir: string,
  shotId: string,
  cause: string,
): Promise<string | null> {
  const sceneFile = path.join(dir, 'scenes', `Scene_${shotId}.html`);
  if (!exists(sceneFile)) return null;
  const histDir = path.join(dir, 'scenes', '.history');
  await import('node:fs/promises').then((m) => m.mkdir(histDir, { recursive: true }));
  const listFile = path.join(histDir, 'versions.json');
  const list = exists(listFile)
    ? await readJson<Array<{ shot: string; file: string; at: string; cause: string }>>(listFile)
    : [];
  const v = list.filter((e) => e.shot === shotId).length + 1;
  const dest = path.join(histDir, `${shotId}.v${v}.html`);
  await import('node:fs/promises').then((m) => m.copyFile(sceneFile, dest));
  list.push({ shot: shotId, file: `.history/${shotId}.v${v}.html`, at: new Date().toISOString(), cause });
  await atomicWriteJson(listFile, list);
  return dest;
}

/** 回滚到指定版本：版本号 v<N> 或 'latest'。返回恢复到的文件路径。 */
export async function rollbackScene(
  dir: string,
  shotId: string,
  to: string,
): Promise<string> {
  const histDir = path.join(dir, 'scenes', '.history');
  const listFile = path.join(histDir, 'versions.json');
  if (!exists(listFile)) throw mvError(ERR.PROJECT_NOT_FOUND, `镜头 ${shotId} 没有版本史`);
  const list = await readJson<Array<{ shot: string; file: string; at: string; cause: string }>>(listFile);
  const mine = list.filter((e) => e.shot === shotId);
  if (!mine.length) throw mvError(ERR.PROJECT_NOT_FOUND, `镜头 ${shotId} 没有版本史`);
  const hit =
    to === 'latest' ? mine[mine.length - 1]! : mine.find((e) => e.file.endsWith(`.v${to.replace(/^v/i, '')}.html`));
  if (!hit) throw mvError(ERR.PROJECT_NOT_FOUND, `版本不存在: ${shotId} → ${to}（可用: ${mine.map((e) => e.file).join(', ')}）`);
  const src = path.join(dir, 'scenes', hit.file);
  if (!exists(src)) throw mvError(ERR.PROJECT_NOT_FOUND, `版本文件缺失: ${src}`);
  // 回滚本身也是一次覆盖写：先把当前版存进史册（cause=rollback），再落旧版
  await snapshotSceneVersion(dir, shotId, `rollback→${hit.file}`);
  const dest = path.join(dir, 'scenes', `Scene_${shotId}.html`);
  await import('node:fs/promises').then((m) => m.copyFile(src, dest));
  return dest;
}

/**
 * agent/人工场景接入面（docs/12：场景 LLM 生成、人可精修）：
 * 校验外部场景 HTML → 通过则落入 scenes/Scene_<id>.html（下次 run 沿用，见 drawScene 幂等）；
 * 未过校验 → 返回 issues 作为给 agent 的修改反馈，不落盘。
 * 这就是「agent 的大模型直接承担视频个性化」的正道：agent 亲手画，skill 只把关。
 */
export async function adoptScene(
  store: ProjectStore,
  project: Project,
  shotId: string,
  file: string,
  pack?: StylePack,
): Promise<{ adopted: boolean; issues: V.Issue[] }> {
  const shot = project.shots.find((s) => s.id === shotId);
  if (!shot) throw mvError(ERR.PROJECT_NOT_FOUND, `镜头不存在: ${shotId}`);
  if (!exists(file)) throw mvError(ERR.SCENE_INVALID, `场景文件不存在: ${file}`);
  const html = await readTemplate(file);
  const issues = validateSceneHtml(
    html,
    shot,
    project,
    shot.visual.template ?? 'typography',
    pack?.visuals?.dimension,
    // P8 遗留缺陷修复（2026-11-13）：这里以前不传 enforceActionSheet，于是
    // 「扩充语法骨架」对手写路径完全无效——CHANGELOG-v1.2.0 自己记了这条：
    // 「扩充语法骨架只对 P-llm 有效，对主力路径 P-agent 基本无效」。
    // 后果实测：本片 y5_kinetic_type 选了 6 镜（语法要求关键词踩重音砸进来），
    // 但 HTML 里一次 slam/emphasis 都没写，声明与实现彻底脱节，且无人报警。
    // 现在手写路径同样按 requiredPrimitives 验收（V-MOT-023）。
    { enforceActionSheet: true },
  );
  if (V.hasError(issues)) {
    return { adopted: false, issues };
  }
  // 精修闭环 T1a：覆盖写之前先存旧版（可回滚）
  await snapshotSceneVersion(store.projectDir(project.meta.id), shotId, 'adopt');
  const out = path.join(store.projectDir(project.meta.id), 'scenes', `Scene_${shotId}.html`);
  await atomicWriteText(out, html);
  await writeArtifacts(store, project, shot, 'agent');
  return { adopted: true, issues };
}

/** 场景校验统一入口（LLM 与 forge 共用）；dimension 走 V-STYLE-008 素材语言一致性 */
function validateSceneHtml(
  html: string,
  shot: Shot,
  project: Project,
  templateName: string,
  dimension?: '2d' | 'css3d' | 'mixed',
  opts: {
    enforceActionSheet?: boolean;
    /**
     * 模板自己声明的语法（契约的 grammar 字段）。
     *
     * forge 路径用它核对画面：模板说自己实现了 y5，那就得真的有 y5 的动作。
     * 给了它就用它（不依赖分镜选出的语法），没给就退回分镜的 actionSheet。
     */
    templateGrammar?: string[];
  } = {},
): V.Issue[] {
  // V-SCENE-005 豁免词（阶段1）：编剧声明的重音词是「画面有意显示的术语」。
  // 只豁免**声明式**的（segment.emphasis），启发式抽的词不豁免——
  // 猜错了就是复述旁白，而声明是有人负责的。
  // A3 裁决（P13 阶段1）：不再在这里 `.filter(w => w.length >= 4)`——长度门槛是
  // 「窗口多大算共享」（minLen）的事，不是「哪些词被声明豁免」的事。旧过滤让
  // 「豁免 GPU」这类 3 字符声明永远到不了校验器，等于声明了也没用。
  // 声明是人的责任，校验器只负责按声明执行（下限 2 由 findSharedRuns 把守）。
  const seg = project.script?.segments.find((s) => s.id === shot.segmentId);
  const exemptTerms = (seg?.emphasis ?? []).filter((w) => w && w.trim().length > 0);
  const issues = V.validateSceneFile(html, {
    narration: shot.narration,
    title: project.meta.title,
    dimension,
    exemptTerms,
  });
  // V-SCENE-007（阶段1）：渲染后不许残留未填充的占位符。
  // 残留 {{X}} 在 <script> 里是非法 JS → 整块 script 抛错 → 该镜动画全灭，
  // 而既有校验器全绿（它们查原语与构图，不查 JS 能不能跑）。
  issues.push(...V.validateNoLeftoverPlaceholder(html));
  // V-CP-006 直译率（P13 阶段1）：画面与旁白的共享片段占旁白内容单位的比例，
  // 按 genre 分档判上限。这里是唯一同时握有「旁白 + HTML + genre」的地方。
  issues.push(...V.validateLiteralRate(shot.narration, html, project.meta.genre));
  if (templateName === 'chart') {
    issues.push(...V.validateChartScene(html));
  }
  // P8-T5：动作谱变约束——只在 LLM 施工路径强制。理由：LLM 的 payload 里带了动作谱，
  // 「写了 requiredPrimitives 却不调用」是施工缺陷；而 forge 路径的画面来自模板文件，
  // 模板选型（TEMPLATE_CUES）与语法选型（pickGrammar）是两条链，模板自带编舞已由
  // V-MOT-021 等把关，拿语法表硬套模板会把正常流水线整片打回。
  // 既有精修文件（existed 分支）同此豁免——老项目不因 P8 升级而无法续跑。
  //
  // P12 阶段3：**forge 路径也过校验**，但口径换成了**动作要求**（等效原语组），
  // 而不是原语名单。理由：
  //   ① 模板与语法的对应关系现在由 `templates/scenes/*.meta.json` 的 grammar 字段声明，
  //      所以 forge 路径能知道「这个模板是给哪个语法用的」——不再是无从校验；
  //   ② 用**等效组**判（原语名单会误伤：y5 的专属模板用 slam 而不是 emphasis，
  //      按名单判它永远不合格——这正是本轮之前 y5 机械失败的原因）。
  if (opts.enforceActionSheet && shot.visual.kind === 'code-scene') {
    const sheet = shot.visual.params['actionSheet'] as
      | { grammar?: string; requiredPrimitives?: string[] }
      | undefined;

    // ── ① 语法 ↔ 模板 相容性（V-MOT-024）：本镜选中的语法必须由这个模板承载 ──
    // 这是 forge 路径最该查的一条：画面来自模板，语法来自选型，
    // 两者对不上 = 「语法选了 y5，画面却是氛围空镜」——正是本轮要治的病。
    if (opts.templateGrammar?.length && sheet?.grammar) {
      if (!opts.templateGrammar.includes(sheet.grammar)) {
        issues.push(
          V.warn(
            'V-MOT-024',
            `本镜语法「${sheet.grammar}」与模板「${templateName}」不匹配` +
              `（该模板承载的语法：${opts.templateGrammar.join('/')}）：` +
              '画面与动效对不上，整体观感会散',
          ),
        );
      }
    }

    // ── ② 动作要求（V-MOT-023）：本镜选中的语法必须真的做到 ──
    // 口径：**只判本镜选中的那一个语法**。
    //   - 选中语法 ∈ 模板声明的语法 → 模板必须满足该语法的动作要求（error）
    //   - 选中语法 ∉ 模板声明的语法 → 上面的 V-MOT-024 已报不匹配，
    //     这里不再按模板的其他语法去卡（一个模板承载 3 种语法时，
    //     它本来就不必同时满足 3 套动作要求——那会必然误伤）。
    if (sheet?.grammar) {
      const matches = !opts.templateGrammar?.length || opts.templateGrammar.includes(sheet.grammar);
      if (matches) {
        // A1（P13 阶段1）：未注册语法必须显式报错，不能静默通过。
        // 历史口径是「语义表查不到 → unmetRequirements 返回空 → 校验蒸发」，
        // 于是新语法漏登记时整条动作校验消失而测试全绿。这里把「查不到」本身报成 error。
        if (!isRequirementsRegistered(sheet.grammar)) {
          issues.push(
            V.err(
              'V-MOT-025',
              `语法「${sheet.grammar}」没有登记动作语义表（REQUIREMENTS_BY_GRAMMAR）：` +
                '本镜的动作校验因此无法进行。请先在 motion-grammar.ts 语义表里登记该语法，' +
                '否则这条语法的「动作谱写了就要做到」永远不被检查',
            ),
          );
        }
        const unmet = unmetRequirements(sheet.grammar, html);
        for (const req of unmet) {
          issues.push(
            V.err(
              'V-MOT-023',
              `场景缺少语法「${sheet.grammar}」要求的动作「${req.label}」` +
                `（可接受的等效原语：${req.anyOf.join(' / ')}）：` +
                '动作谱写了就要做到，否则选型是空话',
            ),
          );
        }
      }
    }
  }
  return issues;
}

/** A6 摄影计划 / A7 表演设计工件（docs/05）；origin 记录画面来源（llm/forge） */
async function writeArtifacts(
  store: ProjectStore,
  project: Project,
  shot: Shot,
  origin: 'llm' | 'forge' | 'agent',
): Promise<void> {
  const dir = store.projectDir(project.meta.id);
  const artDir = path.join(dir, 'logs', 'artifacts');
  await atomicWriteText(
    path.join(artDir, `photography-${shot.id}.json`),
    JSON.stringify(
      { shotId: shot.id, zoom: shot.zoom, camera: shot.camera, motivation: shot.motivation, transition: shot.transition, origin },
      null,
      2,
    ),
  );
  await atomicWriteText(
    path.join(artDir, `performance-${shot.id}.json`),
    JSON.stringify(
      {
        shotId: shot.id,
        counterpoint: shot.counterpoint,
        mood: project.script?.segments.find((x) => x.id === shot.segmentId)?.mood ?? 'neutral',
        emphasis: project.script?.segments.find((x) => x.id === shot.segmentId)?.emphasis ?? [],
      },
      null,
      2,
    ),
  );
}

/**
 * LLM 场景生成 + 带反馈重试（docs/04 规定的个性化接线）：
 * 旁白语义 + 导演视觉意图 + 风格 token 交给 LLM 画场景，校验器意见回传重试；
 * 重试耗尽或引擎无 scene 能力（template 模式返回空 html）→ 返回 null 由 forge 兜底。
 */
async function tryLlmScene(
  llm: import('../infrastructure/index.js').LlmClient,
  project: Project,
  shot: Shot,
  pack: StylePack,
): Promise<{ ok: true; html: string; template: string } | { ok: false; reason: string }> {
  // 种子 = 镜 id：与 forge 路径同一口径，LLM 拿到的皮肤数值也必须逐镜不同
  const tokens = tokensFromPack(pack, shot.id);
  const seg = project.script?.segments.find((x) => x.id === shot.segmentId);
  const accentBudget = allocateAccentShots(project);
  const base = {
    sceneId: shot.id,
    narration: shot.narration,
    visualIntent: shot.visual.prompt,
    counterpoint: shot.counterpoint,
    // 知识锚点（画师硬约束）：mustShow 必须真实画出来，forbidden 禁止出现；
    // 大字/装饰/与概念无关的动画不算落实（三角函数 v2 退回根因）。
    knowledgeAnchor: shot.knowledgeAnchor ?? null,
    mood: seg?.mood ?? 'neutral',
    emphasis: seg?.emphasis ?? [],
    // LLM 施工路径同口径：'none' 兜底取本镜语法的机位偏好（I-05，不再一律 push-in）
    camera: shot.camera && shot.camera !== 'none' ? shot.camera : defaultCameraFor(sheetGrammar(shot)),
    zoom: shot.zoom,
    template: shot.visual.template ?? 'typography',
    // P8-T5：动作谱交给场景画师——语法选型在分镜期已定，LLM 照动作谱施工，
    // 校验器按 requiredPrimitives 验收（写了 requiredPrimitives 却不调用会被打回）
    actionSheet: shot.visual.params['actionSheet'],
    // T1a 精修闭环：导演累积批注随重生成进 payload——
    // 「revise --note 收尾再静一点」必须真的影响下一次生成，批注才不是留言板
    revisions: shot.visual.params['revisions'],
    // V-MOT-013 是全片预算，但场景画师逐镜独立生成、看不到别人的 HTML。
    // 不告诉它「这一镜有没有资格用重音」，它只能凭直觉往每镜塞 slam（实测 50%）。
    // 预算由 allocateAccentShots 确定性算出（纯函数，不依赖生成顺序），这里只传结论。
    accentAllowed: accentBudget.allowed.has(shot.id),
    accentCap: accentBudget.cap,
    shotCount: accentBudget.totalShots,
    // 风格素材语言（V-STYLE-008）：维度/母题/纹理/禁用 + 美术-摄影-表演三条部门指令，
    // 让画面长成这一派的样子，而不是只换一套配色
    styleVisual: pack.visuals,
    artDirective: pack.anatomy?.art ?? '',
    cameraDirective: pack.anatomy?.camera ?? '',
    performanceDirective: pack.anatomy?.performance ?? '',
    tokens: {
      primary: tokens.primary,
      accent: tokens.accent,
      neutral: tokens.neutral,
      fontFamily: tokens.fontFamily,
      titleSize: tokens.titleSize,
      bodySize: tokens.bodySize,
      easing: tokens.easing,
      durationMs: tokens.durationMs,
      staggerMs: tokens.staggerMs,
      // S1（PLAN §17.3）：皮肤层也进 payload——LLM 路径此前只拿到 9 个排版键，
      // grain/vignette/intensity 只能靠它自己猜（样片里 30 镜全是它自填的 0.13/0.62）。
      // 种子化后这几个值逐镜不同，不告诉它，它就会继续把每一镜画成同一张皮肤。
      grain: tokens.grain,
      vignette: tokens.vignette,
      letterbox: tokens.letterbox,
      dof: tokens.dof,
      bloom: tokens.bloom,
      intensity: tokens.intensity,
    },
  };
  let feedback = '';
  let lastIssues: V.Issue[] = [];
  for (let attempt = 0; attempt <= SCENE_LLM_RETRIES; attempt += 1) {
    let res: { html?: string; note?: string };
    try {
      res = (await llm.generate({ kind: 'scene', payload: { ...base, feedback } })) as {
        html?: string;
        note?: string;
      };
    } catch (e) {
      // 生成抛错（超时/接口 5xx/JSON 坏）同样算回退原因，不能和「引擎无能力」混为一谈
      return { ok: false, reason: `LLM 调用失败（第 ${attempt + 1} 次）：${(e as Error).message}` };
    }
    const html = res?.html ?? '';
    if (!html) {
      return { ok: false, reason: `引擎未返回 html（${res?.note ?? 'template 模式无 scene 能力'}）` };
    }
    // 先做机械可修项的规范化，再校验。
    //
    // 为什么不是「不合格就重画」：V-COMP-001（主语唯一）、V-SCENE-005（画面复述旁白）
    // 这类判据的失败原因是**标记与措辞**，不是画面构思错了。模型一镜要 60-70s，
    // 为「少写一个 class」重画整镜，等于把 30 镜的成片时间从 12 分钟拉到 40 分钟，
    // 而且重画后可能又踩另一条——v1.1.2 实测：s01 因主语 0 个连打回 3 次，
    // 而 s02 同一提示词下自己带了 subject。这是采样随机性，不是能力问题。
    // 因此把「能确定性修好的」就地修好，只把真正需要重新构思的问题留给重试。
    const normalized = normalizeSceneHtml(html, { accentAllowed: base.accentAllowed });
    const issues = validateSceneHtml(normalized, shot, project, base.template, pack.visuals?.dimension, {
      enforceActionSheet: true, // LLM 拿着动作谱施工 → 按谱验收（V-MOT-023）
    });
    if (!V.hasError(issues)) return { ok: true, html: normalized, template: base.template };
    lastIssues = issues;
    feedback = `上一版被校验器打回，逐条修复后重出完整 HTML：\n${V.formatIssues(issues)}`;
  }
  // 重试耗尽 → forge 兜底（流水线不因 LLM 质量阻塞），但把最后一批意见带出去留痕
  return {
    ok: false,
    reason: `重试 ${SCENE_LLM_RETRIES + 1} 次仍被打回：\n${V.formatIssues(lastIssues)}`,
  };
}

/**
 * 场景 HTML 规范化：只做**确定性可修**的修补，不改变画面构思。
 *
 * 当前处理两类：
 *  1. V-COMP-001 主语数量 ≠ 1
 *     - 0 个：模型把主角当普通 div 写了。取 .stage 下第一个有内容的非装饰元素补上 subject 类。
 *     - >1 个：模型给多个元素都打了主语标记。只保留第一个，其余降级为 deco。
 *  2. 把模型常见的 `<div class='...'>` 单引号写法统一（校验正则只认双引号），
 *     否则「明明写了 subject 却被判 0 个」。
 */
export function normalizeSceneHtml(html: string, opts: { accentAllowed?: boolean } = {}): string {
  let out = html;
  // 单引号 class → 双引号（只动 class 属性，避免误伤 JS 字符串）
  out = out.replace(/class='([^']*)'/g, 'class="$1"');

  // 重音预算（V-MOT-013）就地降级：本镜没有预算却写了 slam/punch/whip。
  // 这三者与 MV.enter 签名相同（sel, opts），降级后元素照样出现、动作照样发生，
  // 只是不再是一次「重音标点」——画面结构不变，不占全片预算。
  // 这就是「机械可修」的判据：改动是确定性的、不涉及重新构思画面。
  if (opts.accentAllowed === false) {
    out = out.replace(/\bMV\.(slam|punch|whip)\s*\(/g, 'MV.enter(');
  }

  const subjectRe = /class="[^"]*\b(subject|title|hero)\b[^"]*"/g;
  const found = out.match(subjectRe) ?? [];
  if (found.length === 1) return out;

  if (found.length === 0) {
    // 补主语：在 .stage 内找第一个「有文字内容」的元素；找不到文字就取第一个非装饰 div
    const stageIdx = out.indexOf('class="stage"');
    const from = stageIdx >= 0 ? stageIdx : 0;
    const head = out.slice(0, from);
    const body = out.slice(from);
    const decoRe = /\b(bg|deco|grain|vignette|letterbox|spotlight|shade|texture|halo|aura|glow)\b/;
    let patched = false;
    // 优先：带文字的元素（含中文/字母数字）
    const textEl = /<([a-z][a-z0-9]*)\s+class="([^"]*)"([^>]*)>([^<]{1,200})<\/\1>/i;
    const m = textEl.exec(body);
    if (m && !decoRe.test(m[2]!)) {
      const replaced = `<${m[1]} class="${m[2]} subject"${m[3]}>${m[4]}</${m[1]}>`;
      out = head + body.replace(m[0], replaced);
      patched = true;
    }
    if (!patched) {
      // 退而求其次：第一个不带装饰类名的 div
      const divRe = /<div\s+class="([^"]*)"([^>]*)>/g;
      let d: RegExpExecArray | null;
      while ((d = divRe.exec(body))) {
        if (decoRe.test(d[1]!) || /\bstage\b/.test(d[1]!)) continue;
        const replaced = `<div class="${d[1]} subject"${d[2]}>`;
        out = head + body.replace(d[0], replaced);
        patched = true;
        break;
      }
    }
    if (!patched) return html; // 实在找不到（canvas 程序镜等）→ 原样交给校验器判
    return out;
  }

  // >1 个主语：保留第一个，其余降级为 deco（同屏只能有一个最大对比元素）
  let seen = 0;
  out = out.replace(subjectRe, (full, word: string) => {
    seen += 1;
    if (seen === 1) return full;
    return full.replace(new RegExp(`\\b${word}\\b`), 'deco');
  });
  return out;
}

/** 场景来源留痕（logs/scene-origin.log）：llm/forge 各占多少，是「整片是否降级」的唯一证据 */
async function logSceneOrigin(
  store: ProjectStore,
  project: Project,
  shotId: string,
  origin: 'llm' | 'forge',
  reason: string,
): Promise<void> {
  const fs = await import('node:fs/promises');
  await fs.mkdir(path.join(store.projectDir(project.meta.id), 'logs'), { recursive: true });
  await fs.appendFile(
    path.join(store.projectDir(project.meta.id), 'logs', 'scene-origin.log'),
    `[${origin}] ${shotId}: ${reason.replace(/\n/g, ' | ')}\n`,
  );
}

function hashSeed(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) % 100000;
}

/**
 * 重音预算分配（V-MOT-013）：全片约 1/3 的镜头带标点（slam/punch/whip）。
 *
 * 唯一事实源已迁到 accent-budget.ts（LLM 场景与 forge 模板共用同一份分配），
 * 这里保留薄封装以兼容既有调用点。
 */
export function accentBudget(project: Project, shotId: string): boolean {
  return accentAllowedFor(project, shotId);
}

// 各画面程序的编排节拍数（V-RHY-006 每 2-3s 一次视觉变化的校验数据源）
//
// 2026-11-29 修：此表是 data-beats 的来源（composer.ts:565 优先采信），此前两个毛病：
//   ① 只有 s01–s08，而 short-vibe 配方引用 s09/s10/s11/s12 → 回落 ?? 6（虚报）
//   ② 声明值远高于 canvas-programs.js 里真实的 tl.to() 数（机检 .scratch/r2_tweens.py）：
//      s01 6/4、s02 7/3、s03 5/2、s04 6/3、s05 7/3、s06 6/2、s07 6/3、s08 5/2
// 虚报的后果不是「少报」，而是 V-RHY-006 这条 warn 永远不响：它拿声明值比对
// Math.ceil(durationMs/3000)，虚高一倍就等于把 2-3s 一次变化的底线让掉了。
// 现在一律取实测值，并补齐 s09–s12。
const BEATS_PER_PROGRAM: Record<string, number> = {
  s01: 4,
  s02: 3,
  s03: 2,
  s04: 3,
  s05: 3,
  s06: 2,
  s07: 3,
  s08: 2,
  s09: 2,
  s10: 2,
  s11: 1,
  s12: 2,
};

async function readTemplate(file: string): Promise<string> {
  const fs = await import('node:fs/promises');
  return fs.readFile(file, 'utf8');
}

interface TplCtx {
  shot: Shot;
  project: Project;
  tokens: DesignTokens;
  sceneId: string;
  /** 模板契约（阶段1 新增）：决定哪些参数是「声明过的」 */
  contract?: TemplateContract;
  /** 内容派生值（阶段1 新增）：把旁白落到画面的具体位置 */
  content?: Record<string, string | number>;
  /**
   * 阶段0 新增：接线判据的收集器。renderTemplate 是纯字符串函数，
   * 但素材槽/容量/变体的裁决必须在**组装时**产出 issue——用一个调用方提供的
   * 数组承接，避免把 renderTemplate 改成抛异常（它的失败应由 drawScene 统一格式化）。
   */
  issues?: SlotIssue[];
}

/** 读本镜动作谱语法（'none' 机位兜底用）；谱未落时返回 undefined → defaultCameraFor 取 static */
function sheetGrammar(shot: Shot): string | undefined {
  const sheet = shot.visual.params['actionSheet'] as { grammar?: string } | undefined;
  return sheet?.grammar;
}

function renderTemplate(tpl: string, ctx: TplCtx): string {
  const { shot, project, tokens } = ctx;
  const sheet = shot.visual.params['actionSheet'] as { grammar?: string } | undefined;
  // canvas 专用槽的判定（此前这些值由 renderTemplate 之后的链式 replace 补，
  // 现已并入 system 映射；判定条件与 scene-forge.ts:153 的 isCanvas 同口径）
  const tplName = shot.visual.template ?? 'typography';
  const isCanvas = tplName.startsWith('canvas:');
  const progId = isCanvas ? tplName.slice('canvas:'.length) : '';
  // 重音预算（V-MOT-013）：与 scene-forge.ts:165 同源，保证 ACCENT_FLAG 与
  // accentBudget 裁决一致——此前该值只在外层算，模板永远拿到空串。
  const accentOn = accentBudget(project, shot.id);
  // 阶段1：参数值分两层来源——
  //   ① 系统层（token/镜别/机位…）：由风格包与本镜属性决定，模板不可改；
  //   ② 内容层（HERO_WORD/STOP1…）：由内容派生 + 导演覆盖决定，模板契约里声明过。
  // 两层分开，是因为它们的**信任级别**不同：系统层是编译期常量，内容层是导演可改的数据。
  //
  // 键名是**裸名**（不含 {{}}）——injectPlaceholders 负责按占位符位置决定转义与否，
  // 所以这里一律给**原始值**，不要提前 escapeHtml（否则会被转义两次）。
  const system: Record<string, string | number | boolean> = {
    SCENE_ID: ctx.sceneId,
    TITLE: project.meta.title,
    // 导演提示词是给美术的指令，严禁上屏（V-CP-001：画面不得复述指令/旁白）
    PROMPT: '',
    NARRATION_HINT: '',
    PRIMARY: tokens.primary,
    ACCENT: tokens.accent,
    NEUTRAL_0: tokens.neutral[0] ?? '#111111',
    NEUTRAL_1: tokens.neutral[1] ?? '#333333',
    NEUTRAL_2: tokens.neutral[2] ?? '#777777',
    NEUTRAL_3: tokens.neutral[3] ?? '#bbbbbb',
    NEUTRAL_4: tokens.neutral[4] ?? '#f5f5f5',
    FONT: tokens.fontFamily,
    TITLE_SIZE: String(tokens.titleSize),
    BODY_SIZE: String(tokens.bodySize),
    EASING: tokens.easing,
    DURATION: String(tokens.durationMs),
    STAGGER: String(tokens.staggerMs),
    SPRING_STIFFNESS: String(tokens.springStiffness),
    SPRING_DAMPING: String(tokens.springDamping),
    ZOOM: shot.zoom,
    // V-CAM-006：静态画面必须过相机运动——'none' 落地为该镜语法的机位偏好
    // （不再一律 push-in，I-05：镜头语汇随语法分布，与分镜层兜底同口径）
    CAMERA: shot.camera && shot.camera !== 'none' ? shot.camera : defaultCameraFor(sheet?.grammar),
    GRAIN: String(tokens.grain),
    VIGNETTE: String(tokens.vignette),
    LETTERBOX: tokens.letterbox ? 'block' : 'none',
    DOF: String(tokens.dof),
    BLOOM: String(tokens.bloom),
    // 死槽诚实登记（2026-11-29 第三轮机检）：以下 3 个 SYSTEM 槽在 16 个模板里消费数为 0，
    // 保留是有意的接线位，不是忘了删——
    //   · MAX_ELEMENTS：留给 capacity.maxElements 的核验接线（template-contract.ts:100 声明了
    //     这个上限，15 个 meta 都写了，但 checkCapacity 从未读它）；
    //   · DENSITY：派生出 stagePadding（:67），模板消费的是 {{STAGE_PAD}}（12/15），
    //     它本身作为原始档位值保留，供将来模板做分档；
    //   · NARRATION_HINT：恒为空串（V-CP-001：画面不得复述旁白），占位是给
    //     「模板想留一个旁白提示位」的历史接口，恒空。
    // 这三条由 tests/template-contract.test.ts 的「SYSTEM 死槽白名单」门禁守住：
    // 除它们之外再出现 0 消费的槽，测试就红。
    MAX_ELEMENTS: String(tokens.maxElements),
    // P12 阶段2：运动强度（风格包的 motion.intensity）——此前零消费，
    // 10 个风格包声明的「运动有多猛」从来没有兑现过。现在注入给 MV.camera。
    INTENSITY: String(tokens.intensity),
    // P12 阶段2：信息密度（风格包的 layout.density）——此前零消费。
    // 口径：密度越高，留白越少（元素越挤）。0.15 = 克制，0.85 = 密集。
    DENSITY: String(tokens.density),
    // P12 阶段2：舞台内边距（由 density 派生）——模板用 calc(var(--pad) * 1%) 消费。
    // 映射：density 0.15（疏）→ 10%；0.85（密）→ 4%。
    STAGE_PAD: String(tokens.stagePadding),
    // ---------------------------------------------------------------------
    // 2026-11-29 修：以下 7 个槽此前由 renderTemplate **之后**的链式 .replace() 补，
    // 但 injectPlaceholders（template-contract.ts:314-315）会先把「不在 values 里的
    // 占位符」清成空串——于是这些 replace 永远匹配不到，静默失效。实测后果：
    //   · canvas 镜 window.CinemaPrograms[''] → undefined → 整镜不绘制（12 个程序全废）
    //   · data-beats="" → composer.ts:565 的 /\d+/ 不匹配 → 回落数 MV.* = 2
    //   · 7 个场景模板 data-accent="" → 标点分支永不进入（重音预算白算）
    // 必须进 system 映射，让注入器在有值的时候替换、且不再由外层补救。
    // ---------------------------------------------------------------------
    SCENE_PROGRAM: progId,
    KICKER: isCanvas ? String(shot.visual.params?.['kicker'] ?? '') : '',
    BEATS: isCanvas ? String(BEATS_PER_PROGRAM[progId] ?? 6) : '',
    ACCENT_FLAG: accentOn ? '1' : '0',
    // 画幅（v1.4 竖屏）：canvas 程序坐标系与 backing store 都跟随项目画幅。
    CANVAS_W: String(project.meta.aspect === '9:16' ? 1080 : 1920),
    CANVAS_H: String(project.meta.aspect === '9:16' ? 1920 : 1080),
    STAR_SEED: String(hashSeed(shot.id)),
    // 风格令牌下发（2026-11-29）：canvas 程序此前零引用 tokens，19 个风格套在
    // canvas 镜上像素一致。这里把品牌层三色 + 底色交给 canvas-programs.js 的
    // PAL（bg/accent/ink/cool）。只下发**品牌层**，各程序自己的场景色（星云紫、
    // 超新星橙…）保留——那是画面内容，不是风格。
    CANVAS_PAL: JSON.stringify({
      bg: tokens.neutral[0] ?? '#04060f',
      accent: tokens.accent,
      ink: tokens.neutral[4] ?? '#f5f5f5',
      cool: tokens.primary,
    }),
    // cinema.html 的 lower-third 样式（CSS 上下文，走的是转义后的 text 通道）
    BG: tokens.neutral[0] ?? '#04060f',
    INK: tokens.neutral[4] ?? '#f5f5f5',
    MUTED: tokens.neutral[2] ?? '#777777',
  };
  // 内容层：契约声明的参数 + 派生值。导演显式覆盖优先于派生值。
  // 阶段0（P12 阶段4 接线）：合并、素材槽 ifMissing、容量三条判据统一由
  // assembleContentValues 裁决——优先级 显式 > 变体 > 派生 > 契约缺省。
  const explicit = (shot.visual.params ?? {}) as Record<string, unknown>;
  const wired = assembleContentValues(ctx.contract, explicit, ctx.content ?? {}, explicit['variant']);
  (ctx.issues ?? []).push(...wired.issues);
  const contentValues = wired.values;
  // placeholder 槽：填样例并打 data-film-sample 标记（契约注释里承诺过，此前零实现）
  for (const [name, sample] of wired.samples) {
    const spec = ctx.contract?.params.find((p) => p.name === name);
    // 只对文本上下文打标记：代码位置（JS/CSS）里塞 HTML 会直接语法错误
    contentValues[name] = spec?.context === 'code' ? sample : sampleMarkup(sample);
  }
  const all = { ...system, ...contentValues };
  // 阶段1：统一走占位符注入器——它按占位符所在位置决定转义与否，
  // 并且把「没给值的占位符」清成空串（残留 {{X}} 会让 script 块语法错误 → 整镜无动画）。
  //
  // 2026-11-29：把「被清成空串」的名字收出来交给 V-SCENE-008。
  // 这一步是 canvas 事故的正面教训——那 7 个槽清空后产物里不留任何痕迹，
  // V-SCENE-007（查残留）与全部既有校验器因此全程绿灯。
  const unresolved = new Set<string>();
  const html = injectPlaceholders(tpl, all, escapeHtml, unresolved);
  (ctx.issues ?? []).push(...V.validateNoSilentEmpty(unresolved, { templateId: tplName }));
  return html;
}

export function escapeHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function validateSceneFileFor(project: Project, shot: Shot, html: string): V.Issue[] {
  return V.validateSceneFile(html, { narration: shot.narration });
}
