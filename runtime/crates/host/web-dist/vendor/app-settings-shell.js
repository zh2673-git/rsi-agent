"use strict";
// ── 设置面板外壳：分组导航 / 就地搜索 / 深链 / 启动对账 ─────────────────────────
//
// 本文件只做「manifest → 界面」这一件事，不碰任何配置读写（那是 app-settings.js 的活）。
// 之所以单独成文件：app-settings.js 已经 1900 行、混着 LLM/工具/技能/记忆/分发五套逻辑，
// 再往里塞导航与搜索，改一处要读全篇。这里四个职责都只依赖 window.RSI_SETTINGS：
//
//   ① 左列分组标题 —— 按 manifest 的 group 相邻比较插入（group 变了才起一个标题）。
//      「相邻比较」而不是「按 group 归并」是刻意的：归并会把 group 顺序写死在这里，
//      而相邻比较的真相只有一条——manifest 里的排列顺序就是界面顺序。
//   ② 搜索 —— 扁平索引（页签 7 条 + 字段 58 条），两层打分，同分按 manifest 顺序。
//   ③ 深链 —— #/settings/<tab>/<anchor>，与能力总览的跳转共用 openSetting 一条路。
//   ④ 启动对账 —— manifest 与 DOM 不符只在 console.error 报出，绝不阻断 UI：
//      配置面板是「用户要改东西」的地方，宁可导航少一个标题，也不能整页白屏。
//
// 与 Cherry Studio 的差别（有意为之）：那边搜索是 fuzzysort + 四层权重 + 焦点重试，
// 这边只做「完全相等 / 前缀 / 子串」三层 + 拼音首字母。设置项一共 65 条，
// 再细的权重分不出来，只会让「为什么这条排前面」变成一件需要读代码才能回答的事。

const SHELL_TABS = window.RSI_SETTINGS || [];
const SHELL_GROUP = {};
SHELL_TABS.forEach((s) => { SHELL_GROUP[s.tab] = s.group || null; });

// ── ① 左列分组标题 ──────────────────────────────────────────────────────────
// 走 DOM 顺序而不是 manifest 顺序：两边不一致时（对账会报错）至少导航不串行。
(function shellBuildRailGroups() {
  const rail = $("set-rail");
  if (!rail || !SHELL_TABS.length) return;
  const btns = [...rail.querySelectorAll("button[data-tab]")];
  let last;
  btns.forEach((b) => {
    const g = SHELL_GROUP[b.dataset.tab] ?? null;
    if (g !== last) {
      const title = window.rsiGroupTitle ? window.rsiGroupTitle(g) : "";
      if (title) {
        const h = document.createElement("div");
        h.className = "set-grp";
        h.textContent = title;
        rail.insertBefore(h, b);
      }
    }
    last = g;
  });
})();

// ── ①-b 标签副标题与面板顶部提示卡：干什么用 + 什么时候来 ────────────────────
(function shellDecorateGuides() {
  SHELL_TABS.forEach((s) => {
    if (s.sub) {
      const btn = document.querySelector(`#set-rail button[data-tab="${s.tab}"]`);
      if (btn && !btn.querySelector(".set-tab-txt")) {
        const label = btn.querySelector("span");
        const box = document.createElement("div");
        box.className = "set-tab-txt";
        if (label) {
          btn.insertBefore(box, label);
          box.appendChild(label);
        } else {
          box.innerHTML = `<span>${esc(s.title)}</span>`;
          btn.appendChild(box);
        }
        const small = document.createElement("small");
        small.className = "set-tab-sub";
        small.textContent = s.sub;
        box.appendChild(small);
        btn.title = `${s.title}｜${s.sub}${s.when ? "：" + s.when : ""}`;
      }
    }
    const panel = document.getElementById("tab-" + s.tab);
    if (panel && s.guide && !panel.querySelector(":scope > .set-guide-card")) {
      const card = document.createElement("div");
      card.className = "set-guide-card";
      card.innerHTML = `<b>${esc(s.title)}</b><span>${esc(s.guide)}</span>`;
      panel.insertBefore(card, panel.firstChild);
    }
  });
})();

