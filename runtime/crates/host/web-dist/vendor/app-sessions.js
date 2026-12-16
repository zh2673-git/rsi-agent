// ── Q8 会话树（左栏首位，只读视图）+ 主区多窗格（chat 与预览并排）─────────────
// 会话树：数据唯一来源是 GET /api/sessions（本机 + 注册实例；离线实例 sessions 恒为空）。
// 本文件只读——不写 board.json、不建实例、不碰 #board-sections（app-board.js 每 20 秒
// 会把它的 innerHTML 整段重建，挂进去的节点会被清掉）。挂载点 #session-tree 是侧栏里
// #board-sections 的前一个兄弟，由 index.html 的 Q8 补丁放入。
// 多窗格：#btn-dock 开关 #dock + #pane-split；文本预览改路由到停靠栏（非文本仍走
// openWsFile 的原逻辑：html/图片/pdf 新标签，其余下载）。
"use strict";

const STREE_TICK_MS = 20000;
let streeData = [];                  // 最近一次 /api/sessions 的 instances 数组
let streeMeta = Object.create(null); // name -> /api/instances 条目（只取 url / stopped）
let streeSeq = 0;                    // 请求时序令牌：慢响应作废，不覆盖新结果
let streeBad = "";                   // 最近一次拉取的错误信息（非空时写进空态）

// 相对时间：updated_at 是毫秒时间戳（后端 both 索引与 trace 都按 ms 给）。
function streeAgo(ms) {
  const t = Number(ms) || 0;
  if (!t) return "";
  const d = Date.now() - t;
  if (d < 60000) return "刚刚";
  if (d < 3600000) return Math.floor(d / 60000) + " 分钟前";
  if (d < 86400000) return Math.floor(d / 3600000) + " 小时前";
  return Math.floor(d / 86400000) + " 天前";
}

// 工作区只显示最后一段（完整路径放 title），侧栏只有 264px。
function streeWsLabel(ws) {
  const t = String(ws || "").replace(/[\\/]+$/, "");
  if (!t) return "未登记工作区";
  const parts = t.split(/[\\/]/);
  return parts[parts.length - 1] || t;
}

// 徽章口径与 app-settings.js::renderInstList 一致（在线=ok 点实；离线=warn/faint 空点）。
function streeBadge(online, stopped) {
  return online
    ? `<span class="stree-badge stree-on">${ICO.dotOn} 在线</span>`
    : `<span class="stree-badge stree-off">${ICO.dot} ${stopped ? "已手动停止" : "离线"}</span>`;
}

// 「工作区 → 实例 → 会话」三级收成两层：工作区分组里直接列会话；同组有多个实例
// 或有非本机实例时，会话前先插一行实例名 + 状态徽章。
function streeGroups(list) {
  const out = [];
  const byKey = Object.create(null);
  for (const raw of list || []) {
    if (!raw) continue;
    const it = {
      name: raw.name || "",
      workspace: raw.workspace || "",
      local: !!raw.local,
      online: !!raw.online,
      sessions: Array.isArray(raw.sessions) ? raw.sessions : [],
    };
    const ws = it.workspace || (it.local ? "本机" : it.name);
    let g = byKey[ws];
    if (!g) {
      g = { ws, label: streeWsLabel(ws), items: [], online: false, stopped: false };
      byKey[ws] = g;
      out.push(g); // 后端本机在前 → 首次出现顺序天然把本机组排最前
    }
    g.items.push(it);
    if (it.online) g.online = true;
  }
  for (const g of out) {
    g.stopped = g.items.every((i) => !i.online && !!(streeMeta[i.name] || {}).stopped);
  }
  return out;
}

// 单条会话：标题（无标题回落 id）+ 相对时间；本机行点击切换车道（switchSession），
// 其它在线实例的会话点击打开该实例的页面；离线行不可点。
function streeRow(it, s) {
  const row = document.createElement("div");
  const local = !!it.local;
  const on = !!it.online;
  const active = local && s.id === session;
  row.className = "stree-row" + (on ? "" : " off") + (active ? " active" : "");
  const tip = (it.name ? it.name + " · " : "") + (s.id || "") + (s.event_count ? " · " + s.event_count + " 条事件" : "");
  row.title = tip;
  const nm = document.createElement("span");
  nm.className = "stree-name";
  nm.textContent = s.title || s.id || "(未命名)";
  const meta = document.createElement("span");
  meta.className = "stree-meta";
  meta.textContent = streeAgo(s.updated_at);
  row.appendChild(nm);
  row.appendChild(meta);
  if (on) {
    row.onclick = () => {
      try {
        if (local) {
          if (s.id && s.id !== session) switchSession(s.id);
        } else {
          const u = (streeMeta[it.name] || {}).url;
          if (u) window.open(u, "_blank");
        }
      } catch (e) {
        setStatus("打开会话失败: " + (e && e.message ? e.message : e));
      }
    };
  }
  return row;
}

