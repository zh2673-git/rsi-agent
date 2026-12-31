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
      title: "扩展",
      sub: "本地网关模型插件、外部 Agent 工具与 Skill 技能：按需安装，不用就卸。",
      def: "plugins",
      nativeTip: false,
      tabs: [
        {
          key: "plugins", label: "插件（模型与积分）", custom: "plugins",
          guide: "干什么用：给本地网关（Magpie）安装/卸载/启停模型供应商插件（如 ZCode/GLM、魔搭、Kiro、WorkBuddy 等），查看签到结果、账号额度并一键登录。装卸后自动刷新本地网关模型列表。什么时候来：想多挂几个模型来源、装某个平台插件或领每日积分时来。",
        },
        {
          key: "agents", label: "外部 Agent", custom: "agents", nativeTip: true,
          guide: "干什么用：内嵌外部 CLI（Claude Code / Codex / Gemini 等）或外部 dsh 进程。注意：这里只是可选外部工具桥接；想体验 PTC、极简、纯对话、计划模式，优先用 rsi-agent 原生 Agent 模式。什么时候来：偶尔借外部工具跑一下或对比做法时来。",
        },
        {
          key: "skills", label: "Skill 技能", custom: "skills",
          guide: "干什么用：查看与管理已装 Skill 技能、启停配套工具、直接编辑 SKILL.md，或从技能总仓库一键安装新技能。什么时候来：想教 Agent 一套固定流程/写法，或装别人写好的技能包时来。",
        },
        {
          key: "components", label: "组件中心", custom: "components",
          guide: "干什么用：看本机所有外部组件（cloudflared / gh / ollama / 各 CLI 等）装没装、多大、在哪，一键安装 / 卸载 / 重新检测。落地在用户目录，不占安装包体积；内置运行时是硬依赖，只能校验不能卸。什么时候来：某个工具报「缺件（K424）」或想装某个外部 CLI 时来。",
        },
      ],
    },
  };

  const state = { hubKey: null, tabKey: null, nav: "chat", embedded: null, agentSub: "external" };
  let customCleanup = null;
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
    if (customCleanup) {
      const fn = customCleanup;
      customCleanup = null;
      try { fn(); } catch (_) {}
    }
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
      const sub = e.target && e.target.closest ? e.target.closest("[data-ext-sub]") : null;
      if (sub && state.hubKey === "external" && state.tabKey === "agents") {
        mountAgentSub(sub.getAttribute("data-ext-sub"));
        return;
      }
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

  const AGENT_SUBS = {
    external: { label: "外部 CLI（Claude Code 等）", opener: "RSI_OpenExternal", sel: ".excli-root", closeSel: ".excli-x" },
    dsh: { label: "DSH (DeepSeek Harness)", opener: "RSI_OpenDsh", sel: ".dsh-root", closeSel: ".dsh-close" },
  };

  function mountAgentSub(subKey) {
    releaseEmbedded();
    const key = AGENT_SUBS[subKey] ? subKey : "external";
    state.agentSub = key;
    if (!mountEl) return;
    mountEl.querySelectorAll("[data-ext-sub]").forEach((b) => {
      b.classList.toggle("active", b.getAttribute("data-ext-sub") === key);
    });
    const cfg = AGENT_SUBS[key];
    const holder = mountEl.querySelector("#rsi-agent-sub-mount");
    if (!holder) return;
    holder.innerHTML = "";
    const openFn = window[cfg.opener];
    if (typeof openFn !== "function") {
      holder.innerHTML = '<div class="hub-empty">模块尚未加载，请刷新页面重试。</div>';
      return;
    }
    try {
      openFn({});
      const el = document.querySelector(cfg.sel);
      if (!el) throw new Error("未找到面板根节点");
      el.hidden = false;
      holder.appendChild(el);
      el.classList.add("hub-embedded");
      state.embedded = { el, cfg };
    } catch (e) {
      holder.innerHTML = `<div class="hub-empty">打开面板失败：${String(e && e.message ? e.message : e)}</div>`;
    }
  }

  function renderAgentsPane(agentSubKey) {
    const wrap = document.createElement("div");
    wrap.className = "hub-agents-pane";
    wrap.innerHTML =
      '<div class="hub-seg-bar">' +
        '<button type="button" class="hub-seg-btn" data-ext-sub="external">外部 CLI</button>' +
        '<button type="button" class="hub-seg-btn" data-ext-sub="dsh">DSH（DeepSeek Harness）</button>' +
        '<span class="hub-seg-tip">内嵌调用本机已安装的外部工具；主 Agent 仍是 rsi-agent。</span>' +
      '</div>' +
      '<div class="hub-agents-mount" id="rsi-agent-sub-mount"></div>';
    mountEl.appendChild(wrap);
    mountAgentSub(agentSubKey || state.agentSub || "external");
  }

  function switchHubTab(tabKey, agentSubKey) {
    const hub = HUBS[state.hubKey];
    if (!hub || !hubEl || hubEl.hidden) return;
    // 兼容旧子页 key：external / dsh 归入「外部 Agent」子页并预选对应分段
    let effectiveKey = tabKey;
    let subPreset = agentSubKey;
    if (hub.tabs.some((t) => t.custom === "agents") && (tabKey === "external" || tabKey === "dsh")) {
      effectiveKey = "agents";
      subPreset = tabKey;
    }
    const cfg = hub.tabs.find((t) => t.key === effectiveKey) || hub.tabs[0];
    releaseEmbedded();
    state.tabKey = cfg.key;

    tabsEl.querySelectorAll("[data-hub-tab]").forEach((b) => {
      b.classList.toggle("active", b.getAttribute("data-hub-tab") === cfg.key);
    });
    guideEl.innerHTML = `<span>${cfg.guide}</span>` +
      (cfg.nativeTip || hub.nativeTip ? '<button type="button" class="hub-native-btn" data-hub-goto-native="1">优先用 rsi-agent 原生 Agent 模式（免装外部 dsh）</button>' : "");
    mountEl.innerHTML = "";
    mountEl.className = "hub-mount" + (cfg.key === "files" ? " hub-mount-files" : "");

    if (cfg.key === "files") {
      renderFilesPane();
      return;
    }
    if (cfg.custom === "plugins" && window.RSI_HubPlugins) {
      customCleanup = window.RSI_HubPlugins.renderPlugins(mountEl) || null;
      return;
    }
    if (cfg.custom === "skills" && window.RSI_HubPlugins) {
      window.RSI_HubPlugins.renderSkills(mountEl);
      return;
    }
    if (cfg.custom === "components" && window.RSI_HubComponents) {
      customCleanup = window.RSI_HubComponents.renderComponents(mountEl) || null;
      return;
    }
    if (cfg.custom === "agents") {
      renderAgentsPane(subPreset);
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
    openPlugins: () => openHub("external", "plugins"),
    openSkills: () => openHub("external", "skills"),
    openAgents: (sub) => openHub("external", sub === "dsh" ? "dsh" : (sub || "agents")),
    close: closeHub,
    isOpen: () => !!(hubEl && !hubEl.hidden),
    state: () => ({ hubKey: state.hubKey, tabKey: state.tabKey, nav: state.nav, embedded: !!state.embedded }),
  };
})();