// ── ② 搜索索引 ──────────────────────────────────────────────────────────────
// order 就是 manifest 里的出现顺序：同分时靠它决定先后（稳定、可预测、可解释）。
const SHELL_IDX = [];
SHELL_TABS.forEach((s) => {
  SHELL_IDX.push({
    order: SHELL_IDX.length, tab: s.tab, tabTitle: s.title, anchor: null,
    group: s.group || null,
    label: s.title, aliases: s.aliases || [],
  });
  (s.fields || []).forEach((f) => {
    SHELL_IDX.push({
      order: SHELL_IDX.length, tab: s.tab, tabTitle: s.title, anchor: f.anchor,
      group: s.group || null,
      label: f.label,
      // 页签标题也进别名：搜「记忆」时该页的字段要一起出来，而不是只剩一条页签行。
      aliases: (f.aliases || []).concat([s.title]),
    });
  });
});

function shellNorm(s) {
  return String(s == null ? "" : s).toLowerCase().replace(/\s+/g, " ").trim();
}
function shellPy(s) {
  // 拼音表缺失（app-pinyin.js 没加载）时返回空串：搜索退回纯文本，不报错。
  return typeof window.rsiPinyinInitials === "function" ? shellPyOf(s) : "";
}
function shellPyOf(s) {
  try { return shellNorm(window.rsiPinyinInitials(s)); } catch (e) { return ""; }
}

// 标题层：完全相等 300 / 前缀 250 / 子串 200。拼音走同一层、各低 10 分——
// 打字比打拼音更「确定」，同分时让真·标题命中排前面。
function shellTitleScore(q, qp, text) {
  const n = shellNorm(text);
  if (!n) return 0;
  if (n === q) return 300;
  if (n.startsWith(q)) return 250;
  if (n.indexOf(q) >= 0) return 200;
  if (!qp) return 0;
  const p = shellPy(n);
  if (!p) return 0;
  if (p === qp) return 290;
  if (p.startsWith(qp)) return 240;
  if (p.indexOf(qp) >= 0) return 190;
  return 0;
}

// 别名层一律 150（拼音 140）：别名是「用户嘴里的叫法」，不是标题本身，
// 不该因为它恰好完全相等就盖过一条标题前缀命中。层内不再细分，同分交给 manifest 顺序。
function shellAliasScore(q, qp, list) {
  for (const a of list) {
    const n = shellNorm(a);
    if (n && n.indexOf(q) >= 0) return 150;
  }
  if (!qp) return 0;
  for (const a of list) {
    const p = shellPy(a);
    if (p && p.indexOf(qp) >= 0) return 140;
  }
  return 0;
}

function shellSearch(q) {
  const nq = shellNorm(q);
  if (!nq) return [];
  const pq = shellPy(nq);
  const out = [];
  for (const it of SHELL_IDX) {
    const s = Math.max(shellTitleScore(nq, pq, it.label), shellAliasScore(nq, pq, it.aliases));
    if (s > 0) out.push({ it, s });
  }
  out.sort((a, b) => b.s - a.s || a.it.order - b.it.order);
  return out.slice(0, 12);
}

// ── ③ 打开 / 跳转 / 高亮 ────────────────────────────────────────────────────
// 所有「跳到某个设置项」的路径都收敛到这一个函数：总览行、搜索结果、深链。
// 页签切换本身不在这里实现——点击导航按钮，复用 app-settings.js 既有那段逻辑，
// 免得出现「两处各自记当前页签」的状态不同步。
function shellOpen(tab, anchor, opts) {
  const rail = $("set-rail");
  if (!rail) return false;
  const btn = [...rail.querySelectorAll("button[data-tab]")].find((b) => b.dataset.tab === tab);
  if (!btn) {
    console.error("[settings] manifest 里的页签在导航里找不到按钮: " + tab);
    return false;
  }
  const dr = $("drawer");
  // 没开抽屉时走 gear 的点击（它会顺带 loadConfig/loadSkills/loadMemory），
  // 这样深链进来看到的是有数据的面板，而不是一堆空输入框。
  if (dr && !dr.classList.contains("open") && $("gear")) $("gear").click();
  btn.click();
  if (anchor) shellReveal(anchor);
  if (!opts || opts.hash !== false) shellSetHash(tab, anchor);
  return true;
}

