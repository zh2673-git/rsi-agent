/**
 * 渲染产物门禁：真跑一遍 drawScene，断言「注入链没有静默断掉」。
 *
 * 为什么需要这个文件：模板契约层（template-contract.test.ts）是拿**模板源文件**
 * 做字符串对表的，它证明不了「渲染出来的那一份是对的」。2026-11-29 查出的两类
 * 缺陷恰好都躲在对表之外：
 *
 *   ① 注入链断裂：canvas 专用 7 个槽（SCENE_PROGRAM / BEATS / ACCENT_FLAG /
 *      CANVAS_W / CANVAS_H / STAR_SEED / KICKER）原本由 renderTemplate **之后**的
 *      链式 .replace() 补，但 injectPlaceholders（template-contract.ts:314-315）
 *      会先把「不在 values 里的占位符」清成空串 → replace 永远匹配不到。
 *      后果不是报错，而是 `CinemaPrograms['']` → undefined → 12 个 canvas 程序
 *      全部不绘制、data-beats="" → 节拍校验回落成 2、7 个模板 data-accent="" →
 *      标点分支永不进入。**全部静默**。
 *   ② 占位符被填成空串（不是残留 {{X}}）：上面的 leftoverPlaceholders 只查「还有
 *      {{X}} 没填」，对「填成了 ''」一无所知。所以本文件改成查**结构痕迹**：
 *      属性值为空、函数实参为空、数组下标是空串。
 *
 * 判据一律用「渲染产物里出现不该出现的形态」，而不是「等于某个期望字符串」——
 * 后者会被无关的样式改动打碎，前者只对真缺陷敏感。
 */
import { describe, it, expect, beforeAll, afterAll } from 'vitest';
import { promises as fs } from 'node:fs';
import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { drawScene } from '../src/domain/scene-forge.js';
import { injectPlaceholders } from '../src/domain/template-contract.js';
import * as V from '../src/core/validators/index.js';
import { ProjectStore } from '../src/infrastructure/project-store.js';
import type { Project, Shot, StylePack } from '../src/core/schema.js';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/** 与测试内其它文件同一套「最小可用风格包」：不需要真风格，只要能渲染 */
const PACK = {
  palette: { primary: '#123456', accent: '#abcdef', neutral: ['#111', '#333', '#777', '#bbb', '#f5f5f5'] },
  type: { families: ['sans-serif'], scale: { title: 0.11, body: 0.05 } },
  motion: { easing: 'power2.out', staggerMs: 120, spring: { stiffness: 170, damping: 14 } },
  layout: { density: 0.3, maxElementsPerShot: 4 },
  effects: { grain: 0.1, vignette: 0.2 },
} as unknown as StylePack;

const SCENE_TEMPLATES = readdirSync(path.join(REPO_ROOT, 'templates', 'scenes'))
  .filter((f) => f.endsWith('.html'))
  .map((f) => f.replace(/\.html$/, ''))
  .sort();

/** canvas 程序清单直接读源码，避免「测试里另写一份清单」再次走散 */
const CANVAS_PROGRAMS = [
  ...readFileSync(path.join(REPO_ROOT, 'templates', 'canvas', 'canvas-programs.js'), 'utf8')
    .matchAll(/^\s*Programs\.(s\d\d)\s*=/gm),
].map((m) => m[1]!);

const NARRATION = '连光都无法逃脱它的引力，质量相当于数百万个太阳。';

let root = '';
let store: ProjectStore;

function projectOf(aspect: '16:9' | '9:16'): Project {
  return {
    meta: {
      id: 'p1', title: '测试片', topic: '测试', aspect,
      durationTier: '0-5', fps: 30, genre: 'science-explainer', assetPolicy: 'auto',
    },
    stage: 'sourcing', directorNotes: [], confirmed: false, materialDecisions: {}, shots: [],
    script: {
      fullText: NARRATION,
      // 重音词声明在**段落**上（schema.ts:196），不是镜上——副行优先取它
      segments: [{ id: 'seg-1', text: NARRATION, emphasis: ['引力'] }],
    },
  } as unknown as Project;
}