// ── L7：会话树折叠（默认折叠）───────────────────────────────────────────────
// 会话树是只读视图，此前摊在左栏首位却「没什么用」——默认折成一行标题
// （彩色图标 + 计数 + 折叠钮），想看时点开。状态记 localStorage，缺省折叠。
const STREE_OPEN_KEY = "ra.streeopen";
let streeOpen = false;
try { streeOpen = localStorage.getItem(STREE_OPEN_KEY) === "1"; } catch { streeOpen = false; }
function setStreeOpen(v) {
  streeOpen = !!v;
  try { localStorage.setItem(STREE_OPEN_KEY, streeOpen ? "1" : "0"); } catch { /* 隐私模式：忽略 */ }
}

function renderSessionTree() {
  const box = $("session-tree");
  if (!box) return;
  try {
    box.textContent = "";
    const head = document.createElement("div");
    head.className = "stree-head" + (streeOpen ? "" : " shut");
    head.title = streeOpen ? "收起会话树" : "展开会话树";
    head.innerHTML = `<span class="stree-ico">${ICO.message}</span><span class="stree-title">会话</span><span class="stree-count"></span><span class="stree-chev"></span>`;
    head.onclick = () => { setStreeOpen(!streeOpen); renderSessionTree(); };
    box.appendChild(head);
    const groups = streeGroups(streeData);
    let n = 0;
    for (const g of groups) for (const it of g.items) n += (it.sessions || []).length;
    // 计数在折叠早退前就算好：折叠态也看得到总条数，点开才知道是什么。
    const c = box.querySelector(".stree-count");
    if (c) c.textContent = n ? String(n) : "";
    if (!streeOpen) return;   // L7：折叠 = 只留标题行，不铺开任何一条会话
    let shown = 0;
    for (const g of groups) {
      const wrap = document.createElement("div");
      wrap.className = "stree-group" + (g.online ? "" : " off");
      const gh = document.createElement("div");
      gh.className = "stree-ws";
      gh.title = g.ws || "";
      gh.innerHTML = `<span class="stree-ws-name">${esc(g.label)}</span>` + (g.online ? "" : streeBadge(false, g.stopped));
      const body = document.createElement("div");
      body.className = "stree-body";
      for (const it of g.items) {
        if (g.items.length > 1 || !it.local) {
          const ih = document.createElement("div");
          ih.className = "stree-inst" + (it.online ? "" : " off");
          const stopped = !!(streeMeta[it.name] || {}).stopped;
          ih.innerHTML = `<span class="stree-inst-name">${esc(it.local ? "本机" : (it.name || "?"))}</span>` + streeBadge(!!it.online, stopped);
          body.appendChild(ih);
        }
        const rows = it.sessions || [];
        if (!rows.length) {
          const em = document.createElement("div");
          em.className = "stree-empty";
          em.textContent = it.online ? "暂无会话" : "离线（列表不可用）";
          body.appendChild(em);
          continue;
        }
        for (const s of rows) {
          body.appendChild(streeRow(it, s));
          shown++;
        }
      }
      wrap.appendChild(gh);
      wrap.appendChild(body);
      box.appendChild(wrap);
    }
    if (!shown) {
      const em = document.createElement("div");
      em.className = "stree-empty";
      em.textContent = streeBad ? "会话列表暂不可用（" + streeBad + "）" : "暂无会话";
      box.appendChild(em);
    }
  } catch (e) {
    // 会话树只是只读视图：渲染失败不能打断对话主流程
    try { setStatus("会话树渲染失败: " + (e && e.message ? e.message : e)); } catch (_) {}
  }
}

async function refreshSessionTree() {
  const box = $("session-tree");
  if (!box) return;
  const seq = ++streeSeq;
  let list = [];
  let bad = "";
  try {
    const v = await api("GET", "/api/sessions");
    list = Array.isArray(v.instances) ? v.instances : [];
  } catch (e) {
    bad = e && e.message ? String(e.message) : "请求失败";
  }
  // /api/instances 只用来补 url / stopped（离线实例的会话列表为空，但「已手动停止」
  // 与离线两种徽章要分得开；这个接口挂了不影响树本身）。
  let meta = Object.create(null);
  try {
    const m = await api("GET", "/api/instances");
    for (const it of (m.instances || [])) {
      if (it && it.name) meta[it.name] = it;
    }
  } catch (_) {}
  if (seq !== streeSeq) return; // 已有更新的请求，本次结果作废
  streeData = list;
  streeMeta = meta;
  streeBad = bad;
  renderSessionTree();
}

