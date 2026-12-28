/* 工作台增强（独立 IIFE，零全局词法污染）：
 * 1. 会话框级模型切换器：左供应商站点、右对应模型（Logo、常用置顶、搜索、星标同步设置页），
 *    免保存拉取目录（POST /api/models 请求级覆盖）+ 缺 key 就地补填 + 手动模型 ID + 一键热切换。
 * 2. 跨目录授权（tools.extra_dirs）：左栏「目录」与 设置→工具 两处共用，原生选目录、热生效、落盘。
 * 3. 左栏 Orca 式快捷入口（项目窗口 / 文件 / 技能 / 手机 IM / 目录）。
 */
(function () {
  "use strict";

  function $(id) { return document.getElementById(id); }
  function E(s) { return (typeof esc === "function") ? esc(s) : String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])); }
  function EA(s) { return (typeof escAttr === "function") ? escAttr(s) : E(s); }
  async function apiJson(method, url, body) {
    if (typeof api === "function") return api(method, url, body);
    const r = await fetch(url, {
      method,
      headers: body ? { "Content-Type": "application/json" } : undefined,
      body: body ? JSON.stringify(body) : undefined,
    });
    const v = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error((v && v.error && v.error.message) || ("HTTP " + r.status));
    return v;
  }
  function modelLogo(m, platform, cls) {
    if (typeof window.RSI_MODEL_LOGO === "function") return window.RSI_MODEL_LOGO(m, platform, cls || "mico");
    return "";
  }
  function normBase(b) { return String(b || "").trim().replace(/\/+$/, ""); }
  function isLoop(b) {
    if (typeof isLoopbackBase === "function") return isLoopbackBase(b);
    return /^https?:\/\/(127\.0\.0\.1|localhost|::1|\[::1\])(:\d+)?/i.test(String(b || ""));
  }
  function fmtCtxShort(n) {
    n = Number(n);
    if (!n || n <= 0) return "";
    return n >= 1024 ? Math.round(n / 1024) + "k" : String(n);
  }
  function shortBase(b) {
    try { return new URL(b).host || b; } catch (_) { return String(b || "").slice(0, 40); }
  }
  function siteIconSvg(key, label, cls) {
    if (typeof iconSvg === "function") {
      const s = iconSvg(key || "", cls || "mico");
      if (s) return s;
    }
    return `<span class="${cls || "mico"} mico-mono" style="background:#8C8678">${E((label || "S").slice(0, 1).toUpperCase())}</span>`;
  }

  // ══ 1. 跨目录授权（tools.extra_dirs）══════════════════════════════════════
  const xdState = { dirs: [], autoGrant: true, busy: false, msg: "", ok: true };

  async function xdLoad() {
    try {
      const v = await apiJson("GET", "/api/config");
      xdState.dirs = Array.isArray(v.config.tools_extra_dirs) ? v.config.tools_extra_dirs.slice() : [];
      xdState.autoGrant = v.config.tools_auto_grant !== false;
    } catch (e) {
      xdState.msg = "读取授权目录失败: " + (e.message || e);
      xdState.ok = false;
    }
    xdRender();
  }

  async function xdSave(next) {
    if (xdState.busy) return;
    xdState.busy = true;
    xdState.msg = "正在保存并热应用…";
    xdState.ok = true;
    xdRender();
    try {
      await apiJson("PUT", "/api/config", { tools: { extra_dirs: next } });
      xdState.dirs = next.slice();
      xdState.msg = next.length ? `已生效并落盘（共 ${next.length} 个授权目录）` : "已清空额外目录授权";
      xdState.ok = true;
      if (window.wsTreeCache !== undefined) { try { window.wsTreeCache = null; } catch (_) {} }
    } catch (e) {
      xdState.msg = "保存失败: " + (e.message || e);
      xdState.ok = false;
    } finally {
      xdState.busy = false;
      xdRender();
    }
  }

  async function xdPickAdd() {
    if (xdState.busy) return;
    try {
      xdState.msg = "请在系统弹窗中选择要授权的文件夹…";
      xdState.ok = true;
      xdRender();
      const v = await apiJson("POST", "/api/pick-folder");
      const p = v && v.path ? String(v.path).trim() : "";
      if (!p) { xdState.msg = "已取消选择"; xdRender(); return; }
      const cur = xdState.dirs.slice();
      if (!cur.some((d) => d.toLowerCase() === p.toLowerCase())) cur.push(p);
      await xdSave(cur);
    } catch (e) {
      xdState.msg = "选择目录失败: " + (e.message || e);
      xdState.ok = false;
      xdRender();
    }
  }

  async function xdManualAdd(raw) {
    const p = String(raw || "").trim().replace(/^["']|["']$/g, "");
    if (!p) return;
    const cur = xdState.dirs.slice();
    if (!cur.some((d) => d.toLowerCase() === p.toLowerCase())) cur.push(p);
    await xdSave(cur);
  }

  function xdListHtml() {
    const items = xdState.dirs.map((d) =>
      `<span class="xdir-chip" title="${EA(d)}"><span class="xdir-p">${E(d)}</span><button type="button" class="chip-x" data-xdir-rm="${EA(d)}" title="移除该目录授权">✕</button></span>`
    ).join("");
    const head = items || '<span class="hint" style="margin:0">暂无额外目录（默认只允许主工作区）</span>';
    const msg = xdState.msg ? `<div class="xdir-msg ${xdState.ok ? "ok" : "err"}">${E(xdState.msg)}</div>` : "";
    return head + msg;
  }

  async function xdSetAutoGrant(nextVal) {
    if (xdState.busy) return;
    xdState.busy = true;
    xdState.msg = "正在更新自动授权开关…";
    try {
      await apiJson("PUT", "/api/config", { tools: { auto_grant: !!nextVal } });
      xdState.autoGrant = !!nextVal;
      xdState.msg = nextVal ? "已开启跨目录自动放行并记忆（即时生效）" : "已关闭自动放行，恢复严格目录白名单（即时生效）";
      xdState.ok = true;
    } catch (e) {
      xdState.msg = "切换失败: " + (e.message || e);
      xdState.ok = false;
    } finally {
      xdState.busy = false;
      xdRender();
    }
  }

  function xdRender() {
    const ag = $("tools-auto-grant");
    if (ag) { ag.checked = !!xdState.autoGrant; ag.disabled = !!xdState.busy; }
    const list = $("tools-extra-list");
    if (list) list.innerHTML = xdListHtml();
    const popList = $("xdirs-pop-list");
    if (popList) popList.innerHTML = xdListHtml();
  }

  function xdEnsurePop() {
    let pop = $("xdirs-pop");
    if (pop) return pop;
    pop = document.createElement("div");
    pop.id = "xdirs-pop";
    pop.className = "xdirs-pop";
    pop.hidden = true;
    pop.innerHTML = `
      <div class="xdirs-pop-h"><b>跨目录授权（tools.extra_dirs）</b><button type="button" class="chip-x" data-xdir-close title="关闭">✕</button></div>
      <p class="hint" style="margin:4px 0 10px">默认已开启「自动放行并记忆」：模型遇到工作区外路径会自动放行并把目录记到这里，无需手动操作；手动添加的目录立即写入 config.json，随时可移除。</p>
      <div id="xdirs-pop-list" class="xdirs-pop-list"></div>
      <div class="xdirs-pop-add">
        <input type="text" id="xdirs-manual" placeholder="粘贴绝对路径后回车添加（可选）" spellcheck="false">
        <button type="button" class="btn ghost" data-xdir-manual>添加</button>
      </div>
      <div class="row" style="margin-top:10px; justify-content:space-between">
        <button type="button" class="btn" data-xdir-pick>+ 选择文件夹…</button>
        <button type="button" class="btn ghost" data-xdir-settings>去设置页</button>
      </div>`;
    document.body.appendChild(pop);
    pop.addEventListener("click", (e) => {
      const t = e.target;
      if (!(t instanceof Element)) return;
      if (t.closest("[data-xdir-close]")) { pop.hidden = true; return; }
      if (t.closest("[data-xdir-pick]")) { xdPickAdd(); return; }
      if (t.closest("[data-xdir-manual]")) {
        const inp = $("xdirs-manual");
        if (inp) { const v = inp.value; inp.value = ""; xdManualAdd(v); }
        return;
      }
      if (t.closest("[data-xdir-settings]")) {
        pop.hidden = true;
        if (typeof shellOpen === "function") shellOpen("tools");
        setTimeout(xdLoad, 250);
        return;
      }
      const rm = t.closest("[data-xdir-rm]");
      if (rm) xdSave(xdState.dirs.filter((d) => d !== rm.dataset.xdirRm));
    });
    pop.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && e.target && e.target.id === "xdirs-manual") {
        e.preventDefault();
        const v = e.target.value; e.target.value = "";
        xdManualAdd(v);
      }
      e.stopPropagation();
    });
    return pop;
  }

  function xdTogglePop(anchorBtn) {
    const pop = xdEnsurePop();
    if (!pop.hidden) { pop.hidden = true; return; }
    pop.hidden = false;
    const r = anchorBtn.getBoundingClientRect();
    const left = Math.min(window.innerWidth - 380, Math.max(8, r.right + 10));
    pop.style.left = left + "px";
    pop.style.top = Math.max(8, Math.min(window.innerHeight - 340, r.top - 10)) + "px";
    xdRender();
    xdLoad();
  }

  function bindSidebarRail() {
    const rail = $("sbrail");
    if (rail) rail.addEventListener("click", (e) => {
      const b = e.target.closest("[data-sb]");
      if (!b) return;
      const k = b.dataset.sb;
      if (k === "project") { const nb = $("btn-newwin"); if (nb) nb.click(); }
      else if (k === "files") { if (typeof toggleWsTree === "function") toggleWsTree(); }
      else if (k === "skills") { if (typeof shellOpen === "function") shellOpen("skills"); }
      else if (k === "mobile") { if (typeof shellOpen === "function") shellOpen("im"); }
      else if (k === "dirs") xdTogglePop(b);
    });

    const addBtn = $("tools-extra-add");
    if (addBtn) addBtn.onclick = () => xdPickAdd();
    const agBox = $("tools-auto-grant");
    if (agBox) agBox.addEventListener("change", () => xdSetAutoGrant(agBox.checked));
    const tList = $("tools-extra-list");
    if (tList) tList.addEventListener("click", (e) => {
      const t = e.target;
      const rm = (t instanceof Element) ? t.closest("[data-xdir-rm]") : null;
      if (rm) xdSave(xdState.dirs.filter((d) => d !== rm.dataset.xdirRm));
    });
    document.addEventListener("click", (e) => {
      const t = e.target;
      if (!(t instanceof Element)) return;
      if (t.closest("#gear") || t.closest('#set-rail button[data-tab="tools"]')) setTimeout(xdLoad, 300);
      // 左栏目录浮层外点收起
      const pop = $("xdirs-pop");
      if (pop && !pop.hidden && !e.composedPath().includes(pop) && !(t instanceof Element && t.closest('[data-sb="dirs"]'))) pop.hidden = true;
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        const pop = $("xdirs-pop");
        if (pop && !pop.hidden) pop.hidden = true;
      }
    });
  }

  // ══ 2. 会话框双栏模型选择器 ═════════════════════════════════════════════════
  const cm = {
    open: false,
    cur: { provider: "openai", model: "", base_url: "", key_set: false },
    sites: [],
    siteKey: "",
    siteLabel: "",
    siteIcon: "",
    siteProvider: "openai",
    siteBase: "",
    siteId: "",
    kind: "site", // site | current_openai | anthropic
    models: [],
    meta: new Map(),
    q: "",
    loading: false,
    err: "",
    status: "",
    needKey: false,
    showKeyBox: false,
    loadSeq: 0,
  };

  function cmPins() {
    try { return (typeof mpickPins === "function") ? mpickPins() : JSON.parse(localStorage.getItem("rsi.llm.pinnedModels") || "[]"); }
    catch (_) { return []; }
  }

  async function cmRefreshCur() {
    try {
      const v = await apiJson("GET", "/api/config");
      const l = v.config.llm || {};
      cm.cur = {
        provider: l.provider || "openai",
        model: l.model || "",
        base_url: l.base_url || l.ollama_host || "",
        key_set: !!(l.key && l.key.key_set),
      };
    } catch (_) { /* 保留上次值 */ }
    cmPaintPill();
  }

  function cmPaintPill() {
    const nameEl = $("cmodel-name"), logoEl = $("cmodel-logo"), btn = $("cmodel-btn");
    const m = cm.cur.model || "(未设置模型)";
    if (nameEl) nameEl.textContent = m.replace(/^auto\//, "");
    if (logoEl) logoEl.innerHTML = modelLogo(m, cm.cur.provider, "mico");
    if (btn) btn.title = `当前模型：${m}\n供应商协议：${cm.cur.provider}\n站点：${cm.cur.base_url || "默认"}\n点击直接切换模型（热生效，下轮对话使用）`;
  }

  function cmBuildSites() {
    const list = [];
    const rawPresets = (typeof window.RSI_SITE_PRESETS === "function") ? window.RSI_SITE_PRESETS() : null;
    const presets = Array.isArray(rawPresets) ? rawPresets : [];
    const curNorm = normBase(cm.cur.base_url);
    let curMatched = false;

    for (const p of presets) {
      if (p.id === "custom" || !p.base_url) continue;
      const isCurSite = cm.cur.provider === "openai" && normBase(p.base_url) === curNorm;
      if (isCurSite) curMatched = true;
      list.push({
        key: "p:" + p.id,
        label: p.short || p.name || p.id,
        sub: isCurSite ? "当前站点" : shortBase(p.base_url),
        iconKey: (typeof window.RSI_PRESET_ICON_KEY === "function") ? window.RSI_PRESET_ICON_KEY(p) : "",
        provider: "openai",
        base: p.base_url,
        siteId: p.id,
        kind: "site",
        isCurSite,
      });
    }
    if (cm.cur.provider === "openai" && cm.cur.base_url && !curMatched) {
      list.unshift({
        key: "__cur_custom__",
        label: "当前自定义站点",
        sub: shortBase(cm.cur.base_url),
        iconKey: "local",
        provider: "openai",
        base: cm.cur.base_url,
        siteId: "custom",
        kind: "site",
        isCurSite: true,
      });
      curMatched = true;
    }
    // 非 openai 协议（如 anthropic / ollama）当前连接也给出直选入口
    if (cm.cur.provider !== "openai") {
      list.unshift({
        key: "__cur_proto__",
        label: cm.cur.provider === "anthropic" ? "当前 Claude 连接" : `当前 ${cm.cur.provider} 连接`,
        sub: cm.cur.base_url || cm.cur.provider,
        iconKey: cm.cur.provider === "anthropic" ? "claude" : "local",
        provider: cm.cur.provider,
        base: cm.cur.base_url,
        siteId: "",
        kind: cm.cur.provider === "ollama" ? "ollama" : "anthropic_cur",
        isCurSite: true,
      });
      curMatched = true;
    }
    // Anthropic 官方协议入口（静态内置 Claude 模型目录，切协议时显式给官方 base_url）
    if (!list.some((s) => s.kind === "anthropic_new")) {
      list.push({
        key: "__anthropic_official__",
        label: "Anthropic 官方",
        sub: "Claude 原生协议",
        iconKey: "claude",
        provider: "anthropic",
        base: "https://api.anthropic.com",
        siteId: "anthropic",
        kind: "anthropic_new",
        isCurSite: cm.cur.provider === "anthropic",
      });
    }
    cm.sites = list;
  }

  function cmSavedKeyFor(siteId) {
    if (!siteId || siteId === "custom") return "";
    try { return localStorage.getItem("react-agent:llmkey:" + siteId) || ""; } catch (_) { return ""; }
  }

  async function cmSelectSite(key) {
    const s = cm.sites.find((x) => x.key === key) || cm.sites[0];
    if (!s) return;
    cm.siteKey = s.key;
    cm.siteLabel = s.label;
    cm.siteIcon = s.iconKey;
    cm.siteProvider = s.provider;
    cm.siteBase = s.base;
    cm.siteId = s.siteId;
    cm.kind = s.kind;
    cm.q = "";
    cm.err = "";
    cm.status = "";
    cm.showKeyBox = false;
    cm.models = [];
    cm.meta = new Map();
    cmPaintLeft();

    // 当前正在使用的 openai 连接：直接 GET /api/models（读服务端已保存 env key，零 key 摩擦）
    if (s.provider === "openai" && normBase(s.base) === normBase(cm.cur.base_url) && cm.cur.provider === "openai") {
      await cmFetchModels("GET", null, false);
      return;
    }
    if (s.kind === "ollama") {
      await cmFetchModels("GET", null, false);
      return;
    }
    if (s.provider === "anthropic") {
      await cmFetchModels("POST", { provider: "anthropic", base_url: s.base }, true);
      return;
    }
    // 其他 OpenAI 兼容站点：先查本机记忆的站点 key；非回环无 key 则引导就地补 key（不盲打上游 401）
    const k = cmSavedKeyFor(s.siteId);
    if (!isLoop(s.base) && !k) {
      cm.loading = false;
      cm.needKey = true;
      cm.showKeyBox = true;
      cm.err = "";
      cmPaintRight();
      return;
    }
    cm.needKey = false;
    const body = { provider: "openai", base_url: s.base };
    if (k) body.api_key = k;
    await cmFetchModels("POST", body, false);
  }

  async function cmFetchModels(method, body, allowEmptyOk) {
    const seq = ++cm.loadSeq;
    cm.loading = true;
    cm.err = "";
    cmPaintRight();
    try {
      const v = await apiJson(method, "/api/models", body || undefined);
      if (seq !== cm.loadSeq) return;
      const arr = Array.isArray(v.models) ? v.models : [];
      const meta = new Map();
      for (const m of (Array.isArray(v.models_meta) ? v.models_meta : [])) {
        if (m && typeof m.name === "string") meta.set(m.name, m);
      }
      cm.models = arr;
      cm.meta = meta;
      cm.loading = false;
      if (!arr.length) cm.err = v.error?.message || "该站点未返回模型列表，可在下方直接输入模型 ID 切换";
    } catch (e) {
      if (seq !== cm.loadSeq) return;
      cm.loading = false;
      cm.models = [];
      cm.meta = new Map();
      cm.err = "拉取模型失败：" + (e.message || e) + (allowEmptyOk ? "" : "（可点 API Key 换 key，或下方手填模型 ID）");
    }
    cmPaintRight();
  }

  function cmIsCurrentModel(m) {
    return cm.cur.model === m && (cm.kind === "anthropic_new" || cm.kind === "ollama"
      ? cm.siteProvider === cm.cur.provider
      : (cm.siteProvider !== cm.cur.provider ? false : true));
  }

  function cmRowHtml(m, pins) {
    const meta = cm.meta.get(m) || {};
    const on = m === cm.cur.model && cm.siteProvider === cm.cur.provider;
    const pinOn = pins.includes(m);
    const tags = [
      meta.ctx_limit ? fmtCtxShort(meta.ctx_limit) : "",
      meta.route === "auto" || m.indexOf("auto/") === 0 ? "路由" : "",
    ].filter(Boolean).join(" · ");
    return `<div class="cmrow${on ? " on" : ""}" data-cm-pick="${EA(m)}" title="点击切换到 ${EA(m)}（保存即热生效）">
      ${modelLogo(m, meta.platform || cm.siteProvider, "mico")}
      <span class="cmrow-txt">
        <span class="cmrow-n">${E(m)}</span>
        ${meta.display_name && meta.display_name !== m ? `<span class="cmrow-d">${E(meta.display_name)}</span>` : ""}
      </span>
      ${on ? '<span class="cmrow-badge">当前</span>' : (tags ? `<span class="cmrow-tag">${E(tags)}</span>` : "")}
      <button type="button" class="mpick-star cmrow-star${pinOn ? " on" : ""}" data-cm-pin="${EA(m)}" title="${pinOn ? "移出常用" : "加入常用"}">${typeof ICO !== "undefined" && pinOn ? ICO.starOn : (typeof ICO !== "undefined" ? ICO.star : (pinOn ? "★" : "☆"))}</button>
    </div>`;
  }

  function cmKeyBoxHtml() {
    const need = cm.needKey || cm.kind === "anthropic_new" || cm.showKeyBox;
    if (!need) return "";
    const label = cm.kind === "anthropic_new" ? "Anthropic API Key" : "API Key（用于拉取目录与切换）";
    const ph = cm.kind === "anthropic_new" ? "sk-ant-…（切换 Claude 官方时填入；留空沿用已存 key）" : "粘贴该站点的 API Key 后点「保存并拉取」";
    return `<div class="cmkey-box">
      <div class="cmkey-l">${E(label)}</div>
      <div class="row" style="gap:6px">
        <input type="password" id="cm-key-inp" class="cmkey-inp" placeholder="${EA(ph)}" autocomplete="off" spellcheck="false">
        <button type="button" class="btn" id="cm-key-go">${cm.kind === "anthropic_new" ? "保存并拉取" : "拉取模型"}</button>
      </div>
      <div class="cmkey-hint">仅写入本机配置与本站 localStorage 记忆；用于切到「${E(cm.siteLabel)}」。</div>
    </div>`;
  }

  function cmPaintLeft() {
    const elL = $("cm-left-list");
    if (!elL) return;
    elL.innerHTML = cm.sites.map((s) => {
      const hasKey = s.provider === "openai" && (normBase(s.base) === normBase(cm.cur.base_url) && cm.cur.provider === "openai" ? true : !!cmSavedKeyFor(s.siteId) || isLoop(s.base));
      return `<button type="button" class="cmsite${s.key === cm.siteKey ? " on" : ""}" data-cm-site="${EA(s.key)}" title="${EA(s.base || s.label)}">
        <span class="cmsite-ico">${siteIconSvg(s.iconKey, s.label, "mico")}</span>
        <span class="cmsite-txt"><b>${E(s.label)}</b><small>${E(s.sub || "")}</small></span>
        ${s.provider === "openai" ? `<span class="cmsite-key${hasKey ? " set" : ""}" title="${hasKey ? "key 就绪" : "未存 key"}"></span>` : ""}
      </button>`;
    }).join("");
  }

  function cmPaintRight() {
    const elR = $("cm-right-body");
    if (!elR) return;
    const head = $("cm-right-sub");
    if (head) {
      const iconHtml = siteIconSvg(cm.siteIcon, cm.siteLabel, "mico");
      head.innerHTML = `<span class="cmrh-ico">${iconHtml}</span><div class="cmrh-t"><b>${E(cm.siteLabel)}</b><small title="${EA(cm.siteBase)}">${E(cm.siteBase || "")}</small></div>`;
    }
    const qInp = $("cm-q");
    if (qInp && qInp.value !== cm.q) qInp.value = cm.q;

    let html = cmKeyBoxHtml();
    if (cm.loading) {
      html += '<div class="cmempty">正在拉取模型目录…</div>';
    } else {
      if (cm.err) html += `<div class="cmerr">${E(cm.err)}</div>`;
      const q = cm.q.trim().toLowerCase();
      const pins = cmPins();
      const filtered = cm.models.filter((m) => {
        if (!q) return true;
        const d = (cm.meta.get(m) || {}).display_name || "";
        return m.toLowerCase().includes(q) || d.toLowerCase().includes(q);
      });
      const pinSet = new Set(pins);
      const pinnedHere = pins.filter((n) => cm.models.includes(n) && (!q || n.toLowerCase().includes(q)));
      const rest = filtered.filter((n) => !pinSet.has(n));
      if (pinnedHere.length) {
        html += `<div class="cmsec">常用模型（${pinnedHere.length}）</div>` + pinnedHere.map((m) => cmRowHtml(m, pins)).join("");
      }
      if (rest.length) {
        html += `<div class="cmsec">${cm.q ? `搜索结果（${rest.length}）` : `全部模型（${rest.length}）`}</div>` + rest.map((m) => cmRowHtml(m, pins)).join("");
      }
      if (!filtered.length && !cm.err) html += '<div class="cmempty">没有匹配的模型，可在下方直接输入模型 ID。</div>';
    }
    const box = elR.querySelector(".cm-list");
    if (box) box.innerHTML = html;
  }

  function cmEnsurePopEvents() {
    const pop = $("cmodel-pop");
    if (!pop || pop.dataset.bound === "1") return;
    pop.dataset.bound = "1";
    pop.addEventListener("click", (e) => {
      const t = e.target;
      if (!(t instanceof Element)) return;
      if (t.closest("#cm-close")) { cmSetOpen(false); return; }
      const sb = t.closest("[data-cm-site]");
      if (sb) { cmSelectSite(sb.dataset.cmSite); return; }
      const pin = t.closest("[data-cm-pin]");
      if (pin) {
        e.stopPropagation();
        const n = pin.dataset.cmPin;
        const cur = cmPins();
        const next = cur.includes(n) ? cur.filter((x) => x !== n) : cur.concat([n]).slice(0, 24);
        try { localStorage.setItem("rsi.llm.pinnedModels", JSON.stringify(next)); } catch (_) {}
        if (typeof mpickPaintPins === "function" && typeof mpickPaintGroups === "function") {
          try { mpickPaintPins(); mpickPaintGroups(); } catch (_) {}
        }
        cmPaintRight();
        return;
      }
      const row = t.closest("[data-cm-pick]");
      if (row) { cmApplySwitch({ model: row.dataset.cmPick }); return; }
      if (t.closest("#cm-reload")) { cmSelectSite(cm.siteKey); return; }
      if (t.closest("#cm-key-toggle")) {
        cm.showKeyBox = !cm.showKeyBox;
        cmPaintRight();
        const ki = $("cm-key-inp"); if (ki) ki.focus();
        return;
      }
      if (t.closest("#cm-key-go")) { cmSaveKeyAndFetch(); return; }
      if (t.closest("#cm-manual-btn")) {
        const mi = $("cm-manual");
        if (mi && mi.value.trim()) cmApplySwitch({ model: mi.value.trim() });
        return;
      }
      if (t.closest("#cm-goto-settings")) {
        cmSetOpen(false);
        if (typeof shellOpen === "function") shellOpen("llm");
      }
    });
    pop.addEventListener("input", (e) => {
      if (e.target && e.target.id === "cm-q") {
        cm.q = e.target.value;
        cmPaintRight();
      }
    });
    pop.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        cmSetOpen(false);
        const b = $("cmodel-btn"); if (b) b.focus();
        e.stopPropagation();
        return;
      }
      if (e.key === "Enter") {
        if (e.target && e.target.id === "cm-key-inp") { e.preventDefault(); cmSaveKeyAndFetch(); }
        else if (e.target && e.target.id === "cm-manual") {
          e.preventDefault();
          if (e.target.value.trim()) cmApplySwitch({ model: e.target.value.trim() });
        }
      }
      e.stopPropagation();
    });
  }

  function cmRenderAll() {
    const pop = $("cmodel-pop");
    if (!pop) return;
    pop.innerHTML = `
      <div class="cm-pop-h">
        <div class="cm-pop-title">切换模型 <small>点模型即热生效 · 下轮对话使用</small></div>
        <button type="button" class="chip-x" id="cm-close" title="关闭（Esc）">✕</button>
      </div>
      <div class="cm-cols">
        <div class="cm-left">
          <div class="cmcol-h">模型供应商 / 站点</div>
          <div class="cm-left-list" id="cm-left-list"></div>
        </div>
        <div class="cm-right">
          <div class="cm-right-top">
            <div class="cm-right-sub" id="cm-right-sub"></div>
            <div class="cm-tools">
              <input type="search" id="cm-q" placeholder="搜索模型名…" autocomplete="off" spellcheck="false">
              <button type="button" class="btn ghost cm-mini" id="cm-reload" title="重新拉取当前站点模型">↻</button>
              <button type="button" class="btn ghost cm-mini" id="cm-key-toggle" title="填写 / 更换当前站点的 API Key">Key</button>
            </div>
          </div>
          <div class="cm-right-body" id="cm-right-body"><div class="cm-list"></div></div>
          <div class="cm-foot">
            <input type="text" id="cm-manual" placeholder="手填模型 ID 回车切换，如 deepseek-v4.1-flash" spellcheck="false">
            <button type="button" class="btn ghost cm-mini" id="cm-manual-btn">用此模型</button>
            <button type="button" class="cm-link" id="cm-goto-settings">管理密钥 ↗</button>
          </div>
          <div class="cm-status" id="cm-status" hidden></div>
        </div>
      </div>`;
    cmPaintLeft();
    cmPaintRight();
  }

  function cmStatus(msg, isErr) {
    const s = $("cm-status");
    if (s) { s.hidden = false; s.className = "cm-status " + (isErr ? "err" : "ok"); s.textContent = msg; }
  }

  async function cmSaveKeyAndFetch() {
    const inp = $("cm-key-inp");
    const key = inp ? inp.value.trim() : "";
    if (!key && cm.kind !== "anthropic_new") { cmStatus("请填入 API Key 后再拉取", true); return; }
    if (key && /[^\x00-\x7F]/.test(key)) { cmStatus("API Key 含非 ASCII 字符（如中文/全角符号），请检查复制内容", true); return; }
    if (key && cm.siteId && cm.siteId !== "custom" && cm.kind !== "anthropic_new") {
      try { localStorage.setItem("react-agent:llmkey:" + cm.siteId, key); } catch (_) {}
    }
    cm.needKey = false;
    cm.showKeyBox = cm.kind === "anthropic_new" && !!inp && document.activeElement === inp ? cm.showKeyBox : false;
    if (cm.kind === "anthropic_new") {
      // 内置静态目录无需 key 即可展示；key 仅在用户点选某个模型切换时一并写入
      await cmFetchModels("POST", { provider: "anthropic", base_url: cm.siteBase }, true);
      if (inp) inp.value = "";
      return;
    }
    const body = { provider: cm.siteProvider, base_url: cm.siteBase };
    if (key) body.api_key = key;
    await cmFetchModels("POST", body, false);
  }

  async function cmApplySwitch(opts) {
    const model = String(opts.model || "").trim();
    if (!model) return;
    const llm = { provider: cm.siteProvider, model };
    if (cm.siteProvider === "anthropic") {
      llm.base_url = cm.siteBase || "https://api.anthropic.com";
    } else if (cm.siteProvider === "openai" && cm.siteBase) {
      llm.base_url = cm.siteBase;
    } else if (cm.siteProvider === "ollama" && cm.siteBase) {
      llm.base_url = cm.siteBase;
    }
    // 当前 openai 连接内切换模型：不重复传 key（沿用服务端 env）；
    // 切到其他站点：若用户刚在 key 框输入了 key 则一并带上，否则用 localStorage 记忆的站点 key。
    const keyInp = $("cm-key-inp");
    const typedKey = keyInp ? keyInp.value.trim() : "";
    const useKey = typedKey || (cm.siteProvider === "openai" && normBase(cm.siteBase) !== normBase(cm.cur.base_url) ? cmSavedKeyFor(cm.siteId) : "");
    if (useKey) {
      if (/[^\x00-\x7F]/.test(useKey)) { cmStatus("API Key 含非 ASCII 字符，请修正后再切换", true); return; }
      llm.api_key = useKey;
    }
    cmStatus("正在热切换模型…", false);
    try {
      await apiJson("PUT", "/api/config", { llm });
      if (llm.api_key && cm.siteId && cm.siteId !== "custom") {
        try { localStorage.setItem("react-agent:llmkey:" + cm.siteId, llm.api_key); } catch (_) {}
      }
      await cmRefreshCur();
      // 同步设置页表单（若在抽屉后打开）与常用高亮
      try { if (typeof loadConfig === "function") await loadConfig(); } catch (_) {}
      cmSetOpen(false);
      if (typeof setStatus === "function") setStatus(`已切换模型：${model}（下轮对话生效）`);
    } catch (e) {
      cmStatus("切换失败：" + (e.message || e), true);
    }
  }

  async function cmSetOpen(open) {
    const pop = $("cmodel-pop"), btn = $("cmodel-btn");
    if (!pop) return;
    cm.open = !!open;
    pop.hidden = !open;
    if (btn) btn.classList.toggle("on", !!open);
    if (!open) return;
    pop.innerHTML = '<div class="cmempty" style="padding:26px">正在准备模型目录…</div>';
    try { if (typeof loadPresets === "function") await loadPresets(); } catch (_) {}
    await cmRefreshCur();
    if (!cm.open) return; // 等待期间被用户关掉
    try {
      cmBuildSites();
      cmRenderAll();
    } catch (e) {
      pop.innerHTML = `<div class="cmempty" style="padding:26px;color:var(--err)">打开模型选择器失败：${E(e && e.message ? e.message : e)}</div>`;
      return;
    }
    // 默认选中：当前 base_url 所在站点（或当前协议连接）；否则第一项
    const curKey = cm.cur.provider === "openai"
      ? (cm.sites.find((s) => s.provider === "openai" && normBase(s.base) === normBase(cm.cur.base_url)) || {}).key
      : (cm.sites.find((s) => s.isCurSite) || cm.sites.find((s) => s.provider === cm.cur.provider) || {}).key;
    await cmSelectSite(curKey || (cm.sites[0] && cm.sites[0].key) || "");
    const q = $("cm-q");
    if (q) setTimeout(() => q.focus(), 30);
  }

  function bindComposerModel() {
    const btn = $("cmodel-btn"), wrap = $("cmodel-wrap");
    if (!btn || !wrap) return;
    btn.onclick = (e) => { e.stopPropagation(); cmSetOpen(!cm.open); };
    cmEnsurePopEvents();
    document.addEventListener("click", (e) => {
      const t = e.target;
      if (cm.open && !e.composedPath().includes(wrap)) cmSetOpen(false);
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && cm.open) { cmSetOpen(false); btn.focus(); }
    });
    cmRefreshCur();
    // 兜底：其他入口保存配置后（如设置页保存按钮）同步会话框胶囊；轮询只在页面可见时低频执行。
    setInterval(() => {
      if (document.visibilityState && document.visibilityState !== "visible") return;
      if (!cm.open) cmRefreshCur();
    }, 30000);
  }

  function init() {
    bindSidebarRail();
    bindComposerModel();
    xdLoad(); // 启动即拉一次跨目录/自动授权状态，避免设置页打开前复选框显示默认 false 误导
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