function shellReveal(anchor) {
  const t = document.getElementById(anchor);
  if (!t) {
    console.error("[settings] manifest 里的锚点在页面里不存在: " + anchor);
    return false;
  }
  // 目标在折叠区里（LLM 的三区 poolhead）：先展开，否则 scrollIntoView 落在 0 高度上，
  // 用户看到的是一条「跳了但什么都没发生」的滚动。折叠可能是多层的（路由组嵌在「文本模型」
  // 里），所以要逐层向上展开——只处理第一层，外层收起时仍会落到 0 高度。
  for (let body = t.closest(".poolbody"); body; ) {
    if (body.hidden) {
      const head = body.previousElementSibling;
      if (head && head.classList.contains("collapsible")) head.click();
    }
    const up = body.parentElement;
    body = up ? up.closest(".poolbody") : null;
  }
  const box = t.closest(".field") || t;
  requestAnimationFrame(() => {
    t.scrollIntoView({ block: "center", behavior: "smooth" });
    box.classList.remove("set-flash");
    void box.offsetWidth; // 强制重排：同名 animation 不重排就不会重放
    box.classList.add("set-flash");
    setTimeout(() => box.classList.remove("set-flash"), 1400);
    // 目标所在区域可能是懒渲染的（路由组列表要调 CLI，约 2 秒后才填满，一次长高 480px），
    // 先滚到位之后内容才长高，会把目标重新顶出视口。所以整个懒渲染窗口内都要盯着：
    // 只在「目标不可见」时补滚，用户一动手（滚轮/按键/点击/触摸）就彻底放手。
    let tries = 0;
    let stopped = false;
    const stop = () => { stopped = true; };
    ["wheel", "keydown", "mousedown", "touchstart"].forEach((ev) =>
      addEventListener(ev, stop, { passive: true, once: true }));
    const settle = () => {
      if (stopped || !t.isConnected) return;
      const r = t.getBoundingClientRect();
      if (r.height === 0 || r.top < 0 || r.bottom > innerHeight) {
        t.scrollIntoView({ block: "center", behavior: "smooth" });
      }
      if (tries++ < 12) setTimeout(settle, 500);
    };
    setTimeout(settle, 500);
  });
  return true;
}

// 深链 #/settings/<tab>/<anchor>。用 replaceState 而不是赋值 location.hash：
// 赋值会触发 hashchange（回到自己），也会把「打开设置」塞进浏览器后退栈——
// 用户按后退想回上一页，结果只是关掉搜索，这是最烦的一类交互。
const SHELL_HASH_RE = /^#\/settings\/([a-z0-9_-]+)(?:\/([A-Za-z0-9_.-]+))?$/;

function shellParseHash(h) {
  const m = SHELL_HASH_RE.exec(h || "");
  return m ? { tab: m[1], anchor: m[2] || null } : null;
}

function shellSetHash(tab, anchor) {
  const want = "#/settings/" + tab + (anchor ? "/" + anchor : "");
  if (location.hash === want) return;
  try { history.replaceState(null, "", want); } catch (e) { /* file:// 等场景退化为不写 */ }
}

function shellFromHash() {
  const h = shellParseHash(location.hash);
  if (h) shellOpen(h.tab, h.anchor, { hash: false });
}

window.addEventListener("hashchange", () => {
  const h = shellParseHash(location.hash);
  // 只有「指向设置」的 hash 才接管；别的 hash 是全站其它地方的事，这里不碰。
  if (h) shellOpen(h.tab, h.anchor, { hash: false });
});

// ── 搜索条 ──────────────────────────────────────────────────────────────────
let shellSel = -1;

function shellCols(show) {
  const c = document.querySelector(".dcols");
  if (c) c.hidden = !show;
}

function shellRenderHits(q) {
  const box = $("set-hits");
  if (!box) return;
  const nq = shellNorm(q);
  if (!nq) {
    box.hidden = true;
    box.innerHTML = "";
    shellSel = -1;
    shellCols(true);
    return;
  }
  const rows = shellSearch(nq);
  box.hidden = false;
  shellCols(false); // 搜索期间把两列收起来：结果就是这一页的内容
  if (!rows.length) {
    shellSel = -1;
    box.innerHTML = `<p class="set-none">没有匹配「${esc(q)}」的设置项。<br>` +
      `可以试：模型 / 密钥 / 压缩 / 超时，或拼音首字母（mx = 模型）。</p>`;
    return;
  }
  if (shellSel >= rows.length) shellSel = -1;
  box.innerHTML = rows.map((r, i) => {
    const it = r.it;
    // 页签行：小标写「它在导航的哪一组」（字段行的 tail 已含页签名，再标组名是三重冗余）。
    // 字段行：尾巴写「页签 · 锚点」，不写组名。
    // 曾经的 bug：页签行的 tail 取 tabTitle，而页签行的 label 就是 tabTitle —— 渲染成「分发分发」。
    const g = !it.anchor && it.group
      ? `<span class="set-hit-g">${esc(window.rsiGroupTitle ? window.rsiGroupTitle(it.group) : it.group)}</span>`
      : "";
    const tail = it.anchor ? `${it.tabTitle} · ${it.anchor}` : "";
    return `<button class="set-hit${i === shellSel ? " sel" : ""}" data-tab="${esc(it.tab)}"` +
      (it.anchor ? ` data-anchor="${esc(it.anchor)}"` : "") + `>` +
      g + `<span class="set-hit-t">${esc(it.label)}</span>` +
      `<span class="set-hit-a">${esc(tail)}</span></button>`;
  }).join("");
}