function shotOf(template: string, id: string): Shot {
  return {
    id, segmentId: 'seg-1', narration: NARRATION,
    visual: { kind: 'code-scene', template, prompt: 'x', params: { kicker: '事件视界' } },
    zoom: 'MS', camera: 'push-in', transition: 'dissolve', counterpoint: 'metaphor', state: 'pending',
  } as unknown as Shot;
}

async function render(template: string, aspect: '16:9' | '9:16' = '16:9'): Promise<string> {
  // shot id 必须**逐模板唯一**：drawScene 对同一 id 幂等复用已落盘产物，
  // 共用 id 会让第二个模板读到第一个模板的 HTML，测出来的全是假象。
  const id = `sh-${template.replace(/[^a-z0-9]/g, '')}-${aspect.replace(':', '')}`;
  const { file } = await drawScene(store, projectOf(aspect), shotOf(template, id), PACK);
  return fs.readFile(file, 'utf8');
}

beforeAll(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), 'mv-render-'));
  await fs.cp(path.join(REPO_ROOT, 'templates'), path.join(root, 'templates'), { recursive: true });
  store = new ProjectStore(root);
});

afterAll(async () => {
  if (root) await fs.rm(root, { recursive: true, force: true });
});

describe('① 注入链不断：渲染产物里没有「被清成空串」的结构痕迹', () => {
  it('全部场景模板：属性/实参/下标都不为空', async () => {
    const bad: string[] = [];
    for (const tpl of SCENE_TEMPLATES) {
      const html = await render(tpl);
      if (html.includes('data-accent=""')) bad.push(`${tpl}: data-accent=""`);
      if (html.includes('data-beats=""')) bad.push(`${tpl}: data-beats=""`);
      if (/makeStars\(\s*,/.test(html)) bad.push(`${tpl}: makeStars 有空实参`);
      if (html.includes("['']")) bad.push(`${tpl}: 空下标取值`);
    }
    expect(bad, `占位符被清成空串（注入链断裂）：${bad.join(' | ')}`).toEqual([]);
  });

  it('全部场景模板：不留 {{X}}（含系统槽）', async () => {
    const bad: string[] = [];
    for (const tpl of SCENE_TEMPLATES) {
      const left = [...new Set([...(await render(tpl)).matchAll(/\{\{[A-Z_0-9]+\}\}/g)].map((m) => m[0]))];
      if (left.length) bad.push(`${tpl}→${left.join(',')}`);
    }
    expect(bad, `渲染后仍有未填充占位符：${bad.join(' | ')}`).toEqual([]);
  });

  it(`每个 canvas 程序都真被选中（${CANVAS_PROGRAMS.length} 个），且画幅跟随项目`, async () => {
    expect(CANVAS_PROGRAMS.length, 'canvas-programs.js 里应能扫到程序清单').toBeGreaterThan(0);
    for (const aspect of ['16:9', '9:16'] as const) {
      const [w, h] = aspect === '9:16' ? ['1080', '1920'] : ['1920', '1080'];
      for (const prog of CANVAS_PROGRAMS) {
        const html = await render(`canvas:${prog}`, aspect);
        // 程序必须被真实取到：CinemaPrograms[''] 会让 prog.state() 抛错，整镜不绘制
        expect(html, `canvas:${prog} 没取到程序`).toContain(`window.CinemaPrograms['${prog}']`);
        // backing store 跟随画幅：竖屏项目渲出 1920×1080 就是黑边或拉伸
        expect(html, `canvas:${prog} ${aspect} 的 canvas 尺寸不对`).toContain(
          `<canvas width="${w}" height="${h}">`,
        );
        // 星表种子/画幅都要有值，否则 NaN 星表
        expect(html, `canvas:${prog} ${aspect} 的 makeStars 实参不全`).toMatch(
          new RegExp(`CV\\.makeStars\\(\\d+, \\d+, ${w}, ${h}\\)`),
        );
        expect(html, `canvas:${prog} ${aspect} 没有注入 __canvasW/H`)
          .toContain(`window.__canvasW = ${w}`);
        expect(html, `canvas:${prog} ${aspect} 没有注入风格令牌`)
          .toContain('window.__canvasPal = {');
      }
    }
  });

  it('canvas 的 lower-third 两行都有内容（大写/小写参数名不得再走散）', async () => {
    const html = await render('canvas:s01');
    // 取 .lt 里两行的文本：t2=副行、t1=kicker（注意 t1 会被补 class="subject"）
    const t1 = /<div class="t1[^"]*">([^<]*)<\/div>/.exec(html)?.[1] ?? '';
    const t2 = /<div class="t2[^"]*">([^<]*)<\/div>/.exec(html)?.[1] ?? '';
    expect(t1.trim(), 'canvas 的 kicker 没上屏（内容层读了大写 KICKER 而参数是小写 kicker）')
      .toBe('事件视界');
    // 副行取段落声明的重音词；缺声明时**留空是对的**（不编造），所以这里给了声明
    expect(t2.trim(), 'canvas 的副行没取到段落声明的重音词').toBe('引力');
    expect(html).not.toContain('{{');
    expect(html, 'canvas 不得再写死 BLACK HOLE 文案').not.toContain('BLACK HOLE');
  });
});