function streeTick() {
  if (document.visibilityState && document.visibilityState !== "visible") return;
  refreshSessionTree();
}

// ── 主区多窗格：chat(#stream) + 分隔条(#pane-split) + 停靠预览(#dock) ─────────
let dockSeq = 0;
let dockLastPath = "";
// 原浮层预览（app-files.js 的函数声明）先记下来：停靠栏关着时仍走它（Monaco 也在那条链上）。
let dockPrevPreview = (typeof previewTextFile === "function") ? previewTextFile : null;

function dockSetOpen(open) {
  const d = $("dock"), sp = $("pane-split"), btn = $("btn-dock");
  if (!d || !sp) return;
  d.hidden = !open;
  sp.hidden = !open;
  if (btn) btn.classList.toggle("on", !!open);
}

function dockShowFile(path) {
  const d = $("dock");
  if (!d || d.hidden || !path) return;
  const seq = ++dockSeq;
  dockLastPath = path;
  const titleEl = $("dock-title"), body = $("dock-body");
  if (titleEl) titleEl.textContent = path;
  if (body) body.innerHTML = '<div class="stree-empty">加载中…</div>';
  fetch(filesUrl(path)).then((r) => {
    if (!r.ok) throw new Error("HTTP " + r.status);
    return r.text();
  }).then((text) => {
    if (seq !== dockSeq) return; // 慢响应作废
    const ext = (path.includes(".") ? path.split(".").pop() : "").toLowerCase();
    if (!body) return;
    // 停靠栏只做纯文本 / Markdown：Monaco 自动布局会跟拖拽抢重排，代码高亮仍留给浮层
    body.innerHTML = (ext === "md" || ext === "markdown") ? md(text) : `<pre>${esc(text)}</pre>`;
    body.scrollTop = 0;
  }).catch((e) => {
    if (seq !== dockSeq) return;
    const msg = e && e.message ? e.message : String(e);
    if (body) body.innerHTML = `<div class="stree-empty">预览失败: ${esc(msg)}</div>`;
    setStatus("文件预览失败: " + msg);
  });
}

function dockToggle() {
  const d = $("dock");
  if (!d) return;
  if (d.hidden) {
    dockSetOpen(true);
    if (dockLastPath) dockShowFile(dockLastPath);
    else {
      const body = $("dock-body");
      if (body) body.innerHTML = '<div class="stree-empty">点文件树或产物卡里的文本文件，就在这栏预览；拖左侧分隔条改宽度。</div>';
    }
  } else {
    dockSetOpen(false);
  }
}

// 分隔条拖拽：宽度 = 工作区右边界到指针的距离，夹在 280px .. 工作区 70% 之间。
function dockBindSplit() {
  const sp = $("pane-split"), wa = $("workarea"), d = $("dock");
  if (!sp || !wa || !d) return;
  let dragging = false;
  const move = (ev) => {
    if (!dragging) return;
    const r = wa.getBoundingClientRect();
    const max = Math.max(280, Math.floor(r.width * 0.7));
    let w = Math.round(r.right - ev.clientX);
    if (w < 280) w = 280;
    if (w > max) w = max;
    d.style.flexBasis = w + "px";
    ev.preventDefault();
  };
  const up = () => {
    if (!dragging) return;
    dragging = false;
    document.body.style.cursor = "";
  };
  sp.addEventListener("pointerdown", (ev) => {
    dragging = true;
    document.body.style.cursor = "col-resize";
    ev.preventDefault();
  });
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", up);
  window.addEventListener("pointercancel", up);
}

// 接管 previewTextFile：停靠栏开着 → 停靠栏渲染；关着 → 原浮层（并把返回值透传）。
// openWsFile 是调用时解析 previewTextFile 的，所以这里换掉后文件树/产物卡都自动走新路由。
if (dockPrevPreview) {
  previewTextFile = function (path, ext) {
    const d = $("dock");
    if (d && !d.hidden) {
      dockShowFile(path);
      return undefined;
    }
    return dockPrevPreview(path, ext);
  };
}

// 切换车道后重画会话树（高亮跟着当前 session 走；不等 20 秒的定时刷新）。
(function streeWrapSwitch() {
  const prev = switchSession;
  if (typeof prev !== "function") return;
  switchSession = function (sid) {
    const r = prev(sid);
    try { renderSessionTree(); } catch (_) {}
    return r;
  };
})();

(function initSessionsAndDock() {
  const btn = $("btn-dock"), close = $("dock-close");
  if (btn) btn.onclick = dockToggle;
  if (close) close.onclick = () => dockSetOpen(false);
  dockBindSplit();
  refreshSessionTree();
  setInterval(streeTick, STREE_TICK_MS);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refreshSessionTree();
  });
})();