function shellSearchOpen() {
  const bar = $("set-search");
  const inp = $("set-q");
  if (!bar || !inp) return;
  bar.hidden = false;
  inp.focus();
  inp.select();
  shellRenderHits(inp.value);
}

function shellSearchClose() {
  const bar = $("set-search");
  const box = $("set-hits");
  const inp = $("set-q");
  if (bar) bar.hidden = true;
  if (box) { box.hidden = true; box.innerHTML = ""; }
  if (inp) inp.value = "";
  shellSel = -1;
  shellCols(true);
}

(function shellBindSearch() {
  const open = $("set-search-open");
  const inp = $("set-q");
  const clr = $("set-q-clear");
  const box = $("set-hits");
  if (open) open.onclick = shellSearchOpen;
  if (clr) clr.onclick = shellSearchClose;
  if (inp) {
    inp.addEventListener("input", () => { shellSel = -1; shellRenderHits(inp.value); });
    inp.addEventListener("keydown", (e) => {
      const rows = [...(box ? box.querySelectorAll(".set-hit") : [])];
      if (e.key === "Escape") { e.preventDefault(); shellSearchClose(); }
      else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        if (!rows.length) return;
        e.preventDefault();
        shellSel = e.key === "ArrowDown"
          ? (shellSel + 1) % rows.length
          : (shellSel <= 0 ? rows.length - 1 : shellSel - 1);
        rows.forEach((r, i) => r.classList.toggle("sel", i === shellSel));
        rows[shellSel].scrollIntoView({ block: "nearest" });
      } else if (e.key === "Enter") {
        e.preventDefault();
        const pick = rows[shellSel >= 0 ? shellSel : 0];
        if (pick) pick.click();
      }
    });
  }
  if (box) {
    box.addEventListener("click", (e) => {
      const hit = e.target.closest(".set-hit");
      if (!hit) return;
      shellSearchClose();
      shellOpen(hit.dataset.tab, hit.dataset.anchor || null);
    });
  }
  // 斜杠快捷键：只在抽屉打开、且焦点不在输入框里时接管（否则会抢走打字的 /）。
  document.addEventListener("keydown", (e) => {
    if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey) return;
    const dr = $("drawer");
    if (!dr || !dr.classList.contains("open")) return;
    const tag = (document.activeElement && document.activeElement.tagName) || "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    e.preventDefault();
    shellSearchOpen();
  });
})();

// 关抽屉时把设置深链撤掉：否则再点一次 gear 会「打开又立刻跳走」的错觉。
(function shellBindClose() {
  const btn = $("dclose");
  if (!btn) return;
  const prev = btn.onclick;
  btn.onclick = function (e) {
    if (typeof prev === "function") prev.call(this, e);
    shellSearchClose();
    if (shellParseHash(location.hash)) {
      try { history.replaceState(null, "", location.pathname + location.search); } catch (err) { /* 忽略 */ }
    }
  };
})();