describe('② 节拍数：声明值不得虚高（V-RHY-006 的唯一数据源）', () => {
  it('data-beats 与 canvas-programs.js 里真实的编排步数一致', async () => {
    const src = readFileSync(path.join(REPO_ROOT, 'templates', 'canvas', 'canvas-programs.js'), 'utf8');
    const bad: string[] = [];
    for (const prog of CANVAS_PROGRAMS) {
      // 取该程序对象体内 tweens 段的 tl.to/fromTo/set/call 次数
      const start = src.indexOf(`Programs.${prog} =`);
      const body = src.slice(start, start + 6000);
      const tw = body.indexOf('tweens');
      const end = tw < 0 ? body.length : Math.min(
        body.length,
        ...[...body.matchAll(/^\s{2}Programs\.s\d\d\s*=/gm)].map((m) => m.index ?? body.length),
      );
      const seg = tw < 0 ? '' : body.slice(tw, end);
      const actual = (seg.match(/\btl\.(to|fromTo|set|call)\(/g) ?? []).length;
      const html = await render(`canvas:${prog}`);
      const declared = Number(/data-beats="(\d+)"/.exec(html)?.[1] ?? NaN);
      if (!Number.isFinite(declared)) { bad.push(`${prog}: data-beats 不是数字`); continue; }
      // 声明值只允许「不少于实测」（补间里可能有条件分支），虚高就是虚报
      if (declared > actual) bad.push(`${prog}: 声明 ${declared} > 实测 ${actual}`);
    }
    expect(bad, `节拍数虚高（V-RHY-006 会被让掉）：${bad.join(' | ')}`).toEqual([]);
  });
});

describe('③ 风格令牌真的下到 canvas（否则 19 个风格渲出同一张画）', () => {
  it('__canvasPal 与风格包调色板一致', async () => {
    const html = await render('canvas:s01');
    const raw = /window\.__canvasPal = (\{.*?\});/.exec(html)?.[1];
    expect(raw, 'canvas 没有注入 __canvasPal').toBeTruthy();
    const pal = JSON.parse(raw!) as { bg: string; accent: string; ink: string; cool: string };
    expect(pal.accent).toBe(PACK.palette.accent);
    expect(pal.cool).toBe(PACK.palette.primary);
    expect(pal.ink).toBe(PACK.palette.neutral[4]);
    expect(pal.bg).toBe(PACK.palette.neutral[0]);
  });

  it('canvas-programs.js 的令牌兜底不是自引用（自引用会渲成透明/黑帧）', () => {
    const src = readFileSync(path.join(REPO_ROOT, 'templates', 'canvas', 'canvas-programs.js'), 'utf8');
    const bad = [...src.matchAll(/var (\w+) = PAL\.(\w+) \|\| (\w+);/g)]
      .filter((m) => m[1] === m[3])
      .map((m) => m[0]);
    expect(bad, `令牌兜底写成了自引用：${bad.join(' | ')}`).toEqual([]);
  });
});

describe('④ 静默清空必须被校验器抓到（V-SCENE-008，canvas 事故的正面教训）', () => {
  // 事故的性质不是「残留 {{X}}」（那有 V-SCENE-007 管），而是「被清成空串」——
  // 产物里毫无痕迹。这条用例证明：缺陷现在会在渲染时留下一条 issue，
  // 而不是等下一轮人肉发现。
  it('模板声明了槽但没给值 → 渲染期出现 V-SCENE-008', async () => {
    const issues: V.Issue[] = [];
    const tpl = readFileSync(
      path.join(REPO_ROOT, 'templates', 'canvas', 'cinema.html'),
      'utf8',
    );
    // 直接打注入器：故意漏掉 SCENE_PROGRAM（结构性槽）与 SUB_LINE（内容槽）
    const unresolved = new Set<string>();
    injectPlaceholders(tpl, { SCENE_ID: 'x', BEATS: '4' }, (s) => s, unresolved);
    expect([...unresolved].sort()).toEqual(expect.arrayContaining(['SCENE_PROGRAM', 'SUB_LINE']));

    issues.push(...V.validateNoSilentEmpty(unresolved, { templateId: 'canvas:s01' }));
    const ids = issues.map((i) => i.id);
    expect(ids, '结构性槽被清空必须报').toContain('V-SCENE-008');
    const structural = issues.find((i) => i.id === 'V-SCENE-008' && i.level === 'error');
    expect(structural?.message, '结构性槽（画幅/程序号/节拍）应判 err').toContain('SCENE_PROGRAM');
    const soft = issues.find((i) => i.id === 'V-SCENE-008' && i.level === 'warn');
    expect(soft?.message, '内容槽留空应判 warn（不逼渲染层编造）').toContain('SUB_LINE');
  });

  it('值给全时不误报：正常 canvas 镜的渲染路径上没有 unresolved 泄漏', async () => {
    // 走真实渲染路径，拿回 drawScene 的 issues——这是唯一能证明
    // 「V-SCENE-008 不会在正常镜上误报」的口径（直接打注入器只能证明注入器本身）。
    const { issues } = await drawScene(
      store, projectOf('16:9'), shotOf('canvas:s01', 'sh-quiet-s01'), PACK,
    );
    const silent = issues.filter((i) => i.id === 'V-SCENE-008');
    expect(
      silent.map((i) => `${i.level}:${i.message}`),
      '正常 canvas 镜不得报 V-SCENE-008',
    ).toEqual([]);
  });

  it('真实渲染 15 个场景模板 + 12 个 canvas 程序：结构槽无一被清空', async () => {
    // 从产物反推：结构槽一旦被清空，产物里必然出现可识别的坏形态。
    // 这条与 ① 互补——① 查产物形态，这里查「校验器口径下 unresolved 是否为空」。
    const structuralHits: string[] = [];
    for (const tpl of [...SCENE_TEMPLATES, ...CANVAS_PROGRAMS.map((p) => `canvas:${p}`)]) {
      const html = await render(tpl);
      for (const slot of V.STRUCTURAL_SLOTS) {
        // 结构槽在产物里不该留下空属性/空实参形态
        if (new RegExp(`data-${slot.toLowerCase()}=""`).test(html)) {
          structuralHits.push(`${tpl}:${slot}`);
        }
      }
    }
    expect(structuralHits, `结构槽被清空：${structuralHits.join(' | ')}`).toEqual([]);
  });

  it('接线守卫：校验器必须真的被 scene-forge 调用（反事实实测的漏洞）', () => {
    // 2026-11-29 反事实实测：把 scene-forge 里那一行 push 注释掉，本文件**仍然 10/10 全绿**——
    // 因为 ④ 的其余两条（「不误报」= 无 issue 就过、「结构槽无空形态」= 查 data-* 形态）
    // 都不依赖校验器有没有被调用。也就是说「接线掉了」这件事此前**没有用例能看见**。
    // 这条是纯字符串守卫（承认它弱），只钉一件事：调用点还在。
    const src = readFileSync(path.join(REPO_ROOT, 'src', 'domain', 'scene-forge.ts'), 'utf8');
    // 只认「非注释行」里的调用：注释掉的那一行文本还在，纯字符串计数会被它骗过（实测过）
    const live = src.split('\n').filter((l) => {
      const t = l.trim();
      return !t.startsWith('//') && !t.startsWith('*') && t.includes('V.validateNoSilentEmpty(unresolved');
    });
    expect(live.length, 'scene-forge 里 V.validateNoSilentEmpty(unresolved) 的**生效**调用点不见了').toBe(1);
  });
});
