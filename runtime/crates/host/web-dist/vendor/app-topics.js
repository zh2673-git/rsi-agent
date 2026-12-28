/* 子话题（/side 旁聊、Fork 分叉、关闭/重开、非破坏归档）与 Needs You 统一审批中心。
   整文件 IIFE 包裹，零顶层词法绑定泄漏。 */
(() => {
  "use strict";

  function esc(v) {
    return String(v == null ? "" : v).replace(/[&<>"']/g, (ch) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[ch]));
  }

  function curSid() {
    try { if (typeof session === "string" && session) return session; } catch (_) {}
    return "main";
  }

  function takeChars(str, n) {
    return Array.from(String(str || "")).slice(0, n).join("");
  }

  function notify(text, isErr) {
    const msg = String(text == null ? "" : text);
    try {
      if (typeof window.RSI_toast === "function") { window.RSI_toast(msg, !!isErr); return; }
    } catch (_) {}
    try {
      const item = document.createElement("div");
      item.className = "tp-fallback-toast" + (isErr ? " err" : "");
      item.textContent = msg;
      document.body.appendChild(item);
      setTimeout(() => { try { item.remove(); } catch (_) {} }, isErr ? 6500 : 3800);
    } catch (_) {}
  }

  function errMessage(data, status) {
    if (data && data.error) {
      if (typeof data.error === "string") return data.error;
      return data.error.message || data.error.code || JSON.stringify(data.error);
    }
    return "HTTP " + status;
  }

  async function apiJSON(url, method, body) {
    const opts = { method: method || "GET", cache: "no-store" };
    if (body !== undefined) {
      opts.headers = { "Content-Type": "application/json" };
      opts.body = JSON.stringify(body);
    }
    const r = await fetch(url, opts);
    let data = null;
    try { data = await r.json(); } catch (_) {}
    if (!r.ok || (data && data.ok === false)) throw new Error(errMessage(data, r.status));
    return data || {};
  }

  function switchTo(sid) {
    if (!sid) return;
    try {
      if (typeof window.switchSession === "function") window.switchSession(sid);
    } catch (e) {
      notify("切换会话失败：" + (e && e.message ? e.message : e), true);
    }
  }

  function goChatBackground(sid, text) {
    try {
      Promise.resolve(fetch("/api/chat", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ session_id: sid, message: text }),
      })).catch(() => {});
    } catch (_) {}
  }

  function refreshNeedsBadge() {
    try {
      if (typeof window.RSI_RefreshNeedsBadge === "function") window.RSI_RefreshNeedsBadge();
    } catch (_) {}
  }

  // ── 时间格式化 ─────────────────────────────────────────────
  function toMs(ts) {
    if (typeof ts === "number" && isFinite(ts) && ts > 0) return ts < 1e12 ? ts * 1000 : ts;
    if (typeof ts === "string" && ts.trim()) {
      const n = Number(ts);
      if (isFinite(n) && n > 0) return n < 1e12 ? n * 1000 : n;
      const p = Date.parse(ts);
      if (!isNaN(p)) return p;
    }
    return 0;
  }

  function relTime(ts) {
    const ms = toMs(ts);
    if (!ms) return "";
    const diff = Math.max(0, Date.now() - ms);
    if (diff < 45000) return "刚刚";
    if (diff < 3600000) return Math.max(1, Math.floor(diff / 60000)) + " 分钟前";
    if (diff < 86400000) return Math.floor(diff / 3600000) + " 小时前";
    return Math.floor(diff / 86400000) + " 天前";
  }

  function fmtUpdate(ts) {
    const ms = toMs(ts);
    if (!ms) return "";
    const d = new Date(ms);
    const now = new Date();
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    if (d.toDateString() === now.toDateString()) return hh + ":" + mm;
    return (d.getMonth() + 1) + "-" + String(d.getDate()).padStart(2, "0") + " " + hh + ":" + mm;
  }

  // ── 斜杠解析与执行 ─────────────────────────────────────────
  function parseSlash(raw) {
    const t = String(raw || "").trim();
    const m = /^\/(side|btw|fork)(?:\s+([\s\S]*))?$/i.exec(t);
    if (!m) return null;
    return { cmd: m[1].toLowerCase(), rest: (m[2] || "").trim() };
  }

  let slashBusy = false;

  function getInputEl() {
    return document.getElementById("input") ||
      document.querySelector(".composer textarea, textarea#input");
  }

  function isComposerInput(el) {
    if (!el) return false;
    if (el.id === "input") return true;
    return el.tagName === "TEXTAREA" && typeof el.closest === "function" && !!el.closest(".composer");
  }

  function clearComposer(el) {
    if (!el) return;
    el.value = "";
    try { if (el.id === "input") el.style.height = "48px"; } catch (_) {}
  }

  function restoreComposer(el, text) {
    if (!el) return;
    const cur = el.value || "";
    el.value = cur.trim() ? text + "\n" + cur : text;
    try { el.focus(); } catch (_) {}
  }

  async function runSlash(rawText, inputEl) {
    const parsed = parseSlash(rawText);
    if (!parsed) return false;
    if (slashBusy) {
      notify("子话题正在创建，请稍候…", true);
      return false;
    }
    slashBusy = true;
    const sourceSid = curSid();
    const origText = inputEl ? inputEl.value : rawText;
    clearComposer(inputEl);
    try {
      if (parsed.cmd === "fork") {
        const body = { session_id: sourceSid };
        if (parsed.rest) body.title = parsed.rest;
        const data = await apiJSON("/api/topics/fork", "POST", body);
        if (!data.session_id) throw new Error("后端未返回新会话 ID");
        switchTo(data.session_id);
        notify("已从当前会话分叉，完整历史已复制");
        if (tpEl && !tpEl.hidden) refreshTopicsSoon();
        return true;
      }
      const body = { session_id: sourceSid, message: parsed.rest };
      if (parsed.rest) body.title = "旁聊 · " + takeChars(parsed.rest, 24);
      const data = await apiJSON("/api/topics/side", "POST", body);
      if (!data.session_id) throw new Error("后端未返回新会话 ID");
      const newSid = data.session_id;
      switchTo(newSid);
      if (parsed.rest) goChatBackground(newSid, parsed.rest);
      notify("已开启旁聊子话题（独立上下文，附父话题背景摘要）");
      if (tpEl && !tpEl.hidden) refreshTopicsSoon();
      return true;
    } catch (e) {
      restoreComposer(inputEl, origText);
      notify("子话题创建失败：" + (e && e.message ? e.message : e) + "（原文已恢复）", true);
      return false;
    } finally {
      slashBusy = false;
    }
  }

  // ── 子话题面板状态 ─────────────────────────────────────────
  let tpEl = null;
  let tpTimer = null;
  let tpSourceId = null;
  let tpFormSourceId = null;
  const tpPrefs = { showClosed: true, showArchived: false, query: "" };
  const tpState = {
    map: {},
    running: new Set(),
    renamingId: null,
    status: "",
    statusErr: false,
  };

  function mergeOverviewRows(data, map) {
    const addRow = (r, overwriteKind) => {
      if (!r || typeof r !== "object") return;
      const id = r.id != null ? String(r.id).trim() : "";
      if (!id) return;
      const cur = map[id];
      if (cur) {
        if (!cur.title && r.title) cur.title = String(r.title);
        const a = toMs(cur.updated_at), b = toMs(r.updated_at);
        if (b > a) cur.updated_at = r.updated_at;
        if (overwriteKind && (!cur.kind || cur.kind === "chat") && r.kind) cur.kind = r.kind;
      } else {
        map[id] = {
          id,
          title: r.title ? String(r.title) : id,
          kind: r.kind || "chat",
          parent: r.parent || null,
          closed: !!r.closed,
          archived: !!r.archived,
          pinned: !!r.pinned,
          created_at: r.created_at || 0,
          updated_at: r.updated_at || 0,
        };
      }
    };

    if (Array.isArray(data)) {
      data.forEach((it) => {
        if (it && Array.isArray(it.sessions)) {
          if (it.local !== false) it.sessions.forEach((s) => addRow(s, false));
        } else addRow(it, false);
      });
      return;
    }
    if (!data || typeof data !== "object") return;

    if (Array.isArray(data.sessions)) data.sessions.forEach((s) => addRow(s, false));
    else if (data.sessions && typeof data.sessions === "object") {
      Object.keys(data.sessions).forEach((k) => {
        const s = data.sessions[k];
        addRow(s && typeof s === "object" ? Object.assign({ id: k }, s) : { id: k, title: String(s || k) }, false);
      });
    }
    if (Array.isArray(data.instances)) {
      data.instances.forEach((inst) => {
        if (!inst || !Array.isArray(inst.sessions)) return;
        // 跨实例可能都有 main 等同名会话；本地实例（local:true 或未标 false）合并进当前会话树
        if (inst.local !== false) inst.sessions.forEach((s) => addRow(s, false));
      });
    }
  }

  async function loadTopics(silent) {
    try {
      const results = await Promise.all([
        apiJSON("/api/topics"),
        apiJSON("/api/sessions").catch(() => null),
      ]);
      const tData = results[0];
      const map = {};
      const rawMap = tData.sessions && typeof tData.sessions === "object" ? tData.sessions : {};
      Object.keys(rawMap).forEach((k) => {
        const m = rawMap[k];
        if (m && typeof m === "object") map[k] = Object.assign({ id: k, kind: "chat" }, m, { id: m.id || k });
      });
      mergeOverviewRows(results[1], map);
      const cs = curSid();
      if (!map[cs]) map[cs] = { id: cs, title: cs, kind: "chat", closed: false, archived: false, pinned: false, updated_at: Date.now() };
      tpState.map = map;
      tpState.running = new Set(Array.isArray(tData.running) ? tData.running.map(String) : []);
      tpState.status = "更新于 " + fmtUpdate(Date.now()) + " · 共 " + Object.keys(map).length + " 个会话";
      tpState.statusErr = false;
      updateTopicsChrome();
      const treeEl = tpEl && tpEl.querySelector("[data-tp-tree]");
      const active = document.activeElement;
      const editing = !!tpState.renamingId || !!(active && treeEl && treeEl.contains(active) && /^(INPUT|TEXTAREA)$/.test(active.tagName));
      if (!editing) renderTopicTree();
    } catch (e) {
      tpState.status = "加载失败：" + (e && e.message ? e.message : e);
      tpState.statusErr = true;
      updateTopicsChrome();
      if (!silent && tpEl && Object.keys(tpState.map).length === 0) renderTopicTree();
    }
  }

  function refreshTopicsSoon() {
    setTimeout(() => { if (tpEl && !tpEl.hidden) loadTopics(true); }, 350);
  }

  function kindBadge(it) {
    const kind = String(it.kind || "chat");
    if (kind === "side") return '<span class="tp-badge tp-b-side">旁聊</span>';
    if (kind === "fork") return '<span class="tp-badge tp-b-fork">分叉</span>';
    if (kind === "bot" || it.bot_id) return '<span class="tp-badge tp-b-bot">Bot</span>';
    if (kind === "ext") return '<span class="tp-badge tp-b-ext">外部</span>';
    if (kind === "dsh") return '<span class="tp-badge tp-b-dsh">DSH</span>';
    return "";
  }

  function buildTreeRows() {
    const q = tpPrefs.query.trim().toLowerCase();
    const visible = [];
    Object.keys(tpState.map).forEach((id) => {
      const it = tpState.map[id];
      if (!it) return;
      if (it.archived && !tpPrefs.showArchived) return;
      if (it.closed && !tpPrefs.showClosed) return;
      if (q) {
        const hay = (id + " " + (it.title || "")).toLowerCase();
        if (!hay.includes(q)) return;
      }
      visible.push(it);
    });
    const byId = new Map(visible.map((it) => [it.id, it]));
    const children = new Map();
    const roots = [];
    visible.forEach((it) => {
      const p = it.parent && byId.has(String(it.parent)) && String(it.parent) !== it.id ? String(it.parent) : null;
      if (p) {
        if (!children.has(p)) children.set(p, []);
        children.get(p).push(it);
      } else roots.push(it);
    });
    const cmp = (a, b) => {
      const pa = a.pinned ? 1 : 0, pb = b.pinned ? 1 : 0;
      if (pa !== pb) return pb - pa;
      const ta = toMs(a.updated_at) || toMs(a.created_at) || 0;
      const tb = toMs(b.updated_at) || toMs(b.created_at) || 0;
      if (tb !== ta) return tb - ta;
      return String(a.id).localeCompare(String(b.id));
    };
    roots.sort(cmp);
    children.forEach((arr) => arr.sort(cmp));

    const out = [];
    const seen = new Set();
    const walk = (list, depth) => {
      list.forEach((it) => {
        if (seen.has(it.id)) return;
        seen.add(it.id);
        out.push({ it, depth });
        const kids = children.get(it.id);
        if (kids && kids.length) walk(kids, depth + 1);
      });
    };
    walk(roots, 0);
    // 防御异常环：任何未访问节点兜底平铺
    visible.forEach((it) => { if (!seen.has(it.id)) { seen.add(it.id); out.push({ it, depth: 0 }); } });
    return out;
  }

  function renderTopicTree() {
    if (!tpEl) return;
    const treeEl = tpEl.querySelector("[data-tp-tree]");
    if (!treeEl) return;
    const rows = buildTreeRows();
    if (!rows.length) {
      treeEl.innerHTML = '<div class="tp-empty">没有符合条件的会话。可在上方为当前话题开启旁聊或分叉。</div>';
      return;
    }
    const cs = curSid();
    treeEl.innerHTML = rows.map(({ it, depth }) => {
      const id = String(it.id);
      const title = it.title ? String(it.title) : id;
      const isCur = id === cs;
      const kind = String(it.kind || "chat");
      const icon = kind === "fork" ? "⑂" : (kind === "side" ? "↳" : (it.parent ? "↳" : "•"));
      const indent = Math.min(depth, 6) * 18;
      const runningDot = tpState.running.has(id) ? '<span class="tp-run-dot" title="正在执行"></span>' : "";
      const pinBadge = it.pinned ? '<span class="tp-badge tp-b-pin">置顶</span>' : "";
      const closedBadge = it.closed ? '<span class="tp-badge tp-b-closed">已关闭</span>' : "";
      const arcBadge = it.archived ? '<span class="tp-badge tp-b-closed">已归档</span>' : "";
      const timeText = fmtUpdate(it.updated_at);
      let mainHtml =
        '<div class="tp-row-main">' +
          '<span class="tp-tree-icon" aria-hidden="true">' + esc(icon) + '</span>' +
          kindBadge(it) + pinBadge + runningDot +
          '<button type="button" class="tp-title-btn" data-tp-enter="' + esc(id) + '" title="进入会话">' + esc(title) + '</button>' +
          closedBadge + arcBadge +
          (timeText ? '<span class="tp-time" title="最后更新时间">' + esc(timeText) + '</span>' : '') +
        '</div>';

      let subHtml;
      if (tpState.renamingId === id) {
        subHtml =
          '<div class="tp-rename-box">' +
            '<input type="text" class="tp-input" data-tp-rename-input="' + esc(id) + '" value="' + esc(title) + '" placeholder="输入新标题">' +
            '<button type="button" class="tp-btn tp-btn-sm tp-btn-primary" data-tp-rename-save="' + esc(id) + '">保存</button>' +
            '<button type="button" class="tp-btn tp-btn-sm" data-tp-rename-cancel>取消</button>' +
          '</div>';
      } else {
        subHtml =
          '<div class="tp-row-sub">' +
            '<span class="tp-sid-text">' + esc(id) + '</span>' +
            '<div class="tp-ops">' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-enter="' + esc(id) + '">进入</button>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-side="' + esc(id) + '" title="以该会话为背景开启旁聊">旁聊</button>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-fork="' + esc(id) + '" title="从该会话分叉">分叉</button>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-rename="' + esc(id) + '">重命名</button>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-pin="' + esc(id) + '">' + (it.pinned ? "取消置顶" : "置顶") + '</button>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-close-toggle="' + esc(id) + '">' + (it.closed ? "重开" : "关闭") + '</button>' +
              '<button type="button" class="tp-btn tp-btn-sm tp-btn-danger" data-tp-archive="' + esc(id) + '">归档删除</button>' +
            '</div>' +
          '</div>';
      }
      return '<div class="tp-row' + (isCur ? " tp-current" : "") + (it.archived ? " tp-archived" : "") + '"' +
        ' data-tp-row="' + esc(id) + '" style="' + (indent ? "margin-left:" + indent + "px" : "") + '">' +
        mainHtml + subHtml + '</div>';
    }).join("");
  }

  function updateTopicsChrome() {
    if (!tpEl) return;
    const src = tpSourceId || curSid();
    const meta = tpState.map[src];
    const labelEl = tpEl.querySelector(".tp-cur-label");
    const titleEl = tpEl.querySelector(".tp-cur-title");
    const idEl = tpEl.querySelector(".tp-cur-id");
    const syncBtn = tpEl.querySelector('[data-tp-action="sync-cur"]');
    if (labelEl) labelEl.textContent = src === curSid() ? "当前话题" : "源话题（指定）";
    if (titleEl) titleEl.textContent = meta && meta.title ? String(meta.title) : src;
    if (idEl) idEl.textContent = "会话 ID: " + src + (meta && meta.closed ? "（已关闭）" : "");
    if (syncBtn) syncBtn.hidden = src === curSid();

    const sideLabel = tpEl.querySelector("[data-tp-side-label]");
    const forkLabel = tpEl.querySelector("[data-tp-fork-label]");
    const fSrc = tpFormSourceId || src;
    if (sideLabel) sideLabel.textContent = "开启旁聊子话题 · 源会话：" + fSrc;
    if (forkLabel) forkLabel.textContent = "分叉 Fork · 源会话：" + fSrc;

    const statusEl = tpEl.querySelector("[data-tp-status]");
    if (statusEl) {
      statusEl.textContent = tpState.status;
      statusEl.classList.toggle("err", !!tpState.statusErr);
    }
  }

  function hideTpForms() {
    if (!tpEl) return;
    tpEl.querySelectorAll("[data-tp-form]").forEach((el) => { el.hidden = true; });
  }

  function showTpForm(mode, sourceId) {
    if (!tpEl) return;
    tpFormSourceId = sourceId || tpSourceId || curSid();
    updateTopicsChrome();
    tpEl.querySelectorAll("[data-tp-form]").forEach((el) => { el.hidden = el.getAttribute("data-tp-form") !== mode; });
    const form = tpEl.querySelector('[data-tp-form="' + mode + '"]');
    if (form) {
      try { form.scrollIntoView({ block: "nearest" }); } catch (_) {}
      const field = form.querySelector("textarea, input");
      if (field) setTimeout(() => { try { field.focus(); } catch (_) {} }, 30);
    }
  }

  async function createSideAction(sourceSid, message, customTitle) {
    const src = sourceSid || curSid();
    const msg = String(message || "").trim();
    const body = { session_id: src, message: msg };
    if (customTitle && String(customTitle).trim()) body.title = String(customTitle).trim();
    else if (msg) body.title = "旁聊 · " + takeChars(msg, 24);
    try {
      const data = await apiJSON("/api/topics/side", "POST", body);
      if (!data.session_id) throw new Error("后端未返回新会话 ID");
      const newSid = data.session_id;
      switchTo(newSid);
      if (msg) goChatBackground(newSid, msg);
      notify("已开启旁聊子话题（独立上下文，附父话题背景摘要）");
      hideTpForms();
      closeTopics();
      return data;
    } catch (e) {
      notify("开启旁聊失败：" + (e && e.message ? e.message : e), true);
      throw e;
    }
  }

  async function createForkAction(sourceSid, title, maxUserTurns) {
    const src = sourceSid || curSid();
    const body = { session_id: src };
    if (title && String(title).trim()) body.title = String(title).trim();
    const mt = parseInt(maxUserTurns, 10);
    if (isFinite(mt) && mt > 0) body.max_user_turns = mt;
    try {
      const data = await apiJSON("/api/topics/fork", "POST", body);
      if (!data.session_id) throw new Error("后端未返回新会话 ID");
      switchTo(data.session_id);
      notify("已从当前会话分叉，完整历史已复制");
      hideTpForms();
      closeTopics();
      return data;
    } catch (e) {
      notify("分叉失败：" + (e && e.message ? e.message : e), true);
      throw e;
    }
  }

  async function updateTopic(sid, patch, okMsg) {
    try {
      await apiJSON("/api/topics/update", "POST", Object.assign({ session_id: sid }, patch));
      if (okMsg) notify(okMsg);
      tpState.renamingId = null;
      await loadTopics(true);
      return true;
    } catch (e) {
      notify("操作失败：" + (e && e.message ? e.message : e), true);
      return false;
    }
  }

  async function archiveTopic(sid) {
    const ok = window.confirm("确定归档删除该会话吗？\n\n历史文件会移入归档目录而非物理抹除，可从 archive 目录找回。");
    if (!ok) return;
    try {
      const data = await apiJSON("/api/topics/delete", "POST", { session_id: sid });
      notify("已非破坏归档（历史已移入归档目录，可从 archive 找回）");
      if (tpEl) {
        const list = data && data.archived_to;
        if (list) tpState.status = "已归档至 " + String(list);
      }
      await loadTopics(true);
    } catch (e) {
      notify("归档失败：" + (e && e.message ? e.message : e), true);
    }
  }

  function closeTopics() {
    if (!tpEl || tpEl.hidden) return;
    tpEl.hidden = true;
    tpState.renamingId = null;
    if (tpTimer) { clearInterval(tpTimer); tpTimer = null; }
    maybeUpdateBubble();
  }

  function openTopics(opts) {
    ensureTopicsDom();
    const o = opts && typeof opts === "object" ? opts : {};
    tpSourceId = (typeof o.sessionId === "string" && o.sessionId.trim()) ? o.sessionId.trim() : curSid();
    tpFormSourceId = tpSourceId;
    hideTpForms();
    tpEl.hidden = false;
    tpState.renamingId = null;
    updateTopicsChrome();
    renderTopicTree();
    loadTopics(false);
    if (tpTimer) clearInterval(tpTimer);
    tpTimer = setInterval(() => {
      if (tpEl && !tpEl.hidden) loadTopics(true);
    }, 3000);
    maybeUpdateBubble();
  }

  function ensureTopicsDom() {
    if (tpEl && document.body.contains(tpEl)) return;
    tpEl = document.createElement("div");
    tpEl.className = "tp-root";
    tpEl.hidden = true;
    tpEl.innerHTML =
      '<div class="tp-panel" role="dialog" aria-modal="true" aria-label="子话题与分叉">' +
        '<div class="tp-head">' +
          '<h2>子话题与分叉</h2>' +
          '<span class="tp-sub">/side 旁聊 · /fork 分叉 · 关闭重开 · 非破坏归档</span>' +
          '<span class="tp-spacer"></span>' +
          '<button type="button" class="tp-btn tp-btn-sm" data-tp-action="refresh">刷新</button>' +
          '<button type="button" class="tp-x" data-tp-action="close" aria-label="关闭" title="关闭 (Esc)">×</button>' +
        '</div>' +
        '<div class="tp-body">' +
          '<div class="tp-cur">' +
            '<div class="tp-cur-top">' +
              '<span class="tp-cur-label">当前话题</span>' +
              '<span class="tp-cur-title"></span>' +
              '<span class="tp-cur-id"></span>' +
              '<button type="button" class="tp-btn tp-btn-sm" data-tp-action="sync-cur" hidden>源切回当前会话</button>' +
            '</div>' +
            '<div class="tp-quick">' +
              '<button type="button" class="tp-btn tp-btn-primary" data-tp-action="form-side">开启旁聊 /side</button>' +
              '<button type="button" class="tp-btn" data-tp-action="form-fork">分叉 Fork</button>' +
              '<button type="button" class="tp-btn" data-tp-action="blank-side" title="立即创建独立上下文空白旁聊并切入">以当前话题为背景新建空白旁聊</button>' +
            '</div>' +
            '<div class="tp-inline-form" data-tp-form="side" hidden>' +
              '<div class="tp-form-title" data-tp-side-label>开启旁聊子话题</div>' +
              '<textarea class="tp-textarea" data-tp-side-q placeholder="输入旁聊问题或焦点说明（留空则只创建带背景摘要的空白旁聊，不自动发送消息）"></textarea>' +
              '<div class="tp-field-row">' +
                '<button type="button" class="tp-btn tp-btn-primary" data-tp-action="submit-side">创建旁聊</button>' +
                '<button type="button" class="tp-btn" data-tp-action="hide-forms">取消</button>' +
                '<span class="tp-muted">附父话题背景摘要 · 独立上下文窗口 · 聊天流从空白开始</span>' +
              '</div>' +
            '</div>' +
            '<div class="tp-inline-form" data-tp-form="fork" hidden>' +
              '<div class="tp-form-title" data-tp-fork-label>分叉 Fork</div>' +
              '<div class="tp-field-row" style="margin-top:0">' +
                '<input type="text" class="tp-input" data-tp-fork-title placeholder="分叉标题（可留空自动命名）">' +
                '<input type="number" class="tp-input tp-input-num" data-tp-fork-turns min="1" step="1" placeholder="截断到第 N 轮用户对话（选填）" title="max_user_turns：只复制前 N 轮用户对话；留空复制全部">' +
              '</div>' +
              '<div class="tp-field-row">' +
                '<button type="button" class="tp-btn tp-btn-primary" data-tp-action="submit-fork">创建分叉</button>' +
                '<button type="button" class="tp-btn" data-tp-action="hide-forms">取消</button>' +
                '<span class="tp-muted">复制源会话 memory 工作集与 trace（防孤儿 tool 消息），源会话不受影响</span>' +
              '</div>' +
            '</div>' +
          '</div>' +
          '<div class="tp-syntax">' +
            '<span>聊天框直接输入：</span>' +
            '<span><code>/side 问题</code>或<code>/btw 问题</code>开启旁聊（Enter 发送）</span>' +
            '<span><code>/fork 标题</code>从当前位置分叉（标题可省）</span>' +
            '<span>归档删除为移动文件至 archive，可随时人工找回</span>' +
          '</div>' +
          '<div class="tp-toolbar">' +
            '<div class="tp-toolbar-left">' +
              '<span class="tp-sec-title">会话树</span>' +
              '<label class="tp-check"><input type="checkbox" data-tp-show-closed checked> 显示已关闭</label>' +
              '<label class="tp-check"><input type="checkbox" data-tp-show-archived> 显示已归档</label>' +
            '</div>' +
            '<div class="tp-toolbar-right">' +
              '<input type="search" class="tp-input tp-search" data-tp-query placeholder="搜索标题或会话 ID…">' +
            '</div>' +
          '</div>' +
          '<div class="tp-tree" data-tp-tree></div>' +
          '<div class="tp-status-line" data-tp-status></div>' +
        '</div>' +
      '</div>';
    document.body.appendChild(tpEl);

    tpEl.addEventListener("click", (e) => {
      const t = e.target;
      if (t === tpEl) { closeTopics(); return; }
      if (!t || typeof t.closest !== "function") return;

      const actionBtn = t.closest("[data-tp-action]");
      if (actionBtn) {
        const act = actionBtn.getAttribute("data-tp-action");
        if (act === "close") closeTopics();
        else if (act === "refresh") loadTopics(false);
        else if (act === "sync-cur") { tpSourceId = curSid(); updateTopicsChrome(); }
        else if (act === "form-side") showTpForm("side", tpSourceId || curSid());
        else if (act === "form-fork") showTpForm("fork", tpSourceId || curSid());
        else if (act === "hide-forms") hideTpForms();
        else if (act === "blank-side") {
          actionBtn.disabled = true;
          createSideAction(curSid(), "", "").catch(() => {}).finally(() => { actionBtn.disabled = false; });
        } else if (act === "submit-side") {
          const qEl = tpEl.querySelector("[data-tp-side-q]");
          const q = qEl ? qEl.value : "";
          actionBtn.disabled = true;
          createSideAction(tpFormSourceId || tpSourceId || curSid(), q, "")
            .then(() => { if (qEl) qEl.value = ""; })
            .catch(() => {})
            .finally(() => { actionBtn.disabled = false; });
        } else if (act === "submit-fork") {
          const tEl = tpEl.querySelector("[data-tp-fork-title]");
          const nEl = tpEl.querySelector("[data-tp-fork-turns]");
          actionBtn.disabled = true;
          createForkAction(tpFormSourceId || tpSourceId || curSid(), tEl ? tEl.value : "", nEl ? nEl.value : "")
            .then(() => { if (tEl) tEl.value = ""; if (nEl) nEl.value = ""; })
            .catch(() => {})
            .finally(() => { actionBtn.disabled = false; });
        }
        return;
      }

      const enter = t.closest("[data-tp-enter]");
      if (enter) { switchTo(enter.getAttribute("data-tp-enter")); closeTopics(); return; }

      const sideBtn = t.closest("[data-tp-side]");
      if (sideBtn) { showTpForm("side", sideBtn.getAttribute("data-tp-side")); return; }

      const forkBtn = t.closest("[data-tp-fork]");
      if (forkBtn) { showTpForm("fork", forkBtn.getAttribute("data-tp-fork")); return; }

      const renBtn = t.closest("[data-tp-rename]");
      if (renBtn) {
        tpState.renamingId = renBtn.getAttribute("data-tp-rename");
        renderTopicTree();
        const inp = tpEl.querySelector("[data-tp-rename-input]");
        if (inp) { try { inp.focus(); inp.select(); } catch (_) {} }
        return;
      }

      const renSave = t.closest("[data-tp-rename-save]");
      if (renSave) { saveRenameFromDom(renSave.getAttribute("data-tp-rename-save")); return; }

      if (t.closest("[data-tp-rename-cancel]")) {
        tpState.renamingId = null;
        renderTopicTree();
        return;
      }

      const pinBtn = t.closest("[data-tp-pin]");
      if (pinBtn) {
        const sid = pinBtn.getAttribute("data-tp-pin");
        const meta = tpState.map[sid];
        updateTopic(sid, { pinned: !(meta && meta.pinned) }, (meta && meta.pinned) ? "已取消置顶" : "已置顶");
        return;
      }

      const closeToggle = t.closest("[data-tp-close-toggle]");
      if (closeToggle) {
        const sid = closeToggle.getAttribute("data-tp-close-toggle");
        const meta = tpState.map[sid];
        const nextClosed = !(meta && meta.closed);
        updateTopic(sid, { closed: nextClosed }, nextClosed ? "已关闭话题（历史完整保留）" : "已重开话题");
        return;
      }

      const arcBtn = t.closest("[data-tp-archive]");
      if (arcBtn) { archiveTopic(arcBtn.getAttribute("data-tp-archive")); }
    });

    tpEl.addEventListener("change", (e) => {
      const t = e.target;
      if (!t) return;
      if (t.hasAttribute("data-tp-show-closed")) { tpPrefs.showClosed = !!t.checked; renderTopicTree(); }
      else if (t.hasAttribute("data-tp-show-archived")) { tpPrefs.showArchived = !!t.checked; renderTopicTree(); }
    });

    tpEl.addEventListener("input", (e) => {
      const t = e.target;
      if (t && t.hasAttribute("data-tp-query")) { tpPrefs.query = t.value || ""; renderTopicTree(); }
    });

    tpEl.addEventListener("keydown", (e) => {
      const t = e.target;
      if (!t || !t.hasAttribute || !t.hasAttribute("data-tp-rename-input")) return;
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        saveRenameFromDom(t.getAttribute("data-tp-rename-input"));
      }
    });
  }

  function saveRenameFromDom(sid) {
    if (!tpEl) return;
    let inp = null;
    tpEl.querySelectorAll("[data-tp-rename-input]").forEach((el) => {
      if (el.getAttribute("data-tp-rename-input") === sid) inp = el;
    });
    if (!inp) inp = tpEl.querySelector("[data-tp-rename-input]");
    const val = inp ? String(inp.value || "").trim() : "";
    if (!val) { notify("标题不能为空", true); if (inp) inp.focus(); return; }
    updateTopic(sid, { title: val }, "已重命名");
  }

  // ── Needs You 审批中心 ─────────────────────────────────────
  let apprEl = null;
  let apprTimer = null;
  let bubbleEl = null;
  let bubbleTimer = null;
  let bubbleSnoozeUntil = 0;
  const dismissedApprovals = new Map(); // id -> timestamp，防 202 后台移除前的轮询回闪
  const apprState = {
    items: [],
    filter: "all",
    busy: new Set(),
    lastSig: "",
  };

  function kindLabel(kind) {
    if (kind === "native_ask") return { text: "Agent 提问", cls: "appr-kind-native" };
    if (kind === "permission") return { text: "权限审批", cls: "appr-kind-perm" };
    if (kind === "user_question") return { text: "DSH 询问", cls: "appr-kind-dsh" };
    return { text: kind || "待处理", cls: "appr-kind-other" };
  }

  function extraDetailJSON(item) {
    const d = item && item.detail;
    if (d == null) return "";
    if (typeof d !== "object") {
      const s = String(d).trim();
      return s && s !== String(item.title || "") ? s : "";
    }
    const copy = {};
    Object.keys(d).forEach((k) => {
      if (k === "question") return;
      copy[k] = d[k];
    });
    if (!Object.keys(copy).length) return "";
    try { return JSON.stringify(copy, null, 2); } catch (_) { return String(copy); }
  }

  function visibleApprovals() {
    const now = Date.now();
    dismissedApprovals.forEach((ts, id) => { if (now - ts > 60000) dismissedApprovals.delete(id); });
    const base = apprState.items.filter((it) => it && it.id && !dismissedApprovals.has(String(it.id)));
    if (apprState.filter === "current") {
      const cs = curSid();
      return { view: base.filter((it) => it.session_id === cs), total: base.length };
    }
    return { view: base, total: base.length };
  }

  function renderApprovals(force) {
    if (!apprEl) return;
    const listEl = apprEl.querySelector("[data-appr-list]");
    const countEl = apprEl.querySelector("[data-appr-count]");
    const sumEl = apprEl.querySelector("[data-appr-summary]");
    const { view, total } = visibleApprovals();
    if (countEl) countEl.textContent = String(view.length);
    if (sumEl) sumEl.textContent = apprState.filter === "current"
      ? ("仅显示当前会话（全部待处理 " + total + " 项）")
      : ("共 " + total + " 项等待你的处理");

    const sig = JSON.stringify(view.map((it) => [it.id, it.kind, it.title, it.detail, it.options, it.session_id, it.created_at, apprState.busy.has(String(it.id))]));
    if (!force && sig === apprState.lastSig) {
      listEl.querySelectorAll("[data-appr-ts]").forEach((el) => {
        el.textContent = relTime(el.getAttribute("data-appr-ts"));
      });
      return;
    }
    apprState.lastSig = sig;

    // 保留正在输入的自定义回复文本与焦点
    const savedText = {};
    let focusedId = null, selStart = null, selEnd = null;
    listEl.querySelectorAll("textarea[data-appr-text]").forEach((ta) => {
      const aid = ta.getAttribute("data-appr-text");
      savedText[aid] = ta.value;
      if (document.activeElement === ta) {
        focusedId = aid;
        try { selStart = ta.selectionStart; selEnd = ta.selectionEnd; } catch (_) {}
      }
    });

    if (!view.length) {
      listEl.innerHTML =
        '<div class="appr-empty">' +
          '<svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9.5"/><path d="M7.5 12.3l3 3 6-6.3"/></svg>' +
          '<div>太棒了，当前没有等你回答的问题或权限请求</div>' +
        '</div>';
      return;
    }

    listEl.innerHTML = view.map((item) => {
      const id = String(item.id);
      const sid = String(item.session_id || "");
      const kind = String(item.kind || "");
      const kl = kindLabel(kind);
      const detail = item.detail && typeof item.detail === "object" ? item.detail : {};
      const qExtra = detail.question && item.title && !String(item.title).includes(String(detail.question)) ? String(detail.question) : "";
      const title = item.title ? String(item.title) : (detail.question ? String(detail.question) : "（未提供问题正文）");
      const extra = extraDetailJSON(item);
      const busy = apprState.busy.has(id);

      let optsHtml = "";
      if (Array.isArray(item.options) && item.options.length) {
        optsHtml = '<div class="appr-opts">' + item.options.map((opt) => {
          if (opt == null) return "";
          const oid = typeof opt === "object" ? (opt.id != null ? opt.id : opt.label) : opt;
          const olab = typeof opt === "object" ? (opt.label != null ? opt.label : opt.id) : opt;
          if (oid == null) return "";
          return '<button type="button" class="appr-btn appr-opt" data-appr-opt="' + esc(oid) + '" data-appr-owner="' + esc(id) + '"' + (busy ? " disabled" : "") + '>' + esc(olab) + '</button>';
        }).join("") + '</div>';
      }

      return '<div class="appr-card' + (kind === "permission" ? " appr-perm-card" : "") + (busy ? " appr-card-busy" : "") + '" data-appr-card="' + esc(id) + '">' +
        '<div class="appr-card-top">' +
          '<span class="appr-kind ' + kl.cls + '">' + esc(kl.text) + '</span>' +
          '<span class="appr-sid">' + esc(sid || "（未知会话）") + '</span>' +
          (sid ? '<button type="button" class="tp-btn tp-btn-sm" data-appr-jump="' + esc(sid) + '">跳到该会话</button>' : '') +
          '<span class="appr-time" data-appr-ts="' + esc(toMs(item.created_at) || Date.now()) + '">' + esc(relTime(item.created_at) || "刚刚") + '</span>' +
        '</div>' +
        '<div class="appr-title">' + esc(title) + (qExtra ? '<div class="appr-question-extra">' + esc(qExtra) + '</div>' : '') + '</div>' +
        (extra ? '<details class="appr-detail"><summary>调用详情 / 原始参数</summary><pre>' + esc(extra) + '</pre></details>' : '') +
        optsHtml +
        '<div class="appr-custom">' +
          '<textarea class="appr-textarea" rows="1" data-appr-text="' + esc(id) + '" placeholder="输入自定义回复…（Ctrl+Enter 发送）"' + (busy ? " disabled" : "") + '></textarea>' +
          '<button type="button" class="appr-btn appr-btn-primary" data-appr-send="' + esc(id) + '"' + (busy ? " disabled" : "") + '>发送回复</button>' +
          '<button type="button" class="appr-btn" data-appr-dismiss="' + esc(id) + '"' + (busy ? " disabled" : "") + '>取消/拒绝</button>' +
          (busy ? '<span class="appr-busy-hint">提交中…</span>' : '') +
        '</div>' +
      '</div>';
    }).join("");

    listEl.querySelectorAll("textarea[data-appr-text]").forEach((ta) => {
      const aid = ta.getAttribute("data-appr-text");
      if (Object.prototype.hasOwnProperty.call(savedText, aid)) ta.value = savedText[aid];
      autoSizeTextarea(ta);
      if (focusedId && aid === focusedId && !apprState.busy.has(aid)) {
        try {
          ta.focus();
          if (selStart != null && selEnd != null) ta.setSelectionRange(selStart, selEnd);
        } catch (_) {}
      }
    });
  }

  function autoSizeTextarea(ta) {
    if (!ta) return;
    try {
      ta.style.height = "auto";
      ta.style.height = Math.min(Math.max(ta.scrollHeight || 36, 36), 96) + "px";
    } catch (_) {}
  }

  async function loadApprovals(force, silent) {
    try {
      const data = await apiJSON("/api/approvals");
      const items = Array.isArray(data.items) ? data.items : [];
      apprState.items = items;
      if (apprEl && !apprEl.hidden) renderApprovals(!!force);
      updateBubbleCount(items.length);
    } catch (e) {
      if (!silent && apprEl) {
        const sumEl = apprEl.querySelector("[data-appr-summary]");
        if (sumEl) sumEl.textContent = "刷新失败：" + (e && e.message ? e.message : e);
      }
    }
  }

  async function submitApproval(id, body) {
    if (!id || apprState.busy.has(id)) return false;
    apprState.busy.add(id);
    if (apprEl && !apprEl.hidden) renderApprovals(true);
    try {
      const r = await fetch("/api/approvals/answer", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      let data = null;
      try { data = await r.json(); } catch (_) {}
      if (!(r.status === 202 || r.ok) || (data && data.ok === false)) {
        throw new Error(errMessage(data, r.status));
      }
      dismissedApprovals.set(String(id), Date.now());
      apprState.items = apprState.items.filter((it) => String(it.id) !== String(id));
      apprState.busy.delete(id);
      notify(body.dismiss ? "已取消 / 拒绝该请求" : "已回复，Agent 继续执行");
      renderApprovals(true);
      refreshNeedsBadge();
      updateBubbleCount(apprState.items.filter((it) => !dismissedApprovals.has(String(it.id))).length);
      setTimeout(() => { loadApprovals(true, true); refreshNeedsBadge(); }, 800);
      return true;
    } catch (e) {
      apprState.busy.delete(id);
      if (apprEl && !apprEl.hidden) renderApprovals(true);
      notify("回复失败：" + (e && e.message ? e.message : e), true);
      return false;
    }
  }

  function closeApprovals() {
    if (!apprEl || apprEl.hidden) return;
    apprEl.hidden = true;
    if (apprTimer) { clearInterval(apprTimer); apprTimer = null; }
    bubbleSnoozeUntil = Date.now() + 60000;
    maybeUpdateBubble();
  }

  function openApprovals(opts) {
    ensureApprovalsDom();
    const o = opts && typeof opts === "object" ? opts : {};
    if (o.sessionId || o.currentOnly) apprState.filter = "current";
    else if (o.all) apprState.filter = "all";
    const sel = apprEl.querySelector("[data-appr-filter]");
    if (sel) sel.value = apprState.filter;
    apprEl.hidden = false;
    bubbleSnoozeUntil = Date.now() + 60000;
    if (bubbleEl) bubbleEl.hidden = true;
    apprState.lastSig = "";
    renderApprovals(true);
    loadApprovals(true, false);
    if (apprTimer) clearInterval(apprTimer);
    apprTimer = setInterval(() => {
      if (apprEl && !apprEl.hidden) loadApprovals(false, true);
    }, 2500);
  }

  function ensureApprovalsDom() {
    if (apprEl && document.body.contains(apprEl)) return;
    apprEl = document.createElement("div");
    apprEl.className = "appr-root";
    apprEl.hidden = true;
    apprEl.innerHTML =
      '<div class="appr-panel" role="dialog" aria-modal="true" aria-label="Needs You 待处理审批">' +
        '<div class="appr-head">' +
          '<h2>Needs You · 待处理</h2>' +
          '<span class="appr-count" data-appr-count>0</span>' +
          '<span class="appr-spacer"></span>' +
          '<span class="appr-auto" title="面板打开时每 2.5 秒自动轮询">自动刷新</span>' +
          '<button type="button" class="tp-btn tp-btn-sm" data-appr-action="refresh">刷新</button>' +
          '<button type="button" class="tp-x" data-appr-action="close" aria-label="关闭" title="关闭 (Esc)">×</button>' +
        '</div>' +
        '<div class="appr-body">' +
          '<div class="appr-toolbar">' +
            '<select class="appr-select" data-appr-filter aria-label="会话过滤">' +
              '<option value="all">全部会话</option>' +
              '<option value="current">仅当前会话</option>' +
            '</select>' +
            '<span class="tp-muted" data-appr-summary></span>' +
          '</div>' +
          '<div class="appr-list" data-appr-list></div>' +
        '</div>' +
      '</div>';
    document.body.appendChild(apprEl);

    apprEl.addEventListener("click", (e) => {
      const t = e.target;
      if (t === apprEl) { closeApprovals(); return; }
      if (!t || typeof t.closest !== "function") return;

      const actBtn = t.closest("[data-appr-action]");
      if (actBtn) {
        const act = actBtn.getAttribute("data-appr-action");
        if (act === "close") closeApprovals();
        else if (act === "refresh") loadApprovals(true, false);
        return;
      }

      const jumpBtn = t.closest("[data-appr-jump]");
      if (jumpBtn) {
        const sid = jumpBtn.getAttribute("data-appr-jump");
        closeApprovals();
        switchTo(sid);
        return;
      }

      const optBtn = t.closest("[data-appr-opt]");
      if (optBtn) {
        const id = optBtn.getAttribute("data-appr-owner");
        const ans = optBtn.getAttribute("data-appr-opt");
        submitApproval(id, { id, answer: ans });
        return;
      }

      const sendBtn = t.closest("[data-appr-send]");
      if (sendBtn) {
        const id = sendBtn.getAttribute("data-appr-send");
        const card = sendBtn.closest("[data-appr-card]");
        const ta = card ? card.querySelector("textarea[data-appr-text]") : null;
        const text = ta ? String(ta.value || "").trim() : "";
        if (!text) { notify("请先输入回复内容，或点击上方选项 / 取消按钮", true); if (ta) ta.focus(); return; }
        submitApproval(id, { id, answer: text });
        return;
      }

      const disBtn = t.closest("[data-appr-dismiss]");
      if (disBtn) {
        const id = disBtn.getAttribute("data-appr-dismiss");
        submitApproval(id, { id, answer: "", dismiss: true });
      }
    });

    apprEl.addEventListener("change", (e) => {
      const t = e.target;
      if (t && t.hasAttribute("data-appr-filter")) {
        apprState.filter = t.value === "current" ? "current" : "all";
        apprState.lastSig = "";
        renderApprovals(true);
      }
    });

    apprEl.addEventListener("input", (e) => {
      const t = e.target;
      if (t && t.hasAttribute("data-appr-text")) autoSizeTextarea(t);
    });

    apprEl.addEventListener("keydown", (e) => {
      const t = e.target;
      if (t && t.hasAttribute && t.hasAttribute("data-appr-text") && e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        e.stopPropagation();
        const id = t.getAttribute("data-appr-text");
        const text = String(t.value || "").trim();
        if (!text) { notify("请先输入回复内容", true); return; }
        submitApproval(id, { id, answer: text });
      }
    });
  }

  // ── 右上角浮动提醒气泡 ─────────────────────────────────────
  function ensureBubble() {
    if (bubbleEl && document.body.contains(bubbleEl)) return bubbleEl;
    bubbleEl = document.createElement("div");
    bubbleEl.className = "appr-bubble";
    bubbleEl.hidden = true;
    bubbleEl.setAttribute("role", "status");
    bubbleEl.innerHTML =
      '<span class="appr-bubble-dot"></span>' +
      '<span class="appr-bubble-text"></span>' +
      '<button type="button" class="appr-bubble-close" aria-label="关闭本次提醒" title="60 秒内不再提醒">×</button>';
    document.body.appendChild(bubbleEl);
    bubbleEl.addEventListener("click", (e) => {
      if (e.target && typeof e.target.closest === "function" && e.target.closest(".appr-bubble-close")) {
        e.preventDefault();
        e.stopPropagation();
        bubbleSnoozeUntil = Date.now() + 60000;
        bubbleEl.hidden = true;
        return;
      }
      openApprovals({});
    });
    return bubbleEl;
  }

  function updateBubbleCount(n) {
    const count = Number(n) || 0;
    const b = ensureBubble();
    b.setAttribute("data-appr-pending", String(count));
    if (count <= 0) { b.hidden = true; return; }
    const textEl = b.querySelector(".appr-bubble-text");
    if (textEl) textEl.textContent = "有 " + count + " 个 Agent 正在等你回答 · 点击查看";
    maybeUpdateBubble();
  }

  function maybeUpdateBubble() {
    if (!bubbleEl) return;
    const count = Number(bubbleEl.getAttribute("data-appr-pending")) || 0;
    const apprOpen = !!(apprEl && !apprEl.hidden);
    const snoozed = Date.now() < bubbleSnoozeUntil;
    bubbleEl.hidden = !(count > 0 && !apprOpen && !snoozed);
  }

  function startBubblePoller() {
    const tick = () => {
      if (document.visibilityState === "hidden") return;
      loadApprovals(false, true);
    };
    bubbleTimer = setInterval(tick, 10000);
    setTimeout(tick, 1800);
  }

  // ── 全局 Esc 与斜杠拦截（捕获阶段） ────────────────────────
  function onDocumentKeydown(e) {
    if (e.key === "Escape") {
      if (apprEl && !apprEl.hidden) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        closeApprovals();
        return;
      }
      if (tpEl && !tpEl.hidden) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        const t = e.target;
        if (t && t.hasAttribute && t.hasAttribute("data-tp-rename-input")) {
          tpState.renamingId = null;
          renderTopicTree();
        } else closeTopics();
        return;
      }
      return;
    }

    if (e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229) {
      const el = e.target;
      if (!isComposerInput(el)) return;
      const val = el.value || "";
      if (parseSlash(val)) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        runSlash(val, el);
      }
    }
  }

  document.addEventListener("keydown", onDocumentKeydown, true);

  function bindSendButton() {
    const btn = document.getElementById("send");
    if (!btn || btn.dataset.tpSlashBound === "1") return;
    btn.dataset.tpSlashBound = "1";
    btn.addEventListener("click", (e) => {
      const el = getInputEl();
      if (el && parseSlash(el.value || "")) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        runSlash(el.value || "", el);
      }
    }, true);
  }
  bindSendButton();
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", bindSendButton);

  // ── 对外暴露 ───────────────────────────────────────────────
  window.RSI_OpenTopics = (opts) => { openTopics(opts || {}); };
  window.RSI_OpenApprovals = (opts) => { openApprovals(opts || {}); };
  window.RSI_StartSideChat = (text) => {
    let raw = String(text == null ? "" : text);
    const t = raw.trim();
    const m = /^\/(?:side|btw)(?:\s+([\s\S]*))?$/i.exec(t);
    const q = m ? (m[1] || "").trim() : raw.trim();
    return runSlash(q ? "/side " + q : "/side", getInputEl());
  };

  ensureTopicsDom();
  ensureApprovalsDom();
  ensureBubble();
  startBubblePoller();
})();