// ── ④ 启动对账 ──────────────────────────────────────────────────────────────
// manifest / 导航按钮 / 面板容器 / 锚点四者互为证据。只在 console.error 报，
// 不抛异常、不禁用界面：漂移的代价应该是「搜索少一条」，不是「设置打不开」。
// pytest 侧有 tests/test_settings_manifest.py 做同样的对账（静态、可在 CI 跑）。
function shellAudit() {
  const problems = [];
  const rail = $("set-rail");
  const domTabs = rail ? [...rail.querySelectorAll("button[data-tab]")].map((b) => b.dataset.tab) : [];
  const manTabs = SHELL_TABS.map((s) => s.tab);
  manTabs.forEach((t) => { if (domTabs.indexOf(t) < 0) problems.push("manifest 有页签 " + t + "，导航里没有按钮"); });
  domTabs.forEach((t) => { if (manTabs.indexOf(t) < 0) problems.push("导航里有按钮 " + t + "，manifest 没登记"); });
  if (domTabs.join(",") !== manTabs.join(",")) {
    problems.push("页签顺序不一致 DOM=[" + domTabs.join(",") + "] manifest=[" + manTabs.join(",") + "]");
  }
  SHELL_TABS.forEach((s) => {
    if (!document.getElementById("tab-" + s.tab)) problems.push("缺面板容器 #tab-" + s.tab);
    (s.fields || []).forEach((f) => {
      if (!document.getElementById(f.anchor)) problems.push("缺锚点 #" + f.anchor + "（" + s.tab + " / " + f.label + "）");
    });
  });
  problems.forEach((p) => console.error("[settings-manifest] " + p));
  return problems;
}

// 对外只暴露两个入口：别的脚本（总览跳转、未来的快捷键）都用它们，
// 不直接去点 DOM 按钮——那样每加一条跳转路径就多一处要跟着改。
window.rsiOpenSetting = shellOpen;
window.rsiSettingsAudit = shellAudit;

// ── ⑤ 能力总览：列与行由 manifest 派生 ──────────────────────────────────────
// 概览是「一眼看清 + 一步到位」的目录：列 = 分组，行 = 该组的页签/区块。
// 手写三列（你决定的 / 它带的牌 / 它记得的事）与 manifest 的五组对不上，
// 加页签时导航会长、概览不会——同一件事两份数据，迟早不一致。
// 值不在这一层填：ov-* 的文本由 app-settings.js 的 renderOverview() 写入（数据只在它手里）。
// 这里只保证「壳」存在，所以 shell 加载先后都不影响数值。
function shellRenderOverview() {
  const box = $("ov-cols");
  if (!box || !SHELL_TABS.length) return false;
  const groups = window.RSI_SETTINGS_GROUPS || [];
  const byGroup = new Map();
  SHELL_TABS.forEach((s) => {
    const g = s.group || "";
    if (!byGroup.has(g)) byGroup.set(g, []);
    byGroup.get(g).push(s);
  });
  // 列序 = 分组声明顺序；没登记的分组（group 为 null 或拼错）补在末尾，
  // 而不是静默丢弃——概览少一列比多一列更难发现。
  const order = groups.map((g) => g.key).filter((k) => byGroup.has(k));
  byGroup.forEach((_, k) => { if (order.indexOf(k) < 0) order.push(k); });
  const titleOf = (k) => {
    const hit = groups.find((g) => g.key === k);
    if (hit) return hit.title;
    return k || "其它";
  };
  box.innerHTML = order.map((k) => {
    const rows = byGroup.get(k).flatMap((s) => (s.summary || []).map((r) => {
      // 图标是纯数据（manifest 的 summary[].icon）。壳只留一个 data-ico 空位，
      // 不查 ICONS 表——查表等于让壳先于 app-settings.js 知道品牌色，那正是
      // 「壳只保证壳存在」要避免的重复。图形由 window.RSI_FILL_ICONS 填。
      const gi = r.icon ? `<span class="ov-i" data-ico="${esc(r.icon)}" aria-hidden="true"></span>` : "";
      return `<button class="ov-row" data-tab="${esc(s.tab)}" data-anchor="${esc(r.anchor || "")}">` +
        `<span class="ov-k">${gi}${esc(r.label)}</span>` +
        `<span class="ov-v" id="${esc(r.id)}">—</span></button>`;
    }));
    return `<div class="ov-col"><div class="ov-h">${esc(titleOf(k))}</div>${rows.join("")}</div>`;
  }).join("");
  // 空位已铺好，交给持有 ICONS 表的一方补图形（钩子不存在就只显示文字）。
  if (typeof window.RSI_FILL_ICONS === "function") window.RSI_FILL_ICONS(box);
  return true;
}

// 概览行点击：data-tab + data-anchor（能落到具体字段），与搜索结果同一条路径。
// 用事件委托而不是给每行绑：行是 shellRenderOverview 每次重铺的，逐行绑会随重铺漏绑。
document.addEventListener("click", (e) => {
  const row = e.target.closest && e.target.closest(".ov-row");
  if (!row || !row.dataset.tab) return;
  shellOpen(row.dataset.tab, row.dataset.anchor || null);
});

shellRenderOverview();

shellAudit();
shellFromHash();
