/* 左栏主导航与统一工作台容器：以 rsi-agent 为主，收拢重复入口。
   只复用各模块成熟的 RSI_Open* 面板（嵌入后去弹窗壳），不重写其内部渲染逻辑。
   注意：子页签用 data-hub-tab（不能用 data-tab，后者属于设置面板契约）。 */
(() => {
  "use strict";

  const OPENERS = {
    worktrees: "RSI_OpenWorktrees",
    bots: "RSI_OpenBots",
    topics: "RSI_OpenTopics",
    external: "RSI_OpenExternal",
    dsh: "RSI_OpenDsh",
    mobile: "RSI_OpenMobileHub",
    approvals: "RSI_OpenApprovals",
  };

  const HUBS = {
    project: {
      title: "项目",
      sub: "围绕当前项目的一切：看文件、开分支隔离树、派生旁聊或分叉。",
      def: "files",
      tabs: [
        {
          key: "files", label: "文件",
          guide: "干什么用：浏览当前工作区文件树，点文件在右侧并排预览（代码/图片/HTML/视频/Markdown）。什么时候来：想看项目结构或核对某个产物文件时来；跨目录已自动放行的文件也可预览。",
        },
        {
          key: "worktrees", label: "工作树", opener: "RSI_OpenWorktrees", sel: ".wt-root", closeSel: ".wt-close",
          guide: "干什么用：给当前 Git 项目开独立的 git worktree 分支工作区，并行开发互不污染，支持 Diff 预览、未合并保护与归档。什么时候来：想同时试两套改法、让 Worker 隔离改代码时来。",
        },
        {
          key: "topics", label: "子话题", opener: "RSI_OpenTopics", sel: ".tp-root", closeSel: ".tp-x",
          guide: "干什么用：围绕当前会话开旁聊（/side）、历史分叉（/fork）或关闭重开，非破坏归档。什么时候来：主线任务不中断、想临时岔开问个问题或从某个节点重开思路时来。",
        },
      ],
    },
    external: {
      title: "外部 Agent",
      sub: "可选次级工具：借用外部 CLI 做对比或补位；主 Agent 始终是 rsi-agent。",
      def: "external",
      nativeTip: true,
      tabs: [
        {
          key: "external", label: "外部 CLI（Claude Code 等）", opener: "RSI_OpenExternal", sel: ".excli-root", closeSel: ".excli-x",
          guide: "干什么用：统一调用本机已安装的 Claude Code / Codex / Gemini / OpenCode 等外部 CLI 会话。什么时候来：想偶尔借外部模型的特长跑一下、或对比同一任务不同 Agent 的做法时来。日常干活请直接用主对话。",
        },
        {
          key: "dsh", label: "DeepSeek Harness (dsh)", opener: "RSI_OpenDsh", sel: ".dsh-root", closeSel: ".dsh-close",
          guide: "干什么用：调用外部安装的 dsh 进程（headless / acp / sdk 模式）。注意：这里只是外部工具桥接；想体验 Harness 的 PTC、极简、纯对话、计划模式，推荐用 rsi-agent 内置的原生 Agent 模式（无需安装 dsh）。",
        },
      ],
    },
  };

  const state = { hubKey: null, tabKey: null, nav: "chat", embedded: null };
  let hubEl = null;
  let mountEl = null;
  let tabsEl = null;
  let guideEl = null;

  window.RSI_toast = window.RSI_toast || function (text, isErr) {
    let wrap = document.querySelector(".rsi-ext-toast-wrap");
    if (!wrap) {
      wrap = document.createElement("div");
      wrap.className = "rsi-ext-toast-wrap";
      document.body.appendChild(wrap);
    }
    const item = document.createElement("div");
    item.className = "rsi-ext-toast" + (isErr ? " err" : "");
    item.textContent = String(text == null ? "" : text);
    wrap.appendChild(item);
    setTimeout(() => { try { item.remove(); } catch (_) {} }, isErr ? 6500 : 3800);
  };

  function openFeature(key) {
    const fn = window[OPENERS[key]];
    if (typeof fn === "function") {
      try { fn({}); } catch (e) { window.RSI_toast("打开面板失败：" + (e && e.message ? e.message : e), true); }
      return;
    }
    window.RSI_toast("模块尚未就绪：" + key + "（请确认前端脚本已加载后刷新）", true);
  }

  function setActiveNav(key) {
    state.nav = key;
    document.querySelectorAll("#sbrail [data-nav]").forEach((b) => {
      b.classList.toggle("on", b.getAttribute("data-nav") === key);
    });
  }

  function releaseEmbedded() {
    const cur = state.embedded;
    state.embedded = null;
    if (!cur || !cur.el) return;
    const el = cur.el;
    try {
      const btn = el.querySelector(cur.cfg.closeSel);
      if (btn && !el.hidden) btn.click();
    } catch (_) { /* 忽略内部关闭异常 */ }
    el.hidden = true;
    el.classList.remove("hub-embedded");
    if (el.parentElement !== document.body) document.body.appendChild(el);
  }

  function ensureHubDom() {
    if (hubEl && document.body.contains(hubEl)) return hubEl;
    hubEl = document.createElement("div");
    hubEl.id = "rsi-hub-root";
    hubEl.className = "hub-overlay";
    hubEl.hidden = true;
    hubEl.innerHTML =
      '<div class="hub-dialog" role="dialog" aria-modal="true" aria-label="工作台">' +
        '<div class="hub-head">' +
          '<div class="hub-head-txt"><div class="hub-title" id="rsi-hub-title"></div><div class="hub-sub" id="rsi-hub-sub"></div></div>' +
          '<button type="button" class="hub-close" id="rsi-hub-close" title="关闭 (Esc)">×</button>' +
        '</div>' +
        '<div class="hub-tabs" id="rsi-hub-tabs" role="tablist"></div>' +
        '<div class="hub-guide" id="rsi-hub-guide"></div>' +
        '<div class="hub-mount" id="rsi-hub-mount"></div>' +
      '</div>';
    document.body.appendChild(hubEl);
    mountEl = hubEl.querySelector("#rsi-hub-mount");
    tabsEl = hubEl.querySelector("#rsi-hub-tabs");
    guideEl = hubEl.querySelector("#rsi-hub-guide");

    hubEl.querySelector("#rsi-hub-close").addEventListener("click", () => closeHub());
    hubEl.addEventListener("click", (e) => { if (e.target === hubEl) closeHub(); });
    tabsEl.addEventListener("click", (e) => {
      const b = e.target.closest("[data-hub-tab]");
      if (b) switchHubTab(b.getAttribute("data-hub-tab"));
    });
    guideEl.addEventListener("click", (e) => {
      if (e.target.closest("[data-hub-goto-native]")) {
        closeHub();
        const sel = document.getElementById("composer-agent-preset");
        if (sel) {
          try { sel.focus(); sel.click(); } catch (_) {}
          sel.scrollIntoView({ block: "nearest", behavior: "smooth" });
        }
        window.RSI_toast("日常推荐用 rsi-agent 原生 Agent 模式：在输入框旁「Agent」胶囊直接切换 Standard / PTC / 极简 / 纯对话 / 计划");
      }
    });
    mountEl.addEventListener("click", (e) => {
      const f = e.target && e.target.closest ? e.target.closest(".wsp-file") : null;
      if (f && state.hubKey === "project") {
        // 原 .wsp-file onclick 已调 dockOpenFile 打开右侧停靠预览；关统一容器露出预览。
        setTimeout(() => closeHub(), 0);
      }
    });
    return hubEl;
  }

  async function renderFilesPane() {
    const wrap = document.createElement("div");
    wrap.className = "hub-files-pane";
    wrap.innerHTML =
      '<div class="hub-files-bar">' +
        '<span class="hub-files-cnt">正在加载当前项目文件…</span>' +
        '<span class="hub-files-tip">点击任意文件 → 右侧并排预览（预览时自动收起本窗口）</span>' +
        '<button type="button" class="hub-mini-btn" data-hub-refresh-files="1">刷新文件树</button>' +
      '</div>' +
      '<div class="hub-files-body wsp-body"><div class="wsp-empty">加载中…</div></div>';
    mountEl.appendChild(wrap);
    const body = wrap.querySelector(".hub-files-body");
    const cnt = wrap.querySelector(".hub-files-cnt");

    async function load() {
      body.innerHTML = '<div class="wsp-empty">加载中…</div>';
      try {
        const r = await fetch("/api/tree", { cache: "no-store" });
        if (!r.ok) throw new Error("HTTP " + r.status);
        const v = await r.json();
        const files = Array.isArray(v.files) ? v.files : [];
        cnt.textContent = `${files.length || v.count || 0} 个文件` + (v.truncated ? "（已截断）" : "");
        body.innerHTML = "";
        if (typeof window.buildWsTree === "function") {
          body.appendChild(window.buildWsTree(files.map((f) => f.path)));
        } else {
          body.textContent = files.slice(0, 300).map((f) => f.path).join("\n");
        }
      } catch (e) {
        body.innerHTML = `<div class="wsp-empty">加载失败：${String(e && e.message ? e.message : e)}</div>`;
      }
    }
    wrap.querySelector('[data-hub-refresh-files]').addEventListener("click", load);
    load();
  }

  function switchHubTab(tabKey) {
    const hub = HUBS[state.hubKey];
    if (!hub || !hubEl || hubEl.hidden) return;
    const cfg = hub.tabs.find((t) => t.key === tabKey) || hub.tabs[0];
    releaseEmbedded();
    state.tabKey = cfg.key;

    tabsEl.querySelectorAll("[data-hub-tab]").forEach((b) => {
      b.classList.toggle("active", b.getAttribute("data-hub-tab") === cfg.key);
    });
    guideEl.innerHTML = `<span>${cfg.guide}</span>` +
      (hub.nativeTip ? '<button type="button" class="hub-native-btn" data-hub-goto-native="1">优先用 rsi-agent 原生 Agent 模式（免装外部 dsh）</button>' : "");
    mountEl.innerHTML = "";
    mountEl.className = "hub-mount" + (cfg.key === "files" ? " hub-mount-files" : "");

    if (cfg.key === "files") {
      renderFilesPane();
      return;
    }
    const openFn = window[cfg.opener];
    if (typeof openFn !== "function") {
      mountEl.innerHTML = '<div class="hub-empty">模块尚未加载，请刷新页面重试。</div>';
      return;
    }
    try {
      openFn({});
      const el = document.querySelector(cfg.sel);
      if (!el) throw new Error("未找到面板根节点");
      el.hidden = false;
      mountEl.appendChild(el);
      el.classList.add("hub-embedded");
      state.embedded = { el, cfg };
    } catch (e) {
      mountEl.innerHTML = `<div class="hub-empty">打开面板失败：${String(e && e.message ? e.message : e)}</div>`;
    }
  }

  function openHub(key, subKey) {
    const hub = HUBS[key];
    if (!hub) return;
    ensureHubDom();
    // 切到其他主标签前先关掉还开着的 Bots 弹窗（避免两层弹窗叠在一起）。
    const botsRoot = document.querySelector(".bots-root:not([hidden])");
    if (botsRoot) {
      const bx = botsRoot.querySelector(".bots-x");
      if (bx) bx.click();
    }
    state.hubKey = key;
    hubEl.querySelector("#rsi-hub-title").textContent = hub.title;
    hubEl.querySelector("#rsi-hub-sub").textContent = hub.sub;
    tabsEl.innerHTML = hub.tabs.map((t) =>
      `<button type="button" role="tab" class="hub-tab" data-hub-tab="${t.key}">${t.label}</button>`
    ).join("");
    hubEl.hidden = false;
    setActiveNav(key);
    switchHubTab(subKey || hub.def);
  }

  function closeHub() {
    if (!hubEl || hubEl.hidden) return;
    releaseEmbedded();
    hubEl.hidden = true;
    state.hubKey = null;
    state.tabKey = null;
    if (state.nav !== "bots") setActiveNav("chat");
  }

  function closeBotsModal() {
    const r = document.querySelector(".bots-root:not([hidden])");
    if (!r) return false;
    const x = r.querySelector(".bots-x");
    if (x) x.click();
    return true;
  }

  function onMainNavClick(e) {
    const b = e.target.closest("[data-nav]");
    if (!b) return;
    const k = b.getAttribute("data-nav");
    if (k === "chat") {
      closeHub();
      closeBotsModal();
      setActiveNav("chat");
    } else if (k === "project") {
      openHub("project");
    } else if (k === "external") {
      openHub("external");
    } else if (k === "bots") {
      closeHub();
      setActiveNav("bots");
      openFeature("bots");
    }
  }

  function bind() {
    const rail = document.getElementById("sbrail");
    if (rail && rail.dataset.mainnavBound !== "1") {
      rail.dataset.mainnavBound = "1";
      rail.addEventListener("click", onMainNavClick);
    }
    document.querySelectorAll("[data-orchub]").forEach((btn) => {
      if (btn.dataset.orchubBound === "1") return;
      btn.dataset.orchubBound = "1";
      btn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        openFeature(btn.getAttribute("data-orchub"));
      });
    });
    const mobTop = document.getElementById("btn-mobile-top");
    if (mobTop && mobTop.dataset.bound !== "1") {
      mobTop.dataset.bound = "1";
      mobTop.addEventListener("click", (e) => {
        e.preventDefault();
        openFeature("mobile");
      });
    }
    // Bots 弹窗关闭后把左栏高亮交还「对话」，避免按钮看起来卡在激活态。
    setInterval(() => {
      if (state.nav !== "bots") return;
      const r = document.querySelector(".bots-root");
      if (!r || r.hidden) setActiveNav("chat");
    }, 1500);

    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && hubEl && !hubEl.hidden) {
        e.preventDefault();
        e.stopImmediatePropagation();
        closeHub();
      }
    }, true);
  }

  async function refreshBadge() {
    const badge = document.getElementById("orchub-needs-badge");
    if (!badge) return;
    try {
      const r = await fetch("/api/approvals", { cache: "no-store" });
      if (!r.ok) return;
      const v = await r.json();
      const n = Number(v.count || (v.items ? v.items.length : 0) || 0);
      badge.textContent = n > 99 ? "99+" : String(n);
      badge.hidden = n <= 0;
    } catch (_) { /* 网关未就绪时静默 */ }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => { bind(); refreshBadge(); });
  } else {
    bind();
    refreshBadge();
  }
  setInterval(refreshBadge, 5000);
  window.RSI_RefreshNeedsBadge = refreshBadge;
  window.RSI_Hub = {
    open: openHub,
    openProjectTab: (t) => openHub("project", t),
    openExternalTab: (t) => openHub("external", t),
    close: closeHub,
    isOpen: () => !!(hubEl && !hubEl.hidden),
    state: () => ({ hubKey: state.hubKey, tabKey: state.tabKey, nav: state.nav, embedded: !!state.embedded }),
  };
})();
