/* Orca 风 Bots 专属搭档面板。
   整文件 IIFE + "use strict"，零全局词法绑定泄漏；只暴露 window.RSI_OpenBots。
   后端契约：runtime/crates/host/src/web/bots.rs */
(() => {
  "use strict";

  const TABS = ["overview", "soul", "memory", "skills", "chat", "workers"];
  const TAB_LABELS = {
    overview: "概览",
    soul: "人格 SOUL.md",
    memory: "长期记忆",
    skills: "专属技能",
    chat: "对话",
    workers: "隔离 Worker",
  };
  const PHASE_LABELS = {
    starting: "启动中",
    creating_instance: "创建子实例",
    waiting_ready: "等待实例就绪",
    executing: "执行任务中",
    finished: "已结束",
    stopped: "已停止",
  };
  const TAB_GUIDES = {
    overview: "干什么用：看这个 Bot 的角色定位、会话数与 Worker 概况，改名字/颜色/头像。什么时候来：第一次创建后确认人设方向、或想整理基础资料时来。",
    soul: "干什么用：写它的核心人格（怎么说话、做事原则、边界）。什么时候来：想固定它的专业角色或口吻时改这里；保存后立即注入对话与 Worker，保留主系统的工具规范。",
    memory: "干什么用：沉淀跨会话要记住的偏好、事实与决策。什么时候来：发现它忘了重要背景或反复犯同一个理解偏差时来补充。",
    skills: "干什么用：给这个 Bot 单独挂载技能/SOP，不影响其他 Bot。什么时候来：需要它按某套固定专业流程干活时来。",
    chat: "干什么用：进入它的 Home 主会话或新建独立话题（主聊天区进行，顶部有 Bot 身份标识）。什么时候来：日常和这个搭档对话时来；已自动放开读写/执行工具，不受调度台只读白名单限制。",
    workers: "干什么用：派独立子实例并行干活（Git 项目自动建隔离 worktree，非 Git 建独立任务目录）。什么时候来：耗时改造、批量修改或想让它在后台独立验证时来；下方卡片实时显示阶段与报错。",
  };

  const ICON_BOT =
    '<svg viewBox="0 0 24 24"><rect x="4" y="7" width="16" height="12" rx="3"/><path d="M12 7V4M8 11.5h.01M16 11.5h.01M9 15.5h6"/></svg>';

  const esc = (v) =>
    String(v == null ? "" : v).replace(/[&<>"']/g, (ch) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[ch]));

  function takeChars(str, n) {
    return Array.from(String(str || "")).slice(0, n).join("");
  }

  function safeHex(c, fallback) {
    const s = String(c || "").trim();
    return /^#[0-9a-fA-F]{6}$/.test(s) ? s : (fallback || "#c26a45");
  }

  function avatarStyle(color) {
    const c = String(color || "").trim();
    if (/^#[0-9a-fA-F]{6}$/.test(c)) return ' style="border-color:' + c + '44;background:' + c + '16"';
    return "";
  }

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

  function fmtTime(ts) {
    const ms = toMs(ts);
    if (!ms) return "—";
    const d = new Date(ms);
    const pad = (n) => String(n).padStart(2, "0");
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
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

  function fmtDur(ms) {
    const n = Number(ms);
    if (!isFinite(n) || n <= 0) return "";
    if (n < 60000) return (n / 1000).toFixed(1) + "s";
    return Math.floor(n / 60000) + "m " + Math.round((n % 60000) / 1000) + "s";
  }

  function toast(msg, isErr) {
    try {
      if (typeof window.RSI_toast === "function") { window.RSI_toast(msg, !!isErr); return; }
    } catch (_) {}
  }

  function errMessage(data, status) {
    if (data && data.error) {
      if (data.error.message) return String(data.error.message);
      if (typeof data.error === "string") return data.error;
      return JSON.stringify(data.error);
    }
    if (data && typeof data.message === "string" && data.message) return data.message;
    return "请求失败（HTTP " + status + "）";
  }

  async function api(path, method, body) {
    const m = method || "GET";
    const opt = { method: m, cache: "no-store", headers: { "Content-Type": "application/json" } };
    if (m !== "GET") opt.body = JSON.stringify(body || {});
    let resp;
    try {
      resp = await fetch(path, opt);
    } catch (e) {
      throw new Error("网络请求失败：" + (e && e.message ? e.message : e));
    }
    let data = null;
    try { data = await resp.json(); } catch (_) {}
    if (!resp.ok || (data && data.ok === false)) throw new Error(errMessage(data, resp.status));
    return data || {};
  }

  async function copyText(text) {
    const s = String(text == null ? "" : text);
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(s);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement("textarea");
      ta.value = s;
      ta.style.cssText = "position:fixed;left:-9999px;top:-9999px;opacity:0;";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch (_) { return false; }
  }

  function switchToMainSession(sid) {
    if (!sid) return false;
    try {
      if (typeof window.switchSession === "function") { window.switchSession(sid); return true; }
    } catch (e) {
      showError("切换主聊天会话失败：" + (e && e.message ? e.message : e));
      return false;
    }
    return false;
  }

  function refreshSessionTreeSafe() {
    try { if (typeof window.refreshSessionTree === "function") window.refreshSessionTree(); } catch (_) {}
    try { if (typeof window.RSI_RefreshNeedsBadge === "function") window.RSI_RefreshNeedsBadge(); } catch (_) {}
  }

  function prefillComposer(text) {
    const el = document.getElementById("input") || document.querySelector(".composer textarea, textarea#input");
    if (!el) return false;
    el.value = String(text || "");
    try { el.dispatchEvent(new Event("input", { bubbles: true })); } catch (_) {}
    try { el.focus(); } catch (_) {}
    return true;
  }

  function renderMarkdownLite(text) {
    try {
      if (typeof window.md === "function") return '<div class="bots-md-preview">' + window.md(text || "") + "</div>";
    } catch (_) {}
    return '<pre class="bots-pre">' + esc(text || "") + "</pre>";
  }

  const state = {
    open: false,
    initialized: false,
    loadingBots: false,
    bots: [],
    query: "",
    selectedBotId: "",
    tab: "overview",
    detail: null,
    detailLoading: false,
    soulDraft: "",
    soulSaved: "",
    soulPreview: false,
    memDraft: "",
    memSaved: "",
    memPreview: false,
    hasMemoryBackup: false,
    lastAdded: "",
    chats: [],
    workers: [],
    skillQuery: "",
    expandedWorkers: {},
    stoppingWorkers: {},
    pollTimer: null,
    noticeTimer: null,
    pollBusy: false,
    detailSeq: 0,
    subMode: null,
    subBusy: false,
    consolidateBusy: false,
    create: { template: "blank", name: "", avatar: "", color: "", role: "", model: "", soul: "" },
    templates: [],
    tplLoading: false,
    skillEdit: null, // { mode: "new"|"edit", origName, name, description, content }
    importPool: [],
    importLoading: false,
    importLoaded: false,
    importQuery: "",
    confirmResolve: null,
  };

  let rootEl = null;

  function isDirty() {
    return state.soulDraft !== state.soulSaved || state.memDraft !== state.memSaved;
  }

  function soulDirty() { return state.soulDraft !== state.soulSaved; }
  function memDirty() { return state.memDraft !== state.memSaved; }

  function syncFloatBanners() {
    if (!rootEl) return;
    const wrap = rootEl.querySelector("[data-bots-float]");
    const errEl = rootEl.querySelector("[data-bots-err]");
    const okEl = rootEl.querySelector("[data-bots-notice]");
    const fe = rootEl.querySelector("[data-bots-float-err]");
    const fo = rootEl.querySelector("[data-bots-float-ok]");
    if (!wrap || !fe || !fo) return;
    const subOpen = !!(state.subMode || !rootEl.querySelector("[data-bots-sub]").hidden);
    const errOn = !!(errEl && !errEl.hidden);
    const okOn = !!(okEl && !okEl.hidden);
    fe.hidden = !(subOpen && errOn);
    fo.hidden = !(subOpen && okOn && !errOn);
    if (subOpen && errOn) fe.querySelector(".bots-banner-text").textContent = errEl.querySelector(".bots-banner-text").textContent;
    if (subOpen && okOn) fo.querySelector(".bots-banner-text").textContent = okEl.querySelector(".bots-banner-text").textContent;
    wrap.hidden = fe.hidden && fo.hidden;
  }

  function showError(msg) {
    if (!rootEl) return;
    const errEl = rootEl.querySelector("[data-bots-err]");
    const okEl = rootEl.querySelector("[data-bots-notice]");
    if (okEl) okEl.hidden = true;
    if (errEl) {
      errEl.querySelector(".bots-banner-text").textContent = String(msg || "操作失败");
      errEl.hidden = false;
    }
    syncFloatBanners();
  }

  function showNotice(msg, isToast) {
    if (!rootEl) return;
    const errEl = rootEl.querySelector("[data-bots-err]");
    const okEl = rootEl.querySelector("[data-bots-notice]");
    if (errEl) errEl.hidden = true;
    if (okEl && msg) {
      okEl.querySelector(".bots-banner-text").textContent = String(msg);
      okEl.hidden = false;
      if (state.noticeTimer) clearTimeout(state.noticeTimer);
      state.noticeTimer = setTimeout(() => { try { if (okEl) okEl.hidden = true; syncFloatBanners(); } catch (_) {} }, 6500);
    } else if (okEl) {
      okEl.hidden = true;
    }
    syncFloatBanners();
    if (isToast) toast(msg, false);
  }

  function clearBanners() {
    if (!rootEl) return;
    const errEl = rootEl.querySelector("[data-bots-err]");
    const okEl = rootEl.querySelector("[data-bots-notice]");
    if (errEl) errEl.hidden = true;
    if (okEl) okEl.hidden = true;
    if (state.noticeTimer) { clearTimeout(state.noticeTimer); state.noticeTimer = null; }
    syncFloatBanners();
  }

  function setBtnBusy(btn, busy, busyText) {
    if (!btn) return;
    if (busy) {
      if (btn.dataset.origText == null) btn.dataset.origText = btn.textContent || "";
      btn.disabled = true;
      btn.textContent = busyText || "处理中…";
    } else {
      btn.disabled = false;
      if (btn.dataset.origText != null) { btn.textContent = btn.dataset.origText; delete btn.dataset.origText; }
    }
  }

  // ── DOM 构建与事件绑定 ─────────────────────────────────────
  function ensureDom() {
    if (rootEl && document.body.contains(rootEl)) return;
    rootEl = document.createElement("div");
    rootEl.className = "bots-root";
    rootEl.hidden = true;
    rootEl.innerHTML =
      '<div class="bots-backdrop" data-bots-act="close"></div>' +
      '<div class="bots-dialog" role="dialog" aria-modal="true" aria-label="Bots 专属搭档">' +
        '<div class="bots-head">' +
          '<div class="bots-head-icon">' + ICON_BOT + "</div>" +
          "<div><div class=\"bots-title\">Bots · 专属搭档</div>" +
          '<div class="bots-head-sub">跨项目共享（换窗口不丢）· 独立人格 SOUL · 长期记忆 MEMORY · 专属技能 · 隔离 Worker</div></div>' +
          '<span class="bots-spacer"></span>' +
          '<button type="button" class="bots-btn sm" data-bots-act="refresh-all">刷新列表</button>' +
          '<button type="button" class="bots-x" data-bots-act="close" title="关闭 (Esc)">×</button>' +
        "</div>" +
        '<div class="bots-banner-wrap">' +
          '<div class="bots-banner err" data-bots-err hidden><span class="bots-banner-text"></span><button type="button" class="bots-banner-close" data-bots-act="dismiss-err" title="关闭提示">×</button></div>' +
          '<div class="bots-banner ok" data-bots-notice hidden><span class="bots-banner-text"></span><button type="button" class="bots-banner-close" data-bots-act="dismiss-notice" title="关闭提示">×</button></div>' +
        "</div>" +
        '<div class="bots-main">' +
          '<aside class="bots-side">' +
            '<div class="bots-side-top">' +
              '<input type="text" class="bots-in" data-bots-search placeholder="搜索 Bot 名称 / 角色…" />' +
              '<button type="button" class="bots-btn primary" data-bots-act="open-create">＋ 新建 Bot</button>' +
              '<div class="bots-side-label"><span data-bots-count>加载中…</span><span>专属搭档</span></div>' +
            "</div>" +
            '<div class="bots-list" data-bots-list></div>' +
          "</aside>" +
          '<section class="bots-detail" data-bots-detail></section>' +
        "</div>" +
      "</div>" +
      '<div class="bots-sub" data-bots-sub hidden></div>' +
      '<div class="bots-float-banners" data-bots-float hidden>' +
        '<div class="bots-banner err" data-bots-float-err hidden><span class="bots-banner-text"></span><button type="button" class="bots-banner-close" data-bots-act="dismiss-float" title="关闭提示">×</button></div>' +
        '<div class="bots-banner ok" data-bots-float-ok hidden><span class="bots-banner-text"></span><button type="button" class="bots-banner-close" data-bots-act="dismiss-float" title="关闭提示">×</button></div>' +
      '</div>' +
      '<div class="bots-sub" data-bots-confirm hidden style="z-index:50"></div>';

    document.body.appendChild(rootEl);

    rootEl.addEventListener("click", onRootClick);
    rootEl.addEventListener("input", onRootInput);
    rootEl.addEventListener("change", onRootChange);
    rootEl.addEventListener("keydown", (e) => { e.stopPropagation(); });
    document.addEventListener("keydown", onGlobalKeydown, true);
  }

  function onGlobalKeydown(e) {
    if (!state.open || !rootEl || rootEl.hidden) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      if (typeof e.stopImmediatePropagation === "function") e.stopImmediatePropagation();
      const cEl = rootEl.querySelector("[data-bots-confirm]");
      if (cEl && !cEl.hidden) { resolveConfirm(false); return; }
      if (state.subMode) { requestCloseSub(); return; }
      requestClose();
      return;
    }
    if ((e.ctrlKey || e.metaKey) && !e.shiftKey && String(e.key).toLowerCase() === "s" && !state.subMode) {
      const t = e.target;
      if (t && t.hasAttribute && t.hasAttribute("data-soul-input") && state.selectedBotId && soulDirty()) {
        e.preventDefault();
        e.stopPropagation();
        saveSoul();
      } else if (t && t.hasAttribute && t.hasAttribute("data-mem-input") && state.selectedBotId && memDirty()) {
        e.preventDefault();
        e.stopPropagation();
        saveMemory();
      }
    }
  }

  // ── 确认对话框（Promise<boolean>） ────────────────────────
  function askConfirm(opts) {
    const o = opts || {};
    return new Promise((resolve) => {
      state.confirmResolve = resolve;
      const cEl = rootEl.querySelector("[data-bots-confirm]");
      cEl.innerHTML =
        '<div class="bots-sub-card sm" role="alertdialog" aria-modal="true">' +
          '<div class="bots-sub-head"><div class="bots-sub-title">' + esc(o.title || "确认操作") + "</div></div>" +
          '<div class="bots-sub-body"><div style="font-size:12.5px;line-height:1.65;white-space:pre-wrap;">' + esc(o.text || "") + "</div></div>" +
          '<div class="bots-sub-foot">' +
            '<button type="button" class="bots-btn" data-bots-confirm-choice="no">取消</button>' +
            '<button type="button" class="bots-btn ' + (o.danger ? "danger" : "primary") + '" data-bots-confirm-choice="yes">' + esc(o.okText || "确定") + "</button>" +
          "</div>" +
        "</div>";
      cEl.hidden = false;
    });
  }

  function resolveConfirm(val) {
    const cEl = rootEl && rootEl.querySelector("[data-bots-confirm]");
    if (cEl) { cEl.hidden = true; cEl.innerHTML = ""; }
    const fn = state.confirmResolve;
    state.confirmResolve = null;
    if (typeof fn === "function") fn(!!val);
  }

  // ── 开关与生命周期 ────────────────────────────────────────
  function openBots(opts) {
    ensureDom();
    clearBanners();
    state.open = true;
    rootEl.hidden = false;
    if (opts && (opts.botId || opts.id)) state.selectedBotId = String(opts.botId || opts.id);
    if (opts && opts.tab && TABS.indexOf(opts.tab) >= 0) state.tab = opts.tab;
    if (!state.pollTimer) state.pollTimer = setInterval(pollTick, 4000);
    bootstrap(opts && (opts.botId || opts.id) ? String(opts.botId || opts.id) : null);
  }

  function closeModal() {
    state.open = false;
    if (state.pollTimer) { clearInterval(state.pollTimer); state.pollTimer = null; }
    if (state.noticeTimer) { clearTimeout(state.noticeTimer); state.noticeTimer = null; }
    if (state.confirmResolve) resolveConfirm(false);
    closeSubImmediate();
    if (rootEl) rootEl.hidden = true;
  }

  async function requestClose() {
    if (state.subBusy && state.subMode === "create") {
      showNotice("正在创建 Bot，请稍候…");
      return;
    }
    if (isDirty()) {
      const ok = await askConfirm({ title: "放弃未保存的修改？", text: "SOUL.md 或 MEMORY.md 有未保存的修改，关闭面板后将丢弃这些草稿。", okText: "放弃并关闭", danger: true });
      if (!ok) return;
    }
    closeModal();
  }

  async function bootstrap(preferredBotId) {
    renderBotsList();
    await loadBots({ silent: !state.initialized });
    state.initialized = true;
    const ids = state.bots.map((b) => b.id);
    let target = preferredBotId || state.selectedBotId;
    if (!target || ids.indexOf(target) < 0) target = ids[0] || "";
    state.selectedBotId = target;
    renderBotsList();
    if (target) await loadDetail(target, { resetDrafts: true });
    else renderDetailEmpty();
  }

  async function pollTick() {
    if (!state.open || !rootEl || rootEl.hidden || state.detailLoading) return;
    if (document.visibilityState && document.visibilityState !== "visible") return;
    const anyRunning = (state.workers || []).some((w) => w && w.status === "running");
    if (state.tab !== "workers" && !anyRunning) return;
    if (state.pollBusy || !state.selectedBotId) return;
    state.pollBusy = true;
    const botId = state.selectedBotId;
    try {
      const r = await api("/api/bots/workers?bot_id=" + encodeURIComponent(botId), "GET");
      if (!state.open || botId !== state.selectedBotId) return;
      const nextWorkers = Array.isArray(r.workers) ? r.workers : [];
      const changed = JSON.stringify(nextWorkers) !== JSON.stringify(state.workers);
      state.workers = nextWorkers;
      const runningCount = nextWorkers.filter((w) => w.status === "running").length;
      if (state.detail && state.detail.bot) {
        state.detail.bot.active_workers = runningCount;
      }
      if (changed) {
        const b = state.bots.find((x) => x.id === botId);
        if (b) b.active_workers = runningCount;
        renderBotsList();
        if (state.tab === "workers") renderWorkerListOnly();
        renderWorkerTabCount();
      }
    } catch (_) {
      // 静默轮询失败不打断用户编辑
    } finally {
      state.pollBusy = false;
    }
  }

  // ── 列表加载与渲染 ────────────────────────────────────────
  async function loadBots(opts) {
    if (state.loadingBots) return;
    state.loadingBots = true;
    const btn = rootEl.querySelector('[data-bots-act="refresh-all"]');
    if (!opts || !opts.silent) setBtnBusy(btn, true, "刷新中…");
    try {
      const r = await api("/api/bots", "GET");
      state.bots = Array.isArray(r.bots) ? r.bots : [];
      renderBotsList();
    } catch (e) {
      showError(e && e.message ? e.message : e);
      if (!state.bots.length) renderBotsList();
    } finally {
      state.loadingBots = false;
      setBtnBusy(btn, false);
    }
  }

  function botCardHtml(b) {
    const active = b.id === state.selectedBotId ? " active" : "";
    const meta = [];
    if (b.running) meta.push('<span class="bots-badge point"><span class="bots-dot pulse"></span>对话中</span>');
    if (b.needs_you) meta.push('<span class="bots-badge warn">待你处理 ' + esc(b.needs_you) + "</span>");
    if (b.active_workers) meta.push('<span class="bots-badge">Worker ' + esc(b.active_workers) + "</span>");
    meta.push('<span>技能 ' + esc(b.skill_count != null ? b.skill_count : (b.skills || []).length) + "</span>");
    return (
      '<div class="bots-bot-item' + active + '" data-bots-act="select-bot" data-id="' + esc(b.id) + '" role="button" tabindex="0">' +
        '<div class="bots-avatar"' + avatarStyle(b.color) + ">" + esc(b.avatar || "🤖") + "</div>" +
        '<div class="bots-item-main">' +
          '<div class="bots-item-name-row"><span class="bots-item-name">' + esc(b.name || b.id) + "</span></div>" +
          '<div class="bots-item-role">' + esc(b.role || b.description || "专属 Bot") + "</div>" +
          '<div class="bots-item-meta">' + meta.join("") + "</div>" +
        "</div>" +
      "</div>"
    );
  }

  function renderBotsList() {
    if (!rootEl) return;
    const box = rootEl.querySelector("[data-bots-list]");
    const countEl = rootEl.querySelector("[data-bots-count]");
    if (countEl) countEl.textContent = state.bots.length + " 个 Bot";
    if (!box) return;
    const q = state.query.trim().toLowerCase();
    const list = state.bots.filter((b) => {
      if (!q) return true;
      return (String(b.name || "") + " " + String(b.role || "") + " " + String(b.description || "") + " " + String(b.id || "")).toLowerCase().indexOf(q) >= 0;
    });
    if (!state.bots.length) {
      box.innerHTML = '<div class="bots-empty" style="padding:24px 12px;">还没有专属 Bot<br><span class="bots-hint">点击上方「＋ 新建 Bot」从模板创建</span></div>';
      return;
    }
    if (!list.length) {
      box.innerHTML = '<div class="bots-empty" style="padding:24px 12px;">没有匹配「' + esc(state.query) + '」的 Bot</div>';
      return;
    }
    box.innerHTML = list.map(botCardHtml).join("");
  }

  function renderDetailEmpty() {
    const detail = rootEl.querySelector("[data-bots-detail]");
    detail.innerHTML =
      '<div class="bots-tab-body" style="display:flex;align-items:center;justify-content:center;">' +
        '<div class="bots-empty" style="max-width:420px;width:100%;">' +
          '<div style="font-size:30px;margin-bottom:8px;">🤖</div>' +
          "<div>选择左侧的 Bot 查看详情，或创建一个新搭档</div>" +
          '<div style="margin-top:14px;"><button type="button" class="bots-btn primary" data-bots-act="open-create">＋ 新建 Bot</button></div>' +
        "</div>" +
      "</div>";
  }

  async function fetchDetail(botId) {
    return api("/api/bots/get?id=" + encodeURIComponent(botId), "GET");
  }

  function applyDetail(data, resetDrafts) {
    state.detail = data;
    const bot = data.bot || {};
    const d = data;
    state.chats = Array.isArray(d.chats) ? d.chats : (Array.isArray(bot.chats) ? bot.chats : []);
    state.workers = Array.isArray(d.workers) ? d.workers : [];
    state.hasMemoryBackup = !!d.has_memory_backup;
    if (resetDrafts) {
      state.soulDraft = d.soul || "";
      state.soulSaved = d.soul || "";
      state.memDraft = d.memory || "";
      state.memSaved = d.memory || "";
      state.soulPreview = false;
      state.memPreview = false;
      state.lastAdded = "";
      state.expandedWorkers = {};
    }
  }

  async function loadDetail(botId, opts) {
    const resetDrafts = !opts || opts.resetDrafts !== false;
    const seq = ++state.detailSeq;
    state.selectedBotId = botId;
    state.detailLoading = true;
    state.detail = null;
    renderBotsList();
    renderDetailShell(true);
    clearBanners();
    try {
      const data = await fetchDetail(botId);
      if (!state.open || seq !== state.detailSeq || botId !== state.selectedBotId) return;
      applyDetail(data, resetDrafts);
      renderBotsList();
      renderDetailShell(false);
    } catch (e) {
      if (seq !== state.detailSeq) return;
      state.detail = null;
      renderDetailShell(false, e && e.message ? e.message : String(e));
      showError(e && e.message ? e.message : e);
    } finally {
      if (seq === state.detailSeq) state.detailLoading = false;
    }
  }

  async function refreshDetailKeepDrafts() {
    const botId = state.selectedBotId;
    if (!botId) return;
    try {
      const data = await fetchDetail(botId);
      if (!state.open || botId !== state.selectedBotId) return;
      const soulDraft = state.soulDraft, memDraft = state.memDraft;
      const soulSaved = state.soulSaved, memSaved = state.memSaved;
      applyDetail(data, false);
      state.soulDraft = soulDraft; state.soulSaved = soulSaved;
      state.memDraft = memDraft; state.memSaved = memSaved;
      const b = state.bots.find((x) => x.id === botId);
      if (b && data.bot) {
        Object.assign(b, data.bot);
      }
      renderBotsList();
      renderDetailHeaderOnly();
      renderTabCounts();
      renderTabBody();
    } catch (e) {
      showError(e && e.message ? e.message : e);
    }
  }

  function curBot() {
    return (state.detail && state.detail.bot) || {};
  }

  function renderDetailShell(loading, errorText) {
    const wrap = rootEl.querySelector("[data-bots-detail]");
    if (!loading && !state.detail && errorText) {
      wrap.innerHTML =
        '<div class="bots-tab-body"><div class="bots-empty">加载 Bot 详情失败：' + esc(errorText) +
          '<div style="margin-top:12px;"><button type="button" class="bots-btn sm" data-bots-act="reload-detail">重试</button></div></div></div>';
      return;
    }
    if (loading || !state.detail) {
      wrap.innerHTML = '<div class="bots-tab-body"><div class="bots-loading">正在加载 Bot 详情…</div></div>';
      return;
    }
    wrap.innerHTML =
      '<div class="bots-d-head">' +
        '<div class="bots-d-top" data-bots-d-top></div>' +
        '<div class="bots-tabs" role="tablist">' +
          TABS.map((t) => '<button type="button" role="tab" class="bots-tab' + (state.tab === t ? " active" : "") + '" data-bots-tab="' + t + '" data-tab-btn="' + t + '"></button>').join("") +
        "</div>" +
      "</div>" +
      '<div class="bots-tab-body" data-bots-tab-body></div>';
    renderDetailHeaderOnly();
    renderTabCounts();
    renderTabBody();
  }

  function renderDetailHeaderOnly() {
    if (!state.detail || !rootEl) return;
    const top = rootEl.querySelector("[data-bots-d-top]");
    if (!top) return;
    const b = curBot();
    const tags = [];
    tags.push('<span class="bots-badge">' + esc(b.id || "") + "</span>");
    if (b.model) tags.push('<span class="bots-badge">模型：' + esc(b.model) + "</span>");
    if (b.template) tags.push('<span class="bots-badge">模板：' + esc(b.template) + "</span>");
    if (b.running) tags.push('<span class="bots-badge point"><span class="bots-dot pulse"></span>会话运行中</span>');
    if (b.needs_you) tags.push('<span class="bots-badge warn">待审批 ' + esc(b.needs_you) + "</span>");
    top.innerHTML =
      '<div class="bots-avatar lg"' + avatarStyle(b.color) + ">" + esc(b.avatar || "🤖") + "</div>" +
      '<div class="bots-d-titlebox">' +
        '<div class="bots-d-name">' + esc(b.name || b.id) + "</div>" +
        '<div class="bots-d-role">' + esc(b.role || b.description || "") + "</div>" +
        '<div class="bots-d-tags">' + tags.join("") + "</div>" +
      "</div>" +
      '<div class="bots-d-actions">' +
        '<button type="button" class="bots-btn sm" data-bots-act="open-chat" data-sid="' + esc(b.home_session || "") + '">打开 Home Chat</button>' +
        '<button type="button" class="bots-btn sm primary" data-bots-act="quick-new-chat">＋ 新对话</button>' +
      "</div>";
  }

  function renderTabCounts() {
    if (!state.detail || !rootEl) return;
    const setTabHtml = (name, extra) => {
      const btn = rootEl.querySelector('[data-tab-btn="' + name + '"]');
      if (!btn) return;
      let dot = "";
      if (name === "soul" && soulDirty()) dot = '<span class="bots-dirty-dot" title="有未保存修改"></span>';
      if (name === "memory" && memDirty()) dot = '<span class="bots-dirty-dot" title="有未保存修改"></span>';
      btn.innerHTML = esc(TAB_LABELS[name]) + extra + dot;
      btn.title = TAB_GUIDES[name] || "";
    };
    setTabHtml("overview", "");
    setTabHtml("soul", "");
    setTabHtml("memory", "");
    setTabHtml("skills", '<span class="bots-tab-count">' + (state.detail.skills || []).length + "</span>");
    setTabHtml("chat", '<span class="bots-tab-count">' + state.chats.length + "</span>");
    renderWorkerTabCount();
  }

  function renderWorkerTabCount() {
    if (!rootEl || !state.detail) return;
    const btn = rootEl.querySelector('[data-tab-btn="workers"]');
    if (!btn) return;
    const running = state.workers.filter((w) => w.status === "running").length;
    btn.innerHTML = esc(TAB_LABELS.workers) + '<span class="bots-tab-count">' + (running ? running + " 运行中" : state.workers.length) + "</span>";
  }

  function setActiveTabButton() {
    if (!rootEl) return;
    rootEl.querySelectorAll("[data-tab-btn]").forEach((el) => {
      el.classList.toggle("active", el.getAttribute("data-tab-btn") === state.tab);
    });
  }

  function renderTabBody() {
    if (!rootEl || !state.detail) return;
    const body = rootEl.querySelector("[data-bots-tab-body]");
    if (!body) return;
    setActiveTabButton();
    renderTabCounts();
    switch (state.tab) {
      case "overview": body.innerHTML = overviewHtml(); break;
      case "soul": body.innerHTML = soulHtml(); break;
      case "memory": body.innerHTML = memoryHtml(); break;
      case "skills": body.innerHTML = skillsHtml(); renderSkillListOnly(); break;
      case "chat": body.innerHTML = chatHtml(); break;
      case "workers": body.innerHTML = workerShellHtml(); renderWorkerListOnly(); break;
      default: body.innerHTML = overviewHtml();
    }
    body.insertAdjacentHTML("afterbegin", '<div class="bots-tab-guide">' + esc(TAB_GUIDES[state.tab] || TAB_GUIDES.overview) + "</div>");
    const st = body.querySelector("[data-soul-input]");
    if (st) st.value = state.soulDraft;
    const mt = body.querySelector("[data-mem-input]");
    if (mt) mt.value = state.memDraft;
  }

  // ── 概览 ──────────────────────────────────────────────────
  function overviewHtml() {
    const b = curBot();
    const skills = state.detail.skills || [];
    const activeWorkers = state.workers.filter((w) => w.status === "running").length;
    const starters = Array.isArray(state.detail.starters) ? state.detail.starters : [];
    return (
      '<div class="bots-stats">' +
        '<div class="bots-stat"><div class="bots-stat-num">' + skills.length + '</div><div class="bots-stat-label">专属技能</div></div>' +
        '<div class="bots-stat"><div class="bots-stat-num">' + state.chats.length + '</div><div class="bots-stat-label">Bot 会话</div></div>' +
        '<div class="bots-stat"><div class="bots-stat-num' + (activeWorkers ? " point" : "") + '">' + activeWorkers + '</div><div class="bots-stat-label">运行中 Worker</div></div>' +
        '<div class="bots-stat"><div class="bots-stat-num">' + Array.from(state.memSaved || "").length + '</div><div class="bots-stat-label">长期记忆字数</div></div>' +
        '<div class="bots-stat"><div class="bots-stat-num' + (b.needs_you ? " point" : "") + '">' + (b.needs_you || 0) + '</div><div class="bots-stat-label">待处理审批</div></div>' +
      "</div>" +
      '<div class="bots-card">' +
        '<div class="bots-card-head"><span class="bots-card-title">基本资料</span><span class="bots-card-sub">保存后立即作用于 Home 会话与 Worker 人格</span></div>' +
        '<div class="bots-grid">' +
          '<div class="bots-field"><label>Bot 名称 *</label><input type="text" class="bots-in" data-ov="name" maxlength="80" value="' + esc(b.name || "") + '" /></div>' +
          '<div class="bots-field"><label>角色定位 role（会注入 AgentProfile.role）</label><input type="text" class="bots-in" data-ov="role" value="' + esc(b.role || "") + '" /></div>' +
          '<div class="bots-field"><label>头像 Emoji</label><input type="text" class="bots-in" data-ov="avatar" maxlength="8" value="' + esc(b.avatar || "") + '" /></div>' +
          '<div class="bots-field"><label>主题色</label><div class="bots-color-row"><input type="color" class="bots-color-pick" data-ov-color-pick value="' + esc(safeHex(b.color)) + '" /><input type="text" class="bots-in mono" data-ov="color" data-ov-color-text value="' + esc(b.color || "") + '" placeholder="#c26a45" /></div></div>' +
          '<div class="bots-field full"><label>默认模型（可选，留空跟随全局默认）</label><input type="text" class="bots-in mono" data-ov="model" value="' + esc(b.model || "") + '" placeholder="例如 claude-sonnet-4 / 留空跟随系统默认" /></div>' +
        "</div>" +
        '<div class="bots-actions">' +
          '<button type="button" class="bots-btn primary" data-bots-act="save-overview">保存基本资料</button>' +
          '<button type="button" class="bots-btn" data-bots-act="reload-detail">重置表单</button>' +
        "</div>" +
      "</div>" +
      '<div class="bots-card">' +
        '<div class="bots-card-title" style="margin-bottom:8px;">元信息</div>' +
        '<div class="bots-kv-table">' +
          '<span class="k">简介</span><span class="v">' + esc(b.description || "—") + "</span>" +
          '<span class="k">Bot ID</span><span class="v">' + esc(b.id || "") + "</span>" +
          '<span class="k">Home 会话</span><span class="v">' + esc(b.home_session || "") + ' <button type="button" class="bots-btn sm ghost" data-bots-act="copy" data-copy="' + esc(b.home_session || "") + '">复制</button></span>' +
          '<span class="k">创建时间</span><span class="v">' + esc(fmtTime(b.created_at)) + "</span>" +
          '<span class="k">最近更新</span><span class="v">' + esc(fmtTime(b.updated_at)) + "</span>" +
        "</div>" +
      "</div>" +
      '<div class="bots-card">' +
        '<div class="bots-card-head"><span class="bots-card-title">开场白建议</span><span class="bots-card-sub">点击后切换到主聊天窗口 Home 会话并填入输入框（不会自动发送）</span></div>' +
        (starters.length
          ? '<div class="bots-starters">' + starters.map((s, i) =>
              '<div class="bots-starter"><span class="bots-starter-text">' + esc(s) + '</span><button type="button" class="bots-btn sm" data-bots-act="use-starter" data-idx="' + i + '">带入会话 →</button></div>'
            ).join("") + "</div>"
          : '<div class="bots-hint">当前模板暂无预设开场白，可直接打开 Home Chat 开始对话。</div>') +
      "</div>"
    );
  }

  async function saveOverview(btn) {
    const botId = state.selectedBotId;
    if (!botId || state.subBusy) return;
    const body = { bot_id: botId };
    rootEl.querySelectorAll("[data-ov]").forEach((el) => {
      body[el.getAttribute("data-ov")] = el.value;
    });
    if (!String(body.name || "").trim()) { showError("Bot 名称不能为空"); return; }
    setBtnBusy(btn, true, "保存中…");
    try {
      await api("/api/bots/update", "POST", body);
      refreshSessionTreeSafe();
      await loadBots({ silent: true });
      await refreshDetailKeepDrafts();
      showNotice("基本资料已保存", false);
    } catch (e) {
      showError(e && e.message ? e.message : e);
    } finally {
      setBtnBusy(btn, false);
    }
  }

  // ── SOUL ──────────────────────────────────────────────────
  function soulHtml() {
    const dirty = soulDirty();
    return (
      '<div class="bots-card">' +
        '<div class="bots-toolbar" style="margin-bottom:8px;">' +
          '<span class="bots-card-title">SOUL.md</span>' +
          (dirty ? '<span class="bots-badge point">未保存修改</span>' : '<span class="bots-badge">已同步</span>') +
          '<span class="bots-hint" data-soul-count>' + Array.from(state.soulDraft || "").length + ' 字</span>' +
          '<span class="bots-spacer"></span>' +
          '<button type="button" class="bots-btn sm" data-bots-act="toggle-soul-preview">' + (state.soulPreview ? "继续编辑" : "预览") + "</button>" +
          '<button type="button" class="bots-btn sm" data-bots-act="revert-soul"' + (dirty ? "" : " disabled") + '>撤销本地修改</button>' +
          '<button type="button" class="bots-btn sm primary" data-bots-act="save-soul"' + (dirty ? "" : " disabled") + '>保存 SOUL.md (Ctrl+S)</button>' +
        "</div>" +
        '<div class="bots-hint" style="margin-bottom:8px;">该文件作为附加人格指令（system_extra）注入 Bot 对话与隔离 Worker，保留主系统完整的工具使用与流程规范；支持 Markdown。</div>' +
        (state.soulPreview
          ? renderMarkdownLite(state.soulDraft)
          : '<textarea class="bots-ta editor mono" data-soul-input spellcheck="false">' + esc(state.soulDraft) + "</textarea>") +
      "</div>"
    );
  }

  function syncSoulMemDirtyChrome() {
    if (!rootEl) return;
    renderTabCounts();
    const body = rootEl.querySelector("[data-bots-tab-body]");
    if (!body) return;
    if (state.tab === "soul") {
      const dirty = soulDirty();
      const badge = body.querySelector(".bots-toolbar .bots-badge");
      if (badge) {
        badge.className = "bots-badge" + (dirty ? " point" : "");
        badge.textContent = dirty ? "未保存修改" : "已同步";
      }
      const cnt = body.querySelector("[data-soul-count]");
      if (cnt) cnt.textContent = Array.from(state.soulDraft || "").length + " 字";
      const rev = body.querySelector('[data-bots-act="revert-soul"]');
      const sav = body.querySelector('[data-bots-act="save-soul"]');
      if (rev) rev.disabled = !dirty;
      if (sav) sav.disabled = !dirty;
    } else if (state.tab === "memory") {
      const dirty = memDirty();
      const badge = body.querySelector(".bots-toolbar .bots-badge.mem-state");
      if (badge) {
        badge.className = "bots-badge mem-state" + (dirty ? " point" : "");
        badge.textContent = dirty ? "未保存修改" : "已同步";
      }
      const cnt = body.querySelector("[data-mem-count]");
      if (cnt) cnt.textContent = Array.from(state.memDraft || "").length + " 字";
      const rev = body.querySelector('[data-bots-act="revert-mem"]');
      const sav = body.querySelector('[data-bots-act="save-mem"]');
      if (rev) rev.disabled = !dirty;
      if (sav) sav.disabled = !dirty;
    }
  }

  async function saveSoul() {
    const botId = state.selectedBotId;
    if (!botId) return;
    const btn = rootEl.querySelector('[data-bots-act="save-soul"]');
    setBtnBusy(btn, true, "保存中…");
    try {
      await api("/api/bots/update", "POST", { bot_id: botId, soul: state.soulDraft });
      state.soulSaved = state.soulDraft;
      const b = curBot();
      if (b && b.updated_at != null) b.updated_at = Date.now();
      showNotice("SOUL.md 已保存，后续 Bot 对话与 Worker 立即生效", true);
      syncSoulMemDirtyChrome();
    } catch (e) {
      showError(e && e.message ? e.message : e);
      setBtnBusy(btn, false);
    }
  }

  // ── 长期记忆 ──────────────────────────────────────────────
  function memoryHtml() {
    const dirty = memDirty();
    return (
      (state.lastAdded
        ? '<div class="bots-card flat">' +
            '<div class="bots-card-head"><span class="bots-card-title">本次整理新增内容</span><span class="bots-spacer"></span><button type="button" class="bots-btn sm ghost" data-bots-act="dismiss-added">隐藏</button></div>' +
            '<pre class="bots-pre" style="max-height:200px;">' + esc(state.lastAdded) + "</pre>" +
          "</div>"
        : "") +
      '<div class="bots-card">' +
        '<div class="bots-toolbar" style="margin-bottom:8px;">' +
          '<span class="bots-card-title">MEMORY.md</span>' +
          '<span class="bots-badge mem-state' + (dirty ? " point" : "") + '">' + (dirty ? "未保存修改" : "已同步") + "</span>" +
          '<span class="bots-hint" data-mem-count>' + Array.from(state.memDraft || "").length + ' 字</span>' +
          (state.hasMemoryBackup ? '<span class="bots-badge ok">有 .bak 备份</span>' : '<span class="bots-badge">无备份</span>') +
          '<span class="bots-spacer"></span>' +
          '<button type="button" class="bots-btn sm" data-bots-act="toggle-mem-preview">' + (state.memPreview ? "继续编辑" : "预览") + "</button>" +
          '<button type="button" class="bots-btn sm" data-bots-act="open-consolidate">✨ 整理记忆</button>' +
          '<button type="button" class="bots-btn sm" data-bots-act="undo-memory"' + (state.hasMemoryBackup ? "" : " disabled") + '>撤销上次保存</button>' +
          '<button type="button" class="bots-btn sm" data-bots-act="revert-mem"' + (dirty ? "" : " disabled") + '>还原草稿</button>' +
          '<button type="button" class="bots-btn sm primary" data-bots-act="save-mem"' + (dirty ? "" : " disabled") + '>保存记忆 (Ctrl+S)</button>' +
        "</div>" +
        '<div class="bots-hint" style="margin-bottom:8px;">每次保存或整理都会自动备份到 MEMORY.md.bak；「撤销上次保存」会把当前文件存入 .bak2 后恢复 .bak。整理记忆会调用 LLM 从指定会话提炼要点并追加。</div>' +
        (state.memPreview
          ? renderMarkdownLite(state.memDraft)
          : '<textarea class="bots-ta editor mono" data-mem-input spellcheck="false">' + esc(state.memDraft) + "</textarea>") +
      "</div>"
    );
  }

  async function saveMemory() {
    const botId = state.selectedBotId;
    if (!botId) return;
    const btn = rootEl.querySelector('[data-bots-act="save-mem"]');
    setBtnBusy(btn, true, "保存中…");
    try {
      await api("/api/bots/update", "POST", { bot_id: botId, memory: state.memDraft });
      state.memSaved = state.memDraft;
      state.hasMemoryBackup = true;
      showNotice("MEMORY.md 已保存（旧版本已备份至 MEMORY.md.bak）", true);
      if (state.tab === "memory") renderTabBody();
      else syncSoulMemDirtyChrome();
      loadBots({ silent: true });
    } catch (e) {
      showError(e && e.message ? e.message : e);
      setBtnBusy(btn, false);
    }
  }

  async function undoMemory(btn) {
    const botId = state.selectedBotId;
    if (!botId || !state.hasMemoryBackup) return;
    if (memDirty()) {
      const okDirty = await askConfirm({ title: "存在未保存草稿", text: "当前编辑器里有未保存的修改。执行「撤销上次保存」会丢弃编辑器草稿并载入 .bak 中的内容。是否继续？", okText: "继续撤销", danger: true });
      if (!okDirty) return;
    }
    const ok = await askConfirm({ title: "撤销上次保存的记忆？", text: "将用 MEMORY.md.bak 覆盖当前 MEMORY.md（当前内容会先存入 MEMORY.md.bak2 防丢失）。", okText: "确认撤销" });
    if (!ok) return;
    setBtnBusy(btn, true, "恢复中…");
    try {
      const r = await api("/api/bots/memory/undo", "POST", { bot_id: botId });
      if (botId !== state.selectedBotId) return;
      state.memDraft = r.memory || "";
      state.memSaved = r.memory || "";
      state.hasMemoryBackup = r.has_memory_backup !== false;
      state.lastAdded = "";
      if (state.tab === "memory") renderTabBody();
      showNotice("已恢复 .bak 备份内容（覆盖前内容保存在 .bak2）", true);
      loadBots({ silent: true });
    } catch (e) {
      showError(e && e.message ? e.message : e);
    } finally {
      setBtnBusy(btn, false);
    }
  }

  // ── 整理记忆子弹层 ────────────────────────────────────────
  function openConsolidate() {
    state.subMode = "consolidate";
    state.consolidateBusy = false;
    renderSub();
  }

  function consolidateSubHtml() {
    const opts = state.chats.map((c) =>
      '<option value="' + esc(c.session_id) + '"' + (c.session_id === curBot().home_session ? " selected" : "") + ">" + esc(c.title || c.session_id) + (c.kind === "home" ? "（Home）" : "") + "</option>"
    ).join("");
    const dirtyWarn = memDirty()
      ? '<div class="bots-banner err" style="margin:0 0 12px;">当前编辑器有未保存草稿。整理基于服务端已保存的 MEMORY.md，完成后编辑器会更新为整理后的全文（草稿需先保存或丢弃）。</div>'
      : "";
    return (
      '<div class="bots-sub-card" role="dialog" aria-modal="true">' +
        '<div class="bots-sub-head"><div class="bots-sub-title">✨ 整理长期记忆（Consolidation）</div><button type="button" class="bots-x" data-bots-act="close-sub" ' + (state.consolidateBusy ? "disabled" : "") + ">×</button></div>" +
        '<div class="bots-sub-body">' +
          dirtyWarn +
          '<div class="bots-field"><label>从哪个 Bot 会话提炼最近对话？</label><select class="bots-sel" data-cs-session>' + (opts || '<option value="">（使用 Home 会话）</option>') + "</select></div>" +
          '<div class="bots-hint" style="margin-top:10px;">后端会读取该会话最近的对话记录，调用模型提炼「用户偏好 / 已确认决策 / 重要事实」等要点（≤1200 字），追加到 MEMORY.md 末尾并自动备份。该过程需要调用 LLM，可能需要数十秒，请耐心等待。</div>' +
        "</div>" +
        '<div class="bots-sub-foot">' +
          '<button type="button" class="bots-btn" data-bots-act="close-sub" ' + (state.consolidateBusy ? "disabled" : "") + ">取消</button>" +
          '<button type="button" class="bots-btn primary" data-bots-act="run-consolidate" ' + (state.consolidateBusy ? "disabled" : "") + ">" + (state.consolidateBusy ? "正在提炼记忆…" : "开始提炼并追加") + "</button>" +
        "</div>" +
      "</div>"
    );
  }

  async function runConsolidate(btn) {
    if (state.consolidateBusy) return;
    const botId = state.selectedBotId;
    const sel = rootEl.querySelector("[data-cs-session]");
    const sid = sel && sel.value ? sel.value : curBot().home_session;
    state.consolidateBusy = true;
    renderSub();
    clearBanners();
    try {
      const body = { bot_id: botId };
      if (sid) body.session_id = sid;
      const r = await api("/api/bots/memory/consolidate", "POST", body);
      state.consolidateBusy = false;
      closeSubImmediate();
      if (!state.open || botId !== state.selectedBotId) return;
      state.memDraft = r.memory || state.memDraft;
      state.memSaved = r.memory || state.memSaved;
      state.hasMemoryBackup = r.has_memory_backup !== false;
      state.lastAdded = r.added || "";
      if (state.tab !== "memory") state.tab = "memory";
      renderDetailShell(false);
      showNotice("长期记忆整理完成：新增要点已追加并自动备份，可在 MEMORY.md 中继续编辑或撤销。", true);
      loadBots({ silent: true });
    } catch (e) {
      state.consolidateBusy = false;
      if (!state.open) return;
      if (state.subMode === "consolidate") renderSub();
      showError(e && e.message ? e.message : e);
    }
  }

  // ── 专属技能 ──────────────────────────────────────────────
  function skillsHtml() {
    return (
      '<div class="bots-toolbar">' +
        '<input type="text" class="bots-in" data-skill-search placeholder="搜索技能名 / 描述…" value="' + esc(state.skillQuery) + '" />' +
        '<span class="bots-spacer"></span>' +
        '<button type="button" class="bots-btn sm" data-bots-act="open-import">⇩ 从全局技能池导入</button>' +
        '<button type="button" class="bots-btn sm primary" data-bots-act="open-skill-new">＋ 新建技能</button>' +
      "</div>" +
      '<div data-skill-list></div>'
    );
  }

  function renderSkillListOnly() {
    if (!rootEl || !state.detail) return;
    const box = rootEl.querySelector("[data-skill-list]");
    if (!box) return;
    const skills = state.detail.skills || [];
    const q = state.skillQuery.trim().toLowerCase();
    const list = skills.filter((s) => !q || (String(s.name || "") + " " + String(s.description || "")).toLowerCase().indexOf(q) >= 0);
    if (!skills.length) {
      box.innerHTML = '<div class="bots-empty">该 Bot 还没有专属技能<br><span class="bots-hint">新建技能，或从全局技能池导入现有 SKILL.md</span></div>';
      return;
    }
    if (!list.length) {
      box.innerHTML = '<div class="bots-empty">没有匹配的技能</div>';
      return;
    }
    box.innerHTML = '<div class="bots-skill-list">' + list.map((s) =>
      '<div class="bots-skill-card">' +
        '<div class="bots-skill-main">' +
          '<div class="bots-skill-name">' + esc(s.name) + "</div>" +
          '<div class="bots-skill-desc">' + esc(s.description || "（无描述）") + "</div>" +
        "</div>" +
        '<div style="display:flex;gap:6px;flex:0 0 auto;">' +
          '<button type="button" class="bots-btn sm" data-bots-act="edit-skill" data-name="' + esc(s.name) + '">编辑</button>' +
          '<button type="button" class="bots-btn sm danger" data-bots-act="delete-skill" data-name="' + esc(s.name) + '">删除</button>' +
        "</div>" +
      "</div>"
    ).join("") + "</div>";
  }

  function stripFrontmatter(text) {
    const s = String(text || "").replace(/\r\n/g, "\n");
    if (s.split("\n")[0].trim() !== "---") return s;
    const lines = s.split("\n");
    for (let i = 1; i < lines.length; i++) {
      if (lines[i].trim() === "---") return lines.slice(i + 1).join("\n").replace(/^\n+/, "");
    }
    return s;
  }

  function openSkillEditor(mode, skill) {
    if (mode === "edit" && skill) {
      state.skillEdit = { mode: "edit", origName: skill.name, name: skill.name, description: skill.description || "", content: stripFrontmatter(skill.content || "") };
    } else {
      state.skillEdit = { mode: "new", origName: "", name: "", description: "", content: "# 技能标题\n\n## 适用场景\n\n## 操作步骤\n1. \n\n## 输出格式\n" };
    }
    state.subMode = "skill";
    state.subBusy = false;
    renderSub();
  }

  function skillSubHtml() {
    const se = state.skillEdit || { mode: "new", name: "", description: "", content: "" };
    const isEdit = se.mode === "edit";
    return (
      '<div class="bots-sub-card lg" role="dialog" aria-modal="true">' +
        '<div class="bots-sub-head"><div class="bots-sub-title">' + (isEdit ? "编辑专属技能：" + esc(se.name) : "新建专属技能") + '</div><button type="button" class="bots-x" data-bots-act="close-sub">×</button></div>' +
        '<div class="bots-sub-body">' +
          '<div class="bots-grid">' +
            '<div class="bots-field full"><label>技能目录名（小写字母 a-z、数字、连字符 -，≤64 字符）*</label><input type="text" class="bots-in mono" data-sk-name value="' + esc(se.name) + '"' + (isEdit ? " readonly" : "") + ' placeholder="例如 code-review" />' +
              '<div class="bots-hint">' + (isEdit ? "目录名不可直接修改；如需改名请新建技能后删除旧技能。" : "后端会自动规范化大小写与非字母数字字符。") + "</div></div>" +
            '<div class="bots-field full"><label>技能描述 description（注入给模型的能力摘要）</label><input type="text" class="bots-in" data-sk-desc value="' + esc(se.description) + '" placeholder="一句话说明技能用途与触发时机" /></div>' +
            '<div class="bots-field full"><label>SKILL.md 正文（Markdown，frontmatter 由后端自动生成与规范化）</label><textarea class="bots-ta mono" rows="14" data-sk-content spellcheck="false">' + esc(se.content) + "</textarea></div>" +
          "</div>" +
        "</div>" +
        '<div class="bots-sub-foot">' +
          '<button type="button" class="bots-btn" data-bots-act="close-sub" ' + (state.subBusy ? "disabled" : "") + ">取消</button>" +
          '<button type="button" class="bots-btn primary" data-bots-act="save-skill" ' + (state.subBusy ? "disabled" : "") + ">" + (state.subBusy ? "保存中…" : "保存技能") + "</button>" +
        "</div>" +
      "</div>"
    );
  }

  async function saveSkill() {
    if (state.subBusy || !state.skillEdit || !state.selectedBotId) return;
    const nameEl = rootEl.querySelector("[data-sk-name]");
    const descEl = rootEl.querySelector("[data-sk-desc]");
    const contentEl = rootEl.querySelector("[data-sk-content]");
    const name = nameEl ? nameEl.value.trim() : "";
    const description = descEl ? descEl.value : "";
    const content = contentEl ? contentEl.value : "";
    if (!name) { showError("技能名不能为空"); return; }
    state.subBusy = true;
    const btn = rootEl.querySelector('[data-bots-act="save-skill"]');
    setBtnBusy(btn, true, "保存中…");
    try {
      const botId = state.selectedBotId;
      await api("/api/bots/skill/save", "POST", { bot_id: botId, name, description, content });
      state.subBusy = false;
      closeSubImmediate();
      await refreshDetailKeepDrafts();
      showNotice("技能已保存：" + name, true);
      loadBots({ silent: true });
    } catch (e) {
      state.subBusy = false;
      showError(e && e.message ? e.message : e);
      if (state.subMode === "skill") renderSub();
    }
  }

  async function deleteSkill(name, btn) {
    const botId = state.selectedBotId;
    if (!botId) return;
    const ok = await askConfirm({ title: "删除专属技能？", text: "确定删除技能「" + name + "」？\n后端仅删除 SKILL.md 文件（若技能目录内还有参考文件会保留目录，绝不递归删除）。", okText: "删除技能", danger: true });
    if (!ok) return;
    setBtnBusy(btn, true, "删除中…");
    try {
      await api("/api/bots/skill/delete", "POST", { bot_id: botId, name });
      await refreshDetailKeepDrafts();
      showNotice("已删除技能：" + name, false);
      loadBots({ silent: true });
    } catch (e) {
      showError(e && e.message ? e.message : e);
      setBtnBusy(btn, false);
    }
  }

  function openImport() {
    state.subMode = "import";
    state.importQuery = "";
    state.importLoading = true;
    state.importLoaded = false;
    state.importPool = [];
    renderSub();
    loadImportPool();
  }

  async function loadImportPool() {
    try {
      const r = await api("/api/skills", "GET");
      state.importPool = Array.isArray(r.skills) ? r.skills : [];
    } catch (e) {
      state.importPool = [];
      showError("加载全局技能列表失败：" + (e && e.message ? e.message : e) + "（仍可手动输入目录名导入）");
    } finally {
      state.importLoading = false;
      state.importLoaded = true;
      if (state.subMode === "import") renderImportPoolList();
    }
  }

  function validSafeDir(name) {
    if (!name || name.length > 64 || name.trim() !== name || name === "." || name.indexOf("..") >= 0) return false;
    return /^[A-Za-z0-9_\-\u3400-\u4dbf\u4e00-\u9fff]+$/.test(name);
  }

  function importSubHtml() {
    return (
      '<div class="bots-sub-card lg" role="dialog" aria-modal="true">' +
        '<div class="bots-sub-head"><div class="bots-sub-title">⇩ 从全局技能池导入到当前 Bot</div><button type="button" class="bots-x" data-bots-act="close-sub">×</button></div>' +
        '<div class="bots-sub-body">' +
          '<div class="bots-card flat" style="padding:10px 12px;margin-bottom:10px;">' +
            '<div class="bots-hint" style="margin-bottom:6px;">手动指定全局技能目录名（支持字母数字、-、_、中文，不能含点或路径分隔符）：</div>' +
            '<div style="display:flex;gap:8px;"><input type="text" class="bots-in mono" data-imp-manual placeholder="例如 repo-explorer 或 代码审查" /><button type="button" class="bots-btn primary" data-bots-act="import-manual" style="flex:0 0 auto;">导入</button></div>' +
          "</div>" +
          '<div class="bots-field"><label>搜索全局技能池</label><input type="text" class="bots-in" data-imp-search value="' + esc(state.importQuery) + '" placeholder="输入技能名或描述过滤…" /></div>' +
          '<div data-imp-list></div>' +
        "</div>" +
        '<div class="bots-sub-foot"><button type="button" class="bots-btn" data-bots-act="close-sub">关闭</button></div>' +
      "</div>"
    );
  }

  function renderImportPoolList() {
    if (!rootEl || state.subMode !== "import") return;
    const box = rootEl.querySelector("[data-imp-list]");
    if (!box) return;
    if (state.importLoading) { box.innerHTML = '<div class="bots-loading">正在加载全局技能池…</div>'; return; }
    const q = state.importQuery.trim().toLowerCase();
    const importedSet = {};
    (state.detail && state.detail.skills || []).forEach((s) => { importedSet[s.name] = true; });
    const list = state.importPool.filter((s) => {
      if (!s || !s.name) return false;
      if (!q) return true;
      return (String(s.name) + " " + String(s.description || "")).toLowerCase().indexOf(q) >= 0;
    });
    if (!list.length) {
      box.innerHTML = '<div class="bots-empty" style="margin-top:10px;padding:22px;">' + (state.importPool.length ? "没有匹配的全局技能" : "全局技能池为空或暂未发现技能（可在上方手动输入目录名重试）") + "</div>";
      return;
    }
    box.innerHTML = '<div class="bots-pool-list">' + list.slice(0, 120).map((s) => {
      const okName = validSafeDir(s.name);
      return (
        '<div class="bots-pool-row">' +
          '<div class="bots-pool-main">' +
            '<div class="bots-pool-name">' + esc(s.name) + (importedSet[s.name] ? ' <span class="bots-badge ok">已导入</span>' : "") + "</div>" +
            '<div class="bots-pool-desc" title="' + esc(s.description || "") + '">' + esc(s.description || "") + "</div>" +
          "</div>" +
          '<button type="button" class="bots-btn sm' + (importedSet[s.name] ? "" : " primary") + '" data-bots-act="import-one" data-name="' + esc(s.name) + '"' + (okName ? "" : ' disabled title="目录名含特殊字符，无法通过后端安全校验"') + ">导入</button>" +
        "</div>"
      );
    }).join("") + (list.length > 120 ? '<div class="bots-hint" style="padding:6px 2px;">结果较多，仅显示前 120 条，请用搜索缩小范围。</div>' : "") + "</div>";
  }

  async function importOne(name, btn) {
    const botId = state.selectedBotId;
    if (!botId || !name) return;
    if (!validSafeDir(name)) { showError("全局技能名只允许字母数字、`-`、`_` 和中文，不能含路径或 `..`"); return; }
    const exists = (state.detail.skills || []).some((s) => s.name === name);
    if (exists) {
      const ok = await askConfirm({ title: "覆盖同名技能？", text: "当前 Bot 已有技能「" + name + "」，导入将覆盖其 SKILL.md。是否继续？", okText: "覆盖导入" });
      if (!ok) return;
    }
    const orig = btn ? btn.textContent : "";
    if (btn) { btn.disabled = true; btn.textContent = "导入中…"; }
    try {
      await api("/api/bots/skill/import", "POST", { bot_id: botId, name });
      await refreshDetailKeepDrafts();
      if (state.subMode === "import") renderImportPoolList();
      showNotice("已导入技能：" + name, true);
      loadBots({ silent: true });
    } catch (e) {
      showError(e && e.message ? e.message : e);
      if (btn && document.body.contains(btn)) { btn.disabled = false; btn.textContent = orig; }
    }
  }

  // ── 对话 ──────────────────────────────────────────────────
  function chatHtml() {
    const home = curBot().home_session || "";
    const rows = state.chats.map((c) => {
      const isHome = c.kind === "home" || c.session_id === home;
      const badges = [];
      if (isHome) badges.push('<span class="bots-badge point">Home Chat</span>');
      else badges.push('<span class="bots-badge">独立对话</span>');
      if (c.running) badges.push('<span class="bots-badge point"><span class="bots-dot pulse"></span>运行中</span>');
      if (c.needs_you) badges.push('<span class="bots-badge warn">待你回答 ' + esc(c.needs_you) + "</span>");
      return (
        '<div class="bots-chat-card">' +
          '<div style="flex:1 1 auto;min-width:0;">' +
            '<div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;"><span class="bots-chat-title">' + esc(c.title || c.session_id) + "</span>" + badges.join("") + "</div>" +
            '<div class="bots-chat-meta"><span class="mono">' + esc(c.session_id) + "</span>" + (c.updated_at ? "<span>更新于 " + esc(relTime(c.updated_at)) + "</span>" : "") + "</div>" +
          "</div>" +
          '<div style="display:flex;gap:6px;flex-wrap:wrap;flex:0 0 auto;">' +
            '<button type="button" class="bots-btn sm primary" data-bots-act="open-chat" data-sid="' + esc(c.session_id) + '">进入对话 →</button>' +
            '<button type="button" class="bots-btn sm ghost" data-bots-act="copy" data-copy="' + esc(c.session_id) + '">复制 ID</button>' +
            (!isHome ? '<button type="button" class="bots-btn sm danger" data-bots-act="close-chat" data-sid="' + esc(c.session_id) + '">关闭</button>' : "") +
          "</div>" +
        "</div>"
      );
    }).join("");
    return (
      '<div class="bots-card">' +
        '<div class="bots-card-head"><span class="bots-card-title">新建独立对话</span><span class="bots-card-sub">复用主聊天窗口（顶部显示 Bot 标识），独立上下文并自动注入 SOUL 与全量干活工具</span></div>' +
        '<div style="display:flex;gap:8px;">' +
          '<input type="text" class="bots-in" data-chat-title maxlength="80" placeholder="独立对话标题（可选，留空自动命名）" />' +
          '<button type="button" class="bots-btn primary" data-bots-act="new-chat" style="flex:0 0 auto;">＋ 新建并进入</button>' +
        "</div>" +
      "</div>" +
      '<div class="bots-sec-title">Bot 会话列表 <span class="bots-hint">（Home Chat 为主会话不可关闭；独立对话可关闭归档）</span></div>' +
      (state.chats.length ? '<div class="bots-chat-list">' + rows + "</div>" : '<div class="bots-empty">暂无会话，点击「打开 Home Chat」开始第一次对话</div>')
    );
  }

  async function openChatInMain(sid, prefill) {
    if (!sid) { showError("缺少会话 ID"); return; }
    if (isDirty()) {
      const ok = await askConfirm({ title: "离开 Bots 面板？", text: "当前有未保存的 SOUL.md 或 MEMORY.md 修改，切换到主聊天将丢弃这些草稿。", okText: "丢弃草稿并切换", danger: true });
      if (!ok) return;
    }
    const b = curBot() || {};
    try { sessionStorage.setItem("rsi.botChatBanner", JSON.stringify({ botId: state.selectedBotId || b.id || "", botName: b.name || b.id || "Bot", avatar: b.avatar || "🤖", sid })); } catch (_) {}
    closeModal();
    const okSwitch = switchToMainSession(sid);
    refreshSessionTreeSafe();
    setTimeout(() => syncBotChatBanner(), 50);
    if (prefill) {
      const filled = prefillComposer(prefill);
      toast(filled ? "已切换会话并填入输入框，按发送键即可对话" : "已切换会话，但未能定位主输入框", !filled);
    } else if (okSwitch) {
      toast("已切换到 Bot 会话");
    }
  }

  async function createChatAndOpen(btn) {
    const botId = state.selectedBotId;
    if (!botId) return;
    const input = rootEl.querySelector("[data-chat-title]");
    const title = input ? input.value.trim() : "";
    setBtnBusy(btn, true, "创建中…");
    try {
      const body = { bot_id: botId };
      if (title) body.title = title;
      const r = await api("/api/bots/chat/new", "POST", body);
      refreshSessionTreeSafe();
      const sid = r.session_id;
      if (!sid) throw new Error("后端未返回 session_id");
      await openChatInMain(sid, "");
      // openChatInMain 若因未保存确认被取消，恢复按钮
      if (rootEl && !rootEl.hidden) setBtnBusy(btn, false);
    } catch (e) {
      showError(e && e.message ? e.message : e);
      setBtnBusy(btn, false);
    }
  }

  async function closeChat(sid, btn) {
    const botId = state.selectedBotId;
    if (!botId || !sid) return;
    const ok = await askConfirm({ title: "关闭并归档该对话？", text: "会话「" + sid + "」将被归档并标记为关闭，不再出现在 Bot 活跃会话列表中（Home Chat 不受影响）。", okText: "关闭归档", danger: true });
    if (!ok) return;
    setBtnBusy(btn, true, "关闭中…");
    try {
      await api("/api/bots/chat/close", "POST", { bot_id: botId, session_id: sid });
      refreshSessionTreeSafe();
      await loadBots({ silent: true });
      await refreshDetailKeepDrafts();
      showNotice("会话已关闭归档");
    } catch (e) {
      showError(e && e.message ? e.message : e);
      setBtnBusy(btn, false);
    }
  }

  // ── 主聊天顶栏 Bot 身份标识：进入 Bot 会话后明确「正在和谁说话」──
  function mainCurSid() {
    try { return typeof session !== "undefined" ? String(session || "") : ""; } catch (_) { return ""; }
  }

  function syncBotChatBanner() {
    const header = document.querySelector(".main header") || document.querySelector("header");
    if (!header) return;
    let pill = document.getElementById("bot-chat-pill");
    let rec = null;
    try { rec = JSON.parse(sessionStorage.getItem("rsi.botChatBanner") || "null"); } catch (_) { rec = null; }
    const curSid = mainCurSid();
    const show = !!(rec && rec.sid && (!curSid || rec.sid === curSid));
    if (!show) {
      if (pill) pill.remove();
      return;
    }
    if (!pill) {
      pill = document.createElement("span");
      pill.id = "bot-chat-pill";
      pill.className = "bot-chat-pill";
      const spacer = header.querySelector(".spacer");
      header.insertBefore(pill, spacer || null);
    }
    const botId = String(rec.botId || "");
    pill.title = "正在与 Bot「" + rec.botName + "」对话：人格 SOUL、长期记忆与专属技能已自动注入，工具权限为全量干活模式";
    pill.innerHTML =
      '<span class="bcp-ico">' + esc(rec.avatar || "🤖") + "</span>" +
      '<span class="bcp-txt">Bot · ' + esc(rec.botName) + "</span>" +
      '<button type="button" class="bcp-btn" data-bcp-act="back">返回 Bots</button>' +
      '<button type="button" class="bcp-x" data-bcp-act="hide" title="隐藏标识（不影响 Bot 人格与记忆注入）">×</button>';
    pill.querySelector('[data-bcp-act="back"]').onclick = () => {
      window.RSI_OpenBots({ botId: botId || undefined, tab: "chat" });
    };
    pill.querySelector('[data-bcp-act="hide"]').onclick = () => {
      try { sessionStorage.removeItem("rsi.botChatBanner"); } catch (_) {}
      pill.remove();
    };
  }
  setInterval(syncBotChatBanner, 2000);

  // ── 隔离 Worker ───────────────────────────────────────────
  function workerShellHtml() {
    const botId = curBot().id || state.selectedBotId;
    const chats = state.chats || [];
    const home = curBot().home_session || "";
    const opts = chats.length
      ? chats.map((c) => '<option value="' + esc(c.session_id) + '"' + (c.session_id === home ? " selected" : "") + ">" + esc(c.title || c.session_id) + (c.kind === "home" ? "（Home）" : "") + "</option>").join("")
      : '<option value="' + esc(home) + '">Home Chat</option>';
    const skills = state.detail.skills || [];
    const skillChecks = skills.map((s) =>
      '<label class="bots-check" title="' + esc(s.description || "") + '"><input type="checkbox" data-wk-skill value="' + esc(s.name) + '" /><span class="mono">' + esc(s.name) + "</span></label>"
    ).join("");
    return (
      '<div class="bots-card">' +
        '<div class="bots-card-head"><span class="bots-card-title">启动隔离 Worker</span><span class="bots-badge point">Git 隔离 worktree（非 Git 用独立目录）+ solo 全量工具子实例</span></div>' +
        '<div class="bots-field" style="margin-bottom:10px;"><label>任务内容 *</label><textarea class="bots-ta" rows="3" data-wk-task placeholder="例如：在当前仓库修复登录页的表单校验问题并补充单元测试，改动留在工作区供检查 Diff…"></textarea></div>' +
        '<div class="bots-grid">' +
          '<div class="bots-field"><label>项目目录 repo（Git 自动建隔离分支；非 Git 自动建独立任务目录）</label><input type="text" class="bots-in mono" data-wk-repo placeholder="留空自动取当前工作区目录" /></div>' +
          '<div class="bots-field"><label>起点分支 / 提交 base</label><input type="text" class="bots-in mono" data-wk-base value="HEAD" placeholder="HEAD" /></div>' +
          '<div class="bots-field full"><label>进度与结果回写到的 Bot 会话</label><select class="bots-sel" data-wk-session>' + opts + "</select>" +
            '<div class="bots-hint">Worker 启动与执行结果会以 trace 形式写入所选会话（Worker 在隔离工作区独立执行，不占用主会话上下文）。</div></div>' +
          '<div class="bots-field full"><label>随任务注入的专属技能</label>' +
            (skills.length ? '<div class="bots-checks">' + skillChecks + '</div><div class="bots-hint" style="margin-top:4px;">不勾选任何技能 = 注入该 Bot 全部专属技能。</div>' : '<div class="bots-hint">当前 Bot 暂无专属技能（可在「专属技能」标签页添加）。</div>') +
          "</div>" +
        "</div>" +
        '<div class="bots-actions">' +
          '<button type="button" class="bots-btn primary" data-bots-act="start-worker" data-bot-id="' + esc(botId) + '">▶ 启动 Worker</button>' +
          '<span class="bots-hint">运行中的 Worker 状态每 4 秒自动刷新；停止后工作树保留供检查 Diff。</span>' +
        "</div>" +
      "</div>" +
      '<div class="bots-sec-title" style="margin-top:4px;">Worker 执行记录 <span class="bots-hint" data-wk-summary></span><span class="bots-spacer"></span><button type="button" class="bots-btn sm" data-bots-act="refresh-workers">刷新状态</button></div>' +
      '<div data-bots-worker-list></div>'
    );
  }

  function statusBadge(w) {
    const st = String(w.status || "");
    if (st === "running") return '<span class="bots-badge point"><span class="bots-dot pulse"></span>运行中</span>';
    if (st === "done") return '<span class="bots-badge ok">已完成</span>';
    if (st === "failed") return '<span class="bots-badge err">失败</span>';
    if (st === "stopped") return '<span class="bots-badge">已停止</span>';
    return '<span class="bots-badge">' + esc(st || "未知") + "</span>";
  }

  function renderWorkerListOnly() {
    if (!rootEl || !state.detail) return;
    const box = rootEl.querySelector("[data-bots-worker-list]");
    if (!box) return;
    const summary = rootEl.querySelector("[data-wk-summary]");
    const running = state.workers.filter((w) => w.status === "running").length;
    if (summary) summary.textContent = "共 " + state.workers.length + " 条 · 运行中 " + running;
    if (!state.workers.length) {
      box.innerHTML = '<div class="bots-empty">暂无 Worker 记录<br><span class="bots-hint">在上方填写任务后点击「启动 Worker」，将在独立隔离工作区中执行</span></div>';
      return;
    }
    box.innerHTML = '<div class="bots-worker-list">' + state.workers.map((w) => {
      const wid = String(w.worker_id || "");
      const st = String(w.status || "");
      const expanded = state.expandedWorkers[wid] != null ? !!state.expandedWorkers[wid] : (st === "failed");
      const startedMs = toMs(w.started_at || w.created_at);
      const dur = w.ms != null ? fmtDur(w.ms) : (st === "running" && startedMs ? "已运行 " + fmtDur(Date.now() - startedMs) : "");
      const phase = PHASE_LABELS[w.phase] || (w.phase ? String(w.phase) : "");
      const p = w.path || w.worktree_path || "";
      const branch = w.is_git_worktree === false ? "非 Git（独立任务目录）" : (w.branch || "");
      const stepIdx = w.phase === "finished" || st === "done" || st === "failed" || st === "stopped" ? 3
        : w.phase === "executing" ? 2
        : (w.phase === "waiting_ready" || w.phase === "creating_instance") ? 1 : 0;
      const resultText = w.result != null && w.result !== "" ? String(w.result) : (st === "running" ? "（Worker 正在后台执行，完成后结果会自动回写到 Bot 会话…）" : "（暂无输出结果）");
      return (
        '<div class="bots-worker-card' + (st === "running" ? " running" : "") + '">' +
          '<div class="bots-wk-top">' +
            statusBadge(w) +
            (phase ? '<span class="bots-badge">' + esc(phase) + "</span>" : "") +
            '<span class="bots-wk-id">' + esc(wid) + "</span>" +
            (dur ? '<span class="bots-hint">耗时 ' + esc(dur) + "</span>" : "") +
            '<span class="bots-spacer"></span>' +
            '<span class="bots-hint">' + esc(fmtTime(w.created_at)) + (w.finished_at ? " → " + esc(fmtTime(w.finished_at)) : "") + "</span>" +
          "</div>" +
          '<div class="bots-wk-task">' + esc(takeChars(w.task || "", 600)) + (String(w.task || "").length > 600 ? "…" : "") + "</div>" +
          '<div class="bots-wk-steps">' +
            ["1 建隔离环境", "2 启动子实例", "3 执行任务", "4 完成"].map((s, i) =>
              '<span class="bots-wk-step' + (i < stepIdx ? " done" : (i === stepIdx ? (st === "failed" ? " fail" : " active") : "")) + '">' + s + "</span>"
            ).join('<span class="bots-wk-arrow">→</span>') +
          "</div>" +
          '<div class="bots-wk-kv">' +
            "<span>分支</span><b>" + esc(branch || "—") + (w.base && w.is_git_worktree !== false ? "（起点 " + esc(w.base) + "）" : "") + "</b>" +
            "<span>执行目录</span><b>" + esc(p || "—") + "</b>" +
            (w.repo ? "<span>源仓库</span><b>" + esc(w.repo) + "</b>" : "") +
            "<span>回写会话</span><b>" + esc(w.bot_session || "—") + "</b>" +
            "<span>注入技能</span><b>" + esc(Array.isArray(w.skill_names) && w.skill_names.length ? w.skill_names.join(", ") : "全部专属技能") + "</b>" +
          "</div>" +
          '<div class="bots-wk-foot">' +
            (st === "running" ? '<button type="button" class="bots-btn sm danger" data-bots-act="stop-worker" data-wid="' + esc(wid) + '"' + (state.stoppingWorkers[wid] ? " disabled" : "") + ">" + (state.stoppingWorkers[wid] ? "停止中…" : "停止 Worker") + "</button>" : "") +
            '<button type="button" class="bots-btn sm" data-bots-act="toggle-worker-out" data-wid="' + esc(wid) + '">' + (expanded ? "收起输出" : "查看输出") + "</button>" +
            (p ? '<button type="button" class="bots-btn sm ghost" data-bots-act="copy" data-copy="' + esc(p) + '">复制工作树路径</button>' : "") +
            (w.url ? '<a class="bots-btn sm ghost" href="' + esc(String(w.url).replace(/\/$/, "")) + '" target="_blank" rel="noopener" style="text-decoration:none;">打开子实例 ↗</a>' : "") +
          "</div>" +
          (expanded ? '<div class="bots-wk-result"><pre class="bots-pre">' + esc(resultText) + "</pre></div>" : "") +
        "</div>"
      );
    }).join("") + "</div>";
  }

  async function refreshWorkersManual(btn) {
    const botId = state.selectedBotId;
    if (!botId) return;
    setBtnBusy(btn, true, "刷新中…");
    try {
      const r = await api("/api/bots/workers?bot_id=" + encodeURIComponent(botId), "GET");
      if (botId !== state.selectedBotId) return;
      state.workers = Array.isArray(r.workers) ? r.workers : [];
      renderWorkerListOnly();
      renderWorkerTabCount();
    } catch (e) {
      showError(e && e.message ? e.message : e);
    } finally {
      setBtnBusy(btn, false);
    }
  }

  async function startWorker(btn) {
    const botId = state.selectedBotId;
    if (!botId) return;
    const taskEl = rootEl.querySelector("[data-wk-task]");
    const repoEl = rootEl.querySelector("[data-wk-repo]");
    const baseEl = rootEl.querySelector("[data-wk-base]");
    const sesEl = rootEl.querySelector("[data-wk-session]");
    const task = taskEl ? taskEl.value.trim() : "";
    if (!task) { showError("Worker 任务内容不能为空"); if (taskEl) taskEl.focus(); return; }
    const skillNames = [];
    rootEl.querySelectorAll("[data-wk-skill]:checked").forEach((cb) => skillNames.push(cb.value));
    const body = { bot_id: botId, task, skill_names: skillNames };
    if (repoEl && repoEl.value.trim()) body.repo = repoEl.value.trim();
    if (baseEl && baseEl.value.trim()) body.base = baseEl.value.trim();
    if (sesEl && sesEl.value.trim()) body.session_id = sesEl.value.trim();

    setBtnBusy(btn, true, "正在创建工作树并启动…");
    try {
      const r = await api("/api/bots/worker/start", "POST", body);
      if (botId !== state.selectedBotId) return;
      if (taskEl) taskEl.value = "";
      const rw = await api("/api/bots/workers?bot_id=" + encodeURIComponent(botId), "GET").catch(() => null);
      if (rw && Array.isArray(rw.workers)) state.workers = rw.workers;
      if (r.worker_id) state.expandedWorkers[r.worker_id] = true;
      renderWorkerListOnly();
      renderWorkerTabCount();
      refreshSessionTreeSafe();
      loadBots({ silent: true });
      showNotice("Worker 已启动（分支 " + (r.branch || "") + "）。结果会自动回写到所选 Bot 会话。", true);
    } catch (e) {
      showError(e && e.message ? e.message : e);
    } finally {
      setBtnBusy(btn, false);
    }
  }

  async function stopWorker(wid, btn) {
    const botId = state.selectedBotId;
    if (!botId || !wid || state.stoppingWorkers[wid]) return;
    const ok = await askConfirm({ title: "停止该 Worker？", text: "将停止子实例进程并把状态标记为 stopped。隔离 git worktree 与已产生的改动会保留在磁盘上供检查 Diff。", okText: "停止 Worker", danger: true });
    if (!ok) return;
    state.stoppingWorkers[wid] = true;
    renderWorkerListOnly();
    try {
      const r = await api("/api/bots/worker/stop", "POST", { bot_id: botId, worker_id: wid });
      if (botId !== state.selectedBotId) return;
      const msg = r.message || "已停止 Worker";
      if (r.warning) showError(msg + "\n注意：" + r.warning);
      else showNotice(msg, true);
      await refreshWorkersManual(null);
      loadBots({ silent: true });
    } catch (e) {
      showError(e && e.message ? e.message : e);
    } finally {
      delete state.stoppingWorkers[wid];
      if (state.tab === "workers" && state.selectedBotId === botId) renderWorkerListOnly();
    }
  }

  // ── 新建 Bot 子弹层 ───────────────────────────────────────
  function openCreate() {
    state.create = { template: "blank", name: "", avatar: "", color: "", role: "", model: "", soul: "" };
    state.subMode = "create";
    state.subBusy = false;
    state.tplLoading = true;
    renderSub();
    loadTemplates();
  }

  async function loadTemplates() {
    try {
      const r = await api("/api/bots/templates", "GET");
      state.templates = Array.isArray(r.templates) ? r.templates : [];
      const def = state.templates.find((t) => t.id === state.create.template) || state.templates[0];
      if (def) {
        state.create.template = def.id;
        state.create.avatar = def.avatar || "";
        state.create.color = def.color || "";
        state.create.role = def.role || "";
        state.create.soul = def.soul || "";
      }
    } catch (e) {
      showError("加载模板失败：" + (e && e.message ? e.message : e));
    } finally {
      state.tplLoading = false;
      if (state.subMode === "create") renderSub();
    }
  }

  function readCreateInputs() {
    if (state.subMode !== "create") return;
    const map = { name: "[data-cr-name]", avatar: "[data-cr-avatar]", color: "[data-cr-color]", role: "[data-cr-role]", model: "[data-cr-model]", soul: "[data-cr-soul]" };
    Object.keys(map).forEach((k) => {
      const el = rootEl.querySelector(map[k]);
      if (el) state.create[k] = el.value;
    });
  }

  function createSubHtml() {
    const c = state.create;
    let tplHtml = "";
    if (state.tplLoading) tplHtml = '<div class="bots-loading">正在加载模板…</div>';
    else if (!state.templates.length) tplHtml = '<div class="bots-empty">模板列表为空，可填写下方自定义字段创建</div>';
    else {
      tplHtml = '<div class="bots-tpl-grid">' + state.templates.map((t) =>
        '<button type="button" class="bots-tpl-card' + (t.id === c.template ? " active" : "") + '" data-bots-tpl="' + esc(t.id) + '">' +
          '<div class="bots-tpl-top"><span>' + esc(t.avatar || "🤖") + "</span><span>" + esc(t.name || t.id) + "</span></div>" +
          '<div class="bots-tpl-role">' + esc(t.role || "") + "</div>" +
          '<div class="bots-tpl-desc">' + esc(t.description || "") + "</div>" +
        "</button>"
      ).join("") + "</div>";
    }
    return (
      '<div class="bots-sub-card lg" role="dialog" aria-modal="true">' +
        '<div class="bots-sub-head"><div class="bots-sub-title">＋ 新建专属 Bot</div><button type="button" class="bots-x" data-bots-act="close-sub" ' + (state.subBusy ? "disabled" : "") + ">×</button></div>" +
        '<div class="bots-sub-body">' +
          '<div class="bots-card-sub" style="margin-bottom:8px;">1. 选择人格模板（自带 SOUL.md、长期记忆种子与专属技能）</div>' +
          tplHtml +
          '<div class="bots-card-sub" style="margin:10px 0 8px;">2. 调整资料与初始人格（创建后仍可随时修改）</div>' +
          '<div class="bots-grid">' +
            '<div class="bots-field"><label>Bot 名称 *</label><input type="text" class="bots-in" data-cr-name maxlength="80" value="' + esc(c.name) + '" placeholder="例如：我的全栈搭档" /></div>' +
            '<div class="bots-field"><label>头像 Emoji</label><input type="text" class="bots-in" data-cr-avatar maxlength="8" value="' + esc(c.avatar) + '" /></div>' +
            '<div class="bots-field"><label>主题色</label><div class="bots-color-row"><input type="color" class="bots-color-pick" data-cr-color-pick value="' + esc(safeHex(c.color)) + '" /><input type="text" class="bots-in mono" data-cr-color value="' + esc(c.color) + '" /></div></div>' +
            '<div class="bots-field"><label>默认模型（可选）</label><input type="text" class="bots-in mono" data-cr-model value="' + esc(c.model) + '" placeholder="留空跟随全局默认" /></div>' +
            '<div class="bots-field full"><label>角色定位</label><input type="text" class="bots-in" data-cr-role value="' + esc(c.role) + '" /></div>' +
            '<div class="bots-field full"><label>初始人格 SOUL.md</label><textarea class="bots-ta mono" rows="7" data-cr-soul spellcheck="false">' + esc(c.soul) + "</textarea></div>" +
          "</div>" +
        "</div>" +
        '<div class="bots-sub-foot">' +
          '<button type="button" class="bots-btn" data-bots-act="close-sub" ' + (state.subBusy ? "disabled" : "") + ">取消</button>" +
          '<button type="button" class="bots-btn primary" data-bots-act="submit-create" ' + (state.subBusy ? "disabled" : "") + ">" + (state.subBusy ? "创建中…" : "创建 Bot") + "</button>" +
        "</div>" +
      "</div>"
    );
  }

  async function submitCreate() {
    if (state.subBusy) return;
    readCreateInputs();
    const c = state.create;
    const name = String(c.name || "").trim();
    if (!name) { showError("Bot 名称不能为空"); const el = rootEl.querySelector("[data-cr-name]"); if (el) el.focus(); return; }
    state.subBusy = true;
    renderSub();
    try {
      const body = {
        name,
        template: c.template || "blank",
        avatar: String(c.avatar || "").trim(),
        color: String(c.color || "").trim(),
        role: String(c.role || "").trim(),
        model: String(c.model || "").trim(),
        soul: String(c.soul || ""),
      };
      const r = await api("/api/bots/create", "POST", body);
      state.subBusy = false;
      closeSubImmediate();
      const newBot = r.bot || {};
      const botId = newBot.id || "";
      refreshSessionTreeSafe();
      await loadBots({ silent: true });
      state.soulDraft = ""; state.soulSaved = ""; state.memDraft = ""; state.memSaved = "";
      state.selectedBotId = botId;
      state.tab = "overview";
      renderBotsList();
      if (botId) await loadDetail(botId, { resetDrafts: true });
      showNotice("Bot「" + (newBot.name || name) + "」已创建，已生成 Home 会话与专属技能", true);
    } catch (e) {
      state.subBusy = false;
      showError(e && e.message ? e.message : e);
      if (state.subMode === "create") renderSub();
    }
  }

  // ── 子弹层通用开关 ────────────────────────────────────────
  function renderSub() {
    if (!rootEl) return;
    const box = rootEl.querySelector("[data-bots-sub]");
    if (!state.subMode) { box.hidden = true; box.innerHTML = ""; return; }
    box.hidden = false;
    switch (state.subMode) {
      case "create": box.innerHTML = createSubHtml(); break;
      case "skill": box.innerHTML = skillSubHtml(); break;
      case "import": box.innerHTML = importSubHtml(); renderImportPoolList(); break;
      case "consolidate": box.innerHTML = consolidateSubHtml(); break;
      default: box.hidden = true;
    }
    if (state.subMode === "skill" && state.skillEdit) {
      const el = box.querySelector("[data-sk-content]");
      if (el) el.value = state.skillEdit.content;
    } else if (state.subMode === "create") {
      const el = box.querySelector("[data-cr-soul]");
      if (el) el.value = state.create.soul;
    }
    syncFloatBanners();
  }

  function closeSubImmediate() {
    state.subMode = null;
    state.subBusy = false;
    state.skillEdit = null;
    if (rootEl) {
      const box = rootEl.querySelector("[data-bots-sub]");
      if (box) { box.hidden = true; box.innerHTML = ""; }
    }
    syncFloatBanners();
  }

  function requestCloseSub() {
    if (state.subBusy || state.consolidateBusy) return;
    closeSubImmediate();
  }

  // ── 事件分发 ──────────────────────────────────────────────
  function onRootClick(e) {
    const t = e.target;
    if (!t || typeof t.closest !== "function") return;

    const cChoice = t.closest("[data-bots-confirm-choice]");
    if (cChoice) {
      e.preventDefault();
      resolveConfirm(cChoice.getAttribute("data-bots-confirm-choice") === "yes");
      return;
    }
    const confirmBox = rootEl.querySelector("[data-bots-confirm]");
    if (confirmBox && !confirmBox.hidden) {
      if (t === confirmBox) resolveConfirm(false);
      return;
    }

    if (t === rootEl.querySelector("[data-bots-sub]")) { requestCloseSub(); return; }

    const tabBtn = t.closest("[data-bots-tab]");
    if (tabBtn) {
      const tab = tabBtn.getAttribute("data-bots-tab");
      if (tab && tab !== state.tab) { state.tab = tab; renderTabBody(); if (tab === "workers") pollTick(); }
      return;
    }

    const tplBtn = t.closest("[data-bots-tpl]");
    if (tplBtn && state.subMode === "create") {
      readCreateInputs();
      const id = tplBtn.getAttribute("data-bots-tpl");
      const tpl = state.templates.find((x) => x.id === id);
      const prevTpl = state.templates.find((x) => x.id === state.create.template);
      if (tpl) {
        state.create.template = tpl.id;
        state.create.avatar = tpl.avatar || "";
        state.create.color = tpl.color || "";
        state.create.role = tpl.role || "";
        state.create.soul = tpl.soul || "";
        if (!state.create.name || (prevTpl && state.create.name === prevTpl.name)) state.create.name = "";
      }
      renderSub();
      return;
    }

    const btn = t.closest("[data-bots-act]");
    if (!btn) return;
    const act = btn.getAttribute("data-bots-act");

    switch (act) {
      case "close": e.preventDefault(); requestClose(); break;
      case "close-sub": e.preventDefault(); requestCloseSub(); break;
      case "dismiss-err": { const el = rootEl.querySelector("[data-bots-err]"); if (el) el.hidden = true; break; }
      case "dismiss-notice": { const el = rootEl.querySelector("[data-bots-notice]"); if (el) el.hidden = true; syncFloatBanners(); break; }
      case "dismiss-float": clearBanners(); break;
      case "dismiss-added": state.lastAdded = ""; renderTabBody(); break;
      case "refresh-all": clearBanners(); loadBots({ silent: false }).then(() => { if (state.selectedBotId) refreshDetailKeepDrafts(); }); break;
      case "open-create": openCreate(); break;
      case "submit-create": submitCreate(); break;
      case "select-bot": {
        const id = btn.getAttribute("data-id");
        if (id && id !== state.selectedBotId) selectBotGuarded(id);
        else if (id && !state.detail) loadDetail(id, { resetDrafts: true });
        break;
      }
      case "reload-detail":
        if (state.selectedBotId) {
          if (isDirty()) {
            askConfirm({ title: "放弃未保存草稿并重新加载？", text: "重新加载会从磁盘读取最新 SOUL.md 与 MEMORY.md，覆盖当前未保存草稿。", okText: "放弃并重新加载", danger: true }).then((ok) => { if (ok && state.selectedBotId) loadDetail(state.selectedBotId, { resetDrafts: true }); });
          } else loadDetail(state.selectedBotId, { resetDrafts: true });
        }
        break;
      case "copy": {
        const txt = btn.getAttribute("data-copy") || "";
        copyText(txt).then((ok) => { if (ok) showNotice("已复制：" + takeChars(txt, 60)); else showError("复制失败，请手动复制"); });
        break;
      }
      case "open-chat": openChatInMain(btn.getAttribute("data-sid") || curBot().home_session || "", ""); break;
      case "quick-new-chat": {
        state.tab = "chat";
        renderTabBody();
        const inp = rootEl.querySelector("[data-chat-title]");
        if (inp) inp.focus();
        break;
      }
      case "use-starter": {
        const idx = Number(btn.getAttribute("data-idx"));
        const starters = state.detail.starters || [];
        const text = starters[idx] != null ? starters[idx] : "";
        openChatInMain(curBot().home_session || "", text);
        break;
      }
      case "save-overview": saveOverview(btn); break;
      case "save-soul": saveSoul(); break;
      case "revert-soul":
        if (soulDirty()) {
          state.soulDraft = state.soulSaved;
          renderTabBody();
          showNotice("已撤销本地未保存的 SOUL.md 修改");
        }
        break;
      case "toggle-soul-preview": state.soulPreview = !state.soulPreview; renderTabBody(); break;
      case "save-mem": saveMemory(); break;
      case "revert-mem":
        if (memDirty()) {
          state.memDraft = state.memSaved;
          renderTabBody();
          showNotice("已还原为已保存的 MEMORY.md 内容");
        }
        break;
      case "toggle-mem-preview": state.memPreview = !state.memPreview; renderTabBody(); break;
      case "undo-memory": undoMemory(btn); break;
      case "open-consolidate": openConsolidate(); break;
      case "run-consolidate": runConsolidate(btn); break;
      case "open-skill-new": openSkillEditor("new"); break;
      case "edit-skill": {
        const name = btn.getAttribute("data-name");
        const sk = (state.detail.skills || []).find((s) => s.name === name);
        if (sk) openSkillEditor("edit", sk);
        break;
      }
      case "delete-skill": deleteSkill(btn.getAttribute("data-name"), btn); break;
      case "save-skill": saveSkill(); break;
      case "open-import": openImport(); break;
      case "import-one": importOne(btn.getAttribute("data-name"), btn); break;
      case "import-manual": {
        const inp = rootEl.querySelector("[data-imp-manual]");
        const nm = inp ? inp.value.trim() : "";
        if (!nm) { showError("请输入要导入的全局技能目录名"); if (inp) inp.focus(); break; }
        importOne(nm, btn).then(() => { if (inp && document.body.contains(inp)) inp.value = ""; });
        break;
      }
      case "new-chat": createChatAndOpen(btn); break;
      case "close-chat": closeChat(btn.getAttribute("data-sid"), btn); break;
      case "start-worker": startWorker(btn); break;
      case "refresh-workers": refreshWorkersManual(btn); break;
      case "stop-worker": stopWorker(btn.getAttribute("data-wid"), btn); break;
      case "toggle-worker-out": {
        const wid = btn.getAttribute("data-wid");
        const rec = (state.workers || []).find((w) => String(w.worker_id) === String(wid));
        const cur = state.expandedWorkers[wid] != null ? !!state.expandedWorkers[wid] : !!(rec && rec.status === "failed");
        state.expandedWorkers[wid] = !cur;
        renderWorkerListOnly();
        break;
      }
      default: break;
    }
  }

  async function selectBotGuarded(id) {
    if (isDirty()) {
      const ok = await askConfirm({ title: "切换 Bot 并丢弃未保存修改？", text: "当前 Bot 的 SOUL.md 或 MEMORY.md 有未保存草稿，切换 Bot 后将丢弃这些修改。", okText: "放弃草稿并切换", danger: true });
      if (!ok) return;
    }
    clearBanners();
    state.soulDraft = ""; state.soulSaved = ""; state.memDraft = ""; state.memSaved = "";
    await loadDetail(id, { resetDrafts: true });
  }

  function onRootInput(e) {
    const t = e.target;
    if (!t || !t.hasAttribute) return;
    if (t.hasAttribute("data-bots-search")) {
      state.query = t.value || "";
      renderBotsList();
      return;
    }
    if (t.hasAttribute("data-soul-input")) {
      state.soulDraft = t.value;
      syncSoulMemDirtyChrome();
      return;
    }
    if (t.hasAttribute("data-mem-input")) {
      state.memDraft = t.value;
      syncSoulMemDirtyChrome();
      return;
    }
    if (t.hasAttribute("data-skill-search")) {
      state.skillQuery = t.value || "";
      renderSkillListOnly();
      return;
    }
    if (t.hasAttribute("data-imp-search")) {
      state.importQuery = t.value || "";
      renderImportPoolList();
      return;
    }
    if (t.hasAttribute("data-ov-color-pick") || t.hasAttribute("data-ov-color-text")) {
      const pick = rootEl.querySelector("[data-ov-color-pick]");
      const txt = rootEl.querySelector("[data-ov-color-text]");
      if (t === pick && txt) txt.value = pick.value;
      else if (t === txt && pick) pick.value = safeHex(txt.value, pick.value);
      return;
    }
    if (t.hasAttribute("data-cr-color-pick") || t.hasAttribute("data-cr-color")) {
      const pick = rootEl.querySelector("[data-cr-color-pick]");
      const txt = rootEl.querySelector("[data-cr-color]");
      if (t === pick && txt) txt.value = pick.value;
      else if (t === txt && pick) pick.value = safeHex(txt.value, pick.value);
    }
  }

  function onRootChange(e) {
    const t = e.target;
    if (!t || !t.hasAttribute) return;
    if (t.hasAttribute("data-ov-color-text")) {
      const pick = rootEl.querySelector("[data-ov-color-pick]");
      if (pick) pick.value = safeHex(t.value, pick.value);
    } else if (t.hasAttribute("data-cr-color")) {
      const pick = rootEl.querySelector("[data-cr-color-pick]");
      if (pick) pick.value = safeHex(t.value, pick.value);
    }
  }

  window.RSI_OpenBots = function (opts) {
    openBots(opts || {});
  };
})();
