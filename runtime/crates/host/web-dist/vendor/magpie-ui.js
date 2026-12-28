/* Magpie 前端共享组件（设置 → 本地网关 与 扩展 → 插件 共用，保证两端行为严格一致）：
 * 1. 渠道 Logo（插件自带图标 → 品牌 SVG → 首字母方块）
 * 2. 登录方式标签/提示（明示「网页登录」与「本机导入/密钥填写·不弹网页」的差异）
 * 3. 交互式登录面板（轮询任务、浏览器链接与系统浏览器打开、动态输入框、取消任务）
 * 4. 自定义 Auto 路由组构建器（按关键词搜索模型 → 勾选各平台模型 → 取名如 deepseek-4.1-flash）
 * 封装为 IIFE，只暴露 window.RSI_MagpieUI。 */
(() => {
  "use strict";

  function esc(v) {
    return String(v == null ? "" : v)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }
  const escAttr = esc;

  async function apiJson(method, url, body) {
    const r = await fetch(url, {
      method,
      cache: "no-store",
      headers: body !== undefined ? { "content-type": "application/json" } : undefined,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const v = await r.json().catch(() => ({}));
    if (!r.ok) {
      const msg = (v && v.error && v.error.message) || (v && v.message) || ("HTTP " + r.status);
      const err = new Error(msg);
      err.status = r.status;
      err.payload = v;
      throw err;
    }
    return v;
  }

  function providerLogo(providerId, icon, name, cls) {
    if (typeof window.RSI_PROVIDER_LOGO === "function") {
      return window.RSI_PROVIDER_LOGO(providerId, icon, name, cls || "vico mico");
    }
    return `<span class="${escAttr(cls || "vico mico")} mico-mono">${esc(String(name || providerId || "?").slice(0, 1).toUpperCase())}</span>`;
  }

  function modelLogo(modelId, platform, cls) {
    if (typeof window.RSI_MODEL_LOGO === "function") {
      return window.RSI_MODEL_LOGO(modelId, platform, cls || "mico");
    }
    return "";
  }

  // pkg 包名 → 品牌 key（精选插件尚未安装、没有 provider.icon 时也能显示准确品牌 Logo）
  function pluginLogo(pkg, provId, provIcon, title, cls) {
    const s = String(pkg || "").toLowerCase();
    const map = [
      ["workbuddy", "workbuddy"], ["codebuddy", "workbuddy"], ["trae", "trae"], ["qoder", "qoder"],
      ["kiro", "kiro"], ["kilo", "kilo"], ["opencode", "opencode"], ["zcode", "zcode"],
      ["modelscope", "modelscope"], ["officeace", "officeace"], ["joyclaw", "joyclaw"],
      ["dumate", "dumate"], ["baidu", "baidu"], ["deepseek", "deepseek"], ["qwen", "qwen"],
    ];
    for (const [kw, pid] of map) {
      if (s.indexOf(kw) !== -1) return providerLogo(pid, "", title || pid, cls);
    }
    return providerLogo(provId || "", provIcon || "", title, cls);
  }

  function methodTag(m) {
    const k = (m && m.kind) || "oauth";
    if (k === "browser") return "网页 OAuth";
    if (k === "local-import") return "本机导入·不弹网页";
    if (k === "api") return "密钥填写·不弹网页";
    if (k === "form") return "参数输入";
    return "OAuth 授权";
  }

  function methodOptionLabel(m) {
    const label = String((m && m.label) || "");
    const short = label.length > 52 ? label.slice(0, 52) + "…" : label;
    return `[${methodTag(m)}] ${short}`;
  }

  function defaultMethodIndex(methods) {
    const list = Array.isArray(methods) ? methods : [];
    for (const k of ["browser", "oauth", "form"]) {
      const i = list.findIndex((m) => (m.kind || "oauth") === k);
      if (i >= 0) return i;
    }
    const nonLocal = list.findIndex((m) => m.kind !== "local-import");
    if (nonLocal >= 0) return nonLocal;
    return 0;
  }

  function defaultMethod(methods) {
    const list = Array.isArray(methods) ? methods : [];
    if (!list.length) return null;
    return list[defaultMethodIndex(list)] || list[0];
  }

  function methodTip(m) {
    if (!m) return "该渠道未提供可用登录方式。";
    switch (m.kind) {
      case "local-import":
        return "本机导入：只读取本机已安装且已登录的客户端登录态，不会弹出网页。若提示「未检测到本机客户端登录态」，说明电脑上没有登录该客户端，请切换为下方的 API Key / ptKey 密钥方式。";
      case "api":
        return "密钥登录（不弹网页）：点击登录后，下方会按顺序出现输入项（如 ptKey、API Key、备注等），逐项填入提交即可；可留空的可选项可直接提交空值。多行 JSON 配置会自动合并为单行。";
      case "form":
        return "参数输入登录：先在下方输入框提交域名/令牌等参数，随后按给出的网页链接或授权码（Code）继续完成登录。";
      default:
        return "网页授权：点击登录后会自动尝试打开系统默认浏览器；若浏览器未弹出，点下方「在系统浏览器打开登录页」按钮即可。若网页给出授权码（Code）需要回填，粘贴到下方输入框提交。";
    }
  }

  // ── 交互式登录面板（单任务实例，输入框内容不被轮询覆盖）────────────────────
  function createLoginBox(opts) {
    const o = opts || {};
    const provider = o.provider || "";
    const label = o.label || provider;
    const el = document.createElement("div");
    el.className = "mbu-login-box";
    el.setAttribute("data-mbu-login-box", provider);
    el.hidden = true;

    let taskId = o.taskId || "";
    let timer = null;
    let lastAwaitingSig = "";
    let lastUrlSig = "";
    let lastLog = "";
    let submitBusy = false;
    let settledNotified = false;
    let closed = false;
    let lastState = null;

    function statusLabel(st) {
      if (st.status === "running") return { text: "进行中", cls: "up" };
      if (st.status === "done") return { text: "登录成功", cls: "ok" };
      if (st.status === "cancelled") return { text: "已取消", cls: "muted" };
      return { text: st.status === "timeout" ? "超时" : "未成功", cls: "err" };
    }

    // 一次性建好持久 DOM 骨架，轮询只更新各分区的 text/局部 innerHTML，
    // 绝不重建正在输入的 <input>（否则用户填长密钥到一半会被轮询清空）。
    el.innerHTML = `
      <div class="mbu-login-head">
        <span class="mbu-login-title"></span>
        <span class="mbu-badge" data-mbu-lbadge></span>
        <span class="mbu-login-head-acts">
          <button type="button" class="mbu-btn mbu-btn-danger" data-mbu-cancel="1" hidden>取消登录</button>
          <button type="button" class="mbu-btn" data-mbu-hide="1">关闭</button>
        </span>
      </div>
      <div class="mbu-login-msg" data-mbu-lmsg></div>
      <div class="mbu-login-links" data-mbu-lurls hidden></div>
      <div class="mbu-login-input" data-mbu-linput hidden></div>
      <details class="mbu-login-logwrap" data-mbu-ldet hidden>
        <summary>查看运行日志</summary>
        <pre class="mbu-login-log" data-mbu-llog></pre>
      </details>
    `;

    function draw(st) {
      lastState = st;
      const running = st.status === "running";
      const sl = statusLabel(st);
      const urls = Array.isArray(st.urls) ? st.urls : [];
      const firstUrl = urls[0] || "";

      const titleEl = el.querySelector(".mbu-login-title");
      if (titleEl) titleEl.textContent = `${label} 登录`;
      const badge = el.querySelector("[data-mbu-lbadge]");
      if (badge) { badge.textContent = sl.text; badge.className = `mbu-badge mbu-${sl.cls}`; }
      const hideBtn = el.querySelector("[data-mbu-hide]");
      if (hideBtn) hideBtn.textContent = running ? "收起（后台继续）" : "关闭";
      const cancelBtn = el.querySelector("[data-mbu-cancel]");
      if (cancelBtn) cancelBtn.hidden = !running;

      const msgEl = el.querySelector("[data-mbu-lmsg]");
      if (msgEl) msgEl.textContent = st.message || "";

      const urlSig = urls.join("|") + "@" + (running ? "run" : "end");
      const linksBox = el.querySelector("[data-mbu-lurls]");
      if (linksBox) {
        linksBox.hidden = !urls.length;
        if (urlSig !== lastUrlSig) {
          lastUrlSig = urlSig;
          linksBox.innerHTML = (urls.length && running
            ? `<button type="button" class="mbu-btn mbu-btn-accent" data-mbu-open-url="${escAttr(firstUrl)}">在系统浏览器打开登录页</button>` : "")
            + urls.map((u, i) => `<div class="mbu-login-linkrow">${running ? "" : (i === 0 ? "链接：" : "备用链接：")}<a href="${escAttr(u)}" target="_blank" rel="noopener noreferrer">${esc(u.length > 90 ? u.slice(0, 90) + "…" : u)}</a></div>`).join("");
        }
      }

      const aw = running && st.awaiting && typeof st.awaiting === "object" ? st.awaiting : null;
      const inputBox = el.querySelector("[data-mbu-linput]");
      if (inputBox) {
        const sig = aw ? JSON.stringify(aw) : "";
        if (sig !== lastAwaitingSig) {
          lastAwaitingSig = sig;
          if (!aw) {
            inputBox.hidden = true;
            inputBox.innerHTML = "";
          } else {
            const kind = aw.kind || "text";
            const isSecret = !!aw.secret;
            inputBox.hidden = false;
            inputBox.innerHTML = `
              <div class="mbu-login-prompt">${esc(aw.prompt || "请输入")}</div>
              ${aw.hint ? `<div class="mbu-login-hint">${esc(aw.hint)}</div>` : ""}
              <div class="mbu-login-inputrow">
                <input type="${isSecret ? "password" : "text"}" class="mbu-login-inp" data-mbu-inp="1" autocomplete="off" spellcheck="false"
                  placeholder="${kind === "key" ? "留空则自动沿用上一项" : (kind === "code" ? "粘贴授权码" : "在此输入，回车或点提交")}" />
                ${isSecret ? '<button type="button" class="mbu-btn mbu-eye" data-mbu-eye="1" title="显示/隐藏输入内容">显示</button>' : ""}
                <button type="button" class="mbu-btn mbu-btn-accent" data-mbu-submit="1">${kind === "key" ? "确认提交" : "提交"}</button>
              </div>
            `;
            const inp = inputBox.querySelector("[data-mbu-inp]");
            if (inp) setTimeout(() => { try { inp.focus(); } catch (_) {} }, 30);
          }
        }
      }

      const det = el.querySelector("[data-mbu-ldet]");
      const pre = el.querySelector("[data-mbu-llog]");
      if (det && pre) {
        if (det.hidden) det.open = false;
        det.hidden = !st.log;
        if (st.log !== lastLog) {
          lastLog = st.log;
          pre.textContent = st.log;
          if (det.open) pre.scrollTop = pre.scrollHeight;
        }
      }

      if (!running && !settledNotified) {
        settledNotified = true;
        stopTimer();
        if (typeof o.onSettled === "function") {
          try { o.onSettled(st); } catch (_) {}
        }
      }
    }

    function stopTimer() {
      if (timer) { clearInterval(timer); timer = null; }
    }

    async function tick() {
      if (!taskId || closed || el.hidden) return;
      try {
        const v = await apiJson("GET", "/api/magpie-plugins/login-status?id=" + encodeURIComponent(taskId));
        if (closed || !taskId) return;
        draw(v);
      } catch (e) {
        if (e.status === 404) {
          stopTimer();
          const msg = el.querySelector(".mbu-login-msg");
          if (msg) msg.textContent = "登录任务已过期或被清理，请重新点击「登录 / 重登」发起。";
        }
      }
    }

    function startPoll() {
      stopTimer();
      tick();
      timer = setInterval(tick, 1000);
    }

    async function start(methodLabel) {
      closed = false;
      settledNotified = false;
      lastAwaitingSig = "__init__";
      lastUrlSig = "__init__";
      lastLog = "";
      el.hidden = false;
      const mEl = el.querySelector("[data-mbu-lmsg]");
      if (mEl) mEl.textContent = `正在启动 ${label} 登录任务…`;
      const body = { provider };
      if (methodLabel) body.method = methodLabel;
      const v = await apiJson("POST", "/api/magpie-plugins/login", body);
      taskId = v.taskId || "";
      startPoll();
      return v;
    }

    function attach(id) {
      closed = false;
      settledNotified = false;
      taskId = id || "";
      lastAwaitingSig = "";
      lastUrlSig = "";
      lastLog = "";
      el.hidden = false;
      startPoll();
    }

    el.addEventListener("click", async (e) => {
      const b = e.target.closest ? e.target.closest("button") : null;
      if (!b || b.disabled) return;
      if (b.getAttribute("data-mbu-hide") !== null) {
        el.hidden = true;
        stopTimer();
        return;
      }
      if (b.getAttribute("data-mbu-cancel") !== null) {
        b.disabled = true;
        try {
          if (taskId) await apiJson("POST", "/api/magpie-plugins/login-cancel", { id: taskId });
        } catch (err) {
          // 即便取消请求失败也刷新一次状态（任务可能刚自行结束）
        }
        b.disabled = false;
        setTimeout(tick, 400);
        return;
      }
      if (b.getAttribute("data-mbu-eye") !== null) {
        const inp = el.querySelector("[data-mbu-inp]");
        if (inp) {
          inp.type = inp.type === "password" ? "text" : "password";
          b.textContent = inp.type === "password" ? "显示" : "隐藏";
        }
        return;
      }
      const openUrl = b.getAttribute("data-mbu-open-url");
      if (openUrl !== null) {
        b.disabled = true;
        const orig = b.textContent;
        try {
          await apiJson("POST", "/api/magpie-plugins/login-open", { id: taskId || undefined, url: openUrl || undefined });
          b.textContent = "已发送打开浏览器指令（若无窗口请检查任务栏）";
        } catch (err) {
          b.textContent = "打开失败，请点下方链接";
          window.open(openUrl, "_blank", "noopener");
        }
        setTimeout(() => { b.disabled = false; b.textContent = orig; }, 2500);
        return;
      }
      if (b.getAttribute("data-mbu-submit") !== null) {
        if (submitBusy || !taskId) return;
        const inp = el.querySelector("[data-mbu-inp]");
        const input = inp ? inp.value : "";
        submitBusy = true;
        b.disabled = true;
        const orig = b.textContent;
        b.textContent = "提交中…";
        try {
          await apiJson("POST", "/api/magpie-plugins/login-input", { id: taskId, input });
          if (inp) inp.value = "";
          lastAwaitingSig = "__submitted__";
          await new Promise((r) => setTimeout(r, 350));
          await tick();
        } catch (err) {
          const promptEl = el.querySelector(".mbu-login-prompt");
          if (promptEl) promptEl.textContent = "提交失败：" + err.message + "（可重试或重新发起登录）";
        } finally {
          submitBusy = false;
          b.disabled = false;
          b.textContent = orig;
        }
      }
    });

    el.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && e.target && e.target.getAttribute("data-mbu-inp") !== null) {
        e.preventDefault();
        const b = el.querySelector("[data-mbu-submit]");
        if (b && !b.disabled) b.click();
      }
    });

    function destroy() {
      closed = true;
      stopTimer();
      if (el.parentNode) el.parentNode.removeChild(el);
    }

    function reveal() {
      closed = false;
      el.hidden = false;
      if (taskId) startPoll();
    }

    return {
      el,
      start,
      attach,
      reveal,
      tick,
      destroy,
      isRunning: () => !!(lastState && lastState.status === "running"),
      getTaskId: () => taskId,
    };
  }

  // ── 自定义 Auto 路由组构建器 ─────────────────────────────────────────────
  // slug 规则与 Host routegroups.rs 的 slugify(keep_dot=true) 完全一致（只影响预览文案；
  // 真实 public_id 以后端 `group add` 回读的 `v.group.public_id` 为准）。
  function slugPreview(name, keepDot) {
    const s = String(name || "").trim().toLowerCase();
    let out = "";
    for (const ch of s) {
      if (/^[a-z0-9]$/.test(ch) || ch === "-" || (keepDot && ch === ".")) out += ch;
      else out += "-";
    }
    return out.replace(/-+/g, "-").replace(/^-|-$/g, "");
  }

  const ROUTING_OPTIONS = [
    ["smart", "smart · 智能（默认：订阅余量充足里最快续费的优先，故障自动切换）"],
    ["order", "order · 按勾选顺序（先用第一家直到不能回答，自动切下一家）"],
    ["rotate", "rotate · 轮换（每个新回合轮到下一个成员平台）"],
    ["drain", "drain · 用满切换（一个账号用完再换下一个，不主动切回）"],
    ["usage", "usage · 剩余额度最多优先"],
    ["pace", "pace · 周配额节奏（按剩余周配额/剩余小时最优分配）"],
    ["free", "free · 免费额度优先"],
    ["fast", "fast · 最近响应最快优先"],
    ["cheap", "cheap · 当前成本最低优先"],
  ];
  const STAYS_OPTIONS = [
    ["auto", "auto · 默认（缓存值得保留时保持上次账号，失效/无额度自动换）"],
    ["turn", "turn · 只在单轮内保持（每次发新消息都按 routing 重新选）"],
    ["session", "session · 整个会话尽量保持同一家"],
    ["off", "off · 每次请求都重新路由"],
  ];

  function createAutoGroupBuilder(container, opts) {
    const o = opts || {};
    const state = {
      loading: true,
      loaded: false,
      options: null,
      groups: [],
      provMap: new Map(),
      selected: new Set(),
      search: "",
      name: "",
      routing: "smart",
      stays: "auto",
      autoMode: false,
      editing: "",
      busy: false,
      msg: "",
      msgOk: false,
      lastCreated: "",
    };

    container.innerHTML = `<div class="mbu-ag"><p class="hint" data-mbu-loading>正在加载模型目录与现有路由组…</p></div>`;
    const root = container.firstElementChild;

    function metaMap() {
      const m = new Map();
      const meta = (state.options && state.options.models_meta) || [];
      for (const x of meta) if (x && x.name) m.set(x.name, x);
      return m;
    }

    function realModels() {
      const models = (state.options && state.options.models) || [];
      return models.filter((m) => typeof m === "string" && !m.startsWith("auto/") && !m.startsWith("group/"));
    }

    function platformOf(m, mm) {
      const meta = mm.get(m) || {};
      const pre = m.indexOf("/") > 0 ? m.split("/")[0] : "";
      if (pre && state.provMap.has(pre)) return pre;
      if (meta.platform && meta.platform !== "system") return meta.platform;
      return pre || meta.platform || "其他";
    }

    function shortName(m) {
      const i = m.indexOf("/");
      return i > 0 ? m.slice(i + 1) : m;
    }

    function matches(m, q, mm) {
      if (!q) return true;
      const meta = mm.get(m) || {};
      const plat = platformOf(m, mm);
      const hay = `${m} ${meta.display_name || ""} ${plat}`.toLowerCase();
      return q.split(/\s+/).filter(Boolean).every((tok) => hay.indexOf(tok) !== -1);
    }

    function previewId() {
      if (state.autoMode) return state.name.trim() ? ("auto/" + slugPreview(state.name, false)) : "";
      const sl = slugPreview(state.name, true);
      return sl ? ("group/" + sl) : "";
    }

    function drawShell() {
      root.innerHTML = `
        <div class="mbu-ag-head">
          <div>
            <b class="mbu-ag-title" data-mbu-ag-title>新建自定义 Auto 组</b>
            <div class="mbu-ag-sub">搜索模型 → 勾选各平台同名/同系列模型 → 自定义组名，保存后可直接在模型列表选定并自动路由</div>
          </div>
          <button type="button" class="mbu-btn" data-mbu-refresh="1" ${state.busy ? "disabled" : ""}>刷新目录</button>
        </div>
        <div class="mbu-ag-searchrow">
          <input type="text" class="mbu-ag-search" data-mbu-search="1" placeholder="搜索模型，如 deepseek / glm / kimi（空格可组合多个词）" value="${escAttr(state.search)}" />
        </div>
        <div class="mbu-ag-tools">
          <button type="button" class="mbu-btn" data-mbu-pick-all="1">全选当前搜索结果</button>
          <button type="button" class="mbu-btn" data-mbu-merge-name="1" title="把已选模型（未勾选时则为当前搜索结果）的同名跨平台模型一起加进组">同名模型跨平台归并</button>
          <button type="button" class="mbu-btn" data-mbu-clear-sel="1">清空已选</button>
          <span class="mbu-ag-cnt" data-mbu-cnt></span>
        </div>
        <div class="mbu-ag-results" data-mbu-results></div>
        <div class="mbu-ag-selwrap">
          <div class="mbu-ag-subhead">已选成员（<span data-mbu-selcnt>0</span> 个，按优先级从上到下排列，智能策略会综合健康度/额度自动切换）</div>
          <div class="mbu-ag-chips" data-mbu-chips></div>
        </div>
        <div class="mbu-ag-form">
          <div class="mbu-ag-field">
            <label>组名（可自由命名，例如 <code>deepseek-4.1-flash</code>）</label>
            <input type="text" data-mbu-name="1" placeholder="deepseek-4.1-flash" value="${escAttr(state.name)}" ${state.editing ? "" : ""} />
          </div>
          <div class="mbu-ag-autochk" data-mbu-autowrap ${state.editing ? "hidden" : ""}>
            <label><input type="checkbox" data-mbu-automode="1" ${state.autoMode ? "checked" : ""} /> 建成同名 <code>auto/&lt;模型名&gt;</code> 组（需有成员尾段与该名匹配；不勾选则建成自由命名的 <code>group/...</code> 组，<b>推荐</b>）</label>
          </div>
          <div class="mbu-ag-preview" data-mbu-preview></div>
          <div class="mbu-ag-grid2">
            <div class="mbu-ag-field">
              <label>routing（后台各平台自动路由策略）</label>
              <select data-mbu-routing="1">${ROUTING_OPTIONS.map(([v, l]) => `<option value="${v}" ${state.routing === v ? "selected" : ""}>${esc(l)}</option>`).join("")}</select>
            </div>
            <div class="mbu-ag-field">
              <label>stays（会话内保持）</label>
              <select data-mbu-stays="1">${STAYS_OPTIONS.map(([v, l]) => `<option value="${v}" ${state.stays === v ? "selected" : ""}>${esc(l)}</option>`).join("")}</select>
            </div>
          </div>
          <div class="mbu-ag-actions">
            <button type="button" class="mbu-btn mbu-btn-accent" data-mbu-save="1" ${state.busy ? "disabled" : ""}>${state.busy ? "提交中…" : (state.editing ? "保存修改" : "创建 Auto 组")}</button>
            ${state.editing ? '<button type="button" class="mbu-btn" data-mbu-cancel-edit="1">取消编辑</button>' : ""}
            <span class="mbu-ag-msg ${state.msgOk ? "ok" : "err"}" data-mbu-msg>${esc(state.msg)}</span>
          </div>
          <div class="mbu-ag-created" data-mbu-created hidden></div>
        </div>
        ${o.showGroupList === false ? "" : `
        <div class="mbu-ag-existing">
          <div class="mbu-ag-subhead">已有路由组（点「选用」直接设为当前对话模型）</div>
          <div data-mbu-grouplist></div>
        </div>`}
      `;
      drawResults();
      drawSelected();
      drawPreview();
      drawGroupList();
    }

    function drawResults() {
      const box = root.querySelector("[data-mbu-results]");
      const cnt = root.querySelector("[data-mbu-cnt]");
      if (!box) return;
      if (state.loading) { box.innerHTML = `<div class="mbu-ag-empty">正在加载模型目录…</div>`; return; }
      if (state.options && state.options.__err) {
        box.innerHTML = `<div class="mbu-ag-empty err">模型目录读取失败：${esc(state.options.__err)}（本地网关未启动时可先在设置里「一键启动」本地网关，再点「刷新目录」）</div>`;
        if (cnt) cnt.textContent = "";
        return;
      }
      const mm = metaMap();
      const q = state.search.trim().toLowerCase();
      const all = realModels();
      const filtered = all.filter((m) => matches(m, q, mm));
      if (cnt) cnt.textContent = `匹配 ${filtered.length} / 共 ${all.length} 个模型`;
      const rows = filtered.slice(0, 150).map((m) => {
        const meta = mm.get(m) || {};
        const plat = platformOf(m, mm);
        const pinfo = state.provMap.get(plat) || {};
        const checked = state.selected.has(m) ? "checked" : "";
        return `<label class="mbu-ag-row" title="${escAttr(m)}${meta.display_name ? " · " + escAttr(meta.display_name) : ""}">
          <input type="checkbox" data-mbu-check="${escAttr(m)}" ${checked} />
          <span class="mbu-ag-mlogo">${modelLogo(m, plat, "mico mbu-ico")}</span>
          <span class="mbu-ag-mname">${esc(shortName(m))}</span>
          <span class="mbu-ag-plat">${providerLogo(plat, pinfo.icon || "", pinfo.name || plat, "vico mbu-pico")}<span>${esc(plat)}</span></span>
        </label>`;
      }).join("");
      box.innerHTML = rows || `<div class="mbu-ag-empty">没有匹配「${esc(state.search)}」的模型${all.length ? "（换个关键词试试）" : "（请先确认本地网关已启动）"}</div>`;
      if (filtered.length > 150) {
        box.insertAdjacentHTML("beforeend", `<div class="mbu-ag-more">仅展示前 150 条；「全选当前搜索结果」会加入全部 ${filtered.length} 条，已选中的成员不受筛选影响。</div>`);
      }
    }

    function drawSelected() {
      const box = root.querySelector("[data-mbu-chips]");
      const cnt = root.querySelector("[data-mbu-selcnt]");
      if (cnt) cnt.textContent = String(state.selected.size);
      if (!box) return;
      const arr = Array.from(state.selected).sort();
      box.innerHTML = arr.length ? arr.map((m) => {
        const mm = metaMap();
        const plat = platformOf(m, mm);
        return `<span class="mbu-sel-chip" title="${escAttr(m)}">${modelLogo(m, plat, "mico mbu-ico")}<span class="mbu-sel-plat">${esc(plat)}/</span><span>${esc(shortName(m))}</span><button type="button" class="mbu-chip-x" data-mbu-rm="${escAttr(m)}" title="移出该成员">×</button></span>`;
      }).join("") : `<span class="mbu-ag-hint">尚未选择模型。例：在上方搜索 <code>deepseek</code>，勾选 WorkBuddy、Trae、Qoder 等平台里的 DeepSeek 模型，再取个组名即可。</span>`;
    }

    function drawPreview() {
      const box = root.querySelector("[data-mbu-preview]");
      if (!box) return;
      const id = previewId();
      box.innerHTML = id
        ? `生成模型 id（保存后可勾选列表直接选用）：<code>${esc(id)}</code>`
        : (state.autoMode
          ? `填写上方组名后生成 <code>auto/&lt;模型名&gt;</code>`
          : `填写上方组名后自动生成 <code>group/...</code>（名字可自由起，成员也可跨模型混编）`);
      const title = root.querySelector("[data-mbu-ag-title]");
      if (title) title.textContent = state.editing ? "编辑路由组（内部 id 不变）" : "新建自定义 Auto 组";
    }

    function drawGroupList() {
      const box = root.querySelector("[data-mbu-grouplist]");
      if (!box) return;
      const gs = state.groups.filter((g) => g.visible !== false);
      if (!gs.length) { box.innerHTML = `<div class="mbu-ag-empty">暂无可见路由组</div>`; return; }
      box.innerHTML = gs.slice(0, 80).map((g) => {
        const pub = g.public_id || ("group/" + g.internal_id);
        const isGroup = pub.indexOf("group/") === 0;
        return `<div class="mbu-gl-row">
          <span class="mbu-gl-name" title="成员：${escAttr((g.members || []).map((m) => m.id).join(", "))}">${esc(g.name || pub)}</span>
          <code class="mbu-gl-id">${esc(pub)}</code>
          <span class="mbu-badge">${isGroup ? "自定义" : "auto"} · ${(g.members || []).length}人 · ${esc(g.routing || "")}</span>
          <span class="mbu-gl-acts">
            <button type="button" class="mbu-btn" data-mbu-use="${escAttr(pub)}">选用</button>
            <button type="button" class="mbu-btn" data-mbu-edit="${escAttr(g.internal_id)}">编辑</button>
          </span>
        </div>`;
      }).join("");
    }

    function pickModelId(id) {
      if (!id) return;
      if (typeof o.onPick === "function") { o.onPick(id); return; }
      if (typeof window.RSI_PICK_MODEL === "function") window.RSI_PICK_MODEL(id);
      // 提示用户模型选择器位置
      state.msg = `已切换当前模型选择为 ${id}（保存配置后生效）`;
      state.msgOk = true;
      const msgEl = root.querySelector("[data-mbu-msg]");
      if (msgEl) { msgEl.textContent = state.msg; msgEl.className = "mbu-ag-msg ok"; }
    }

    async function refresh(force) {
      state.loading = true;
      drawResults();
      try {
        const [opts, list, provs] = await Promise.all([
          apiJson("GET", "/api/routegroups/options").catch((e) => ({ models: [], models_meta: [], __err: e.message })),
          apiJson("GET", "/api/routegroups").catch(() => ({ groups: [] })),
          apiJson("GET", "/api/upstream/providers").catch(() => ({ providers: [] })),
        ]);
        state.options = opts;
        state.groups = Array.isArray(list.groups) ? list.groups : [];
        state.provMap = new Map();
        for (const p of (provs.providers || [])) {
          if (p && p.id) state.provMap.set(p.id, p);
        }
        state.loaded = true;
      } finally {
        state.loading = false;
        drawResults();
        drawSelected();
        drawGroupList();
      }
    }

    function resetForm() {
      state.editing = "";
      state.name = "";
      state.selected = new Set();
      state.autoMode = false;
      state.msg = "";
      state.lastCreated = "";
      drawShell();
    }

    async function loadGroup(internalId) {
      if (!state.loaded) await refresh(true);
      const g = state.groups.find((x) => x.internal_id === internalId);
      if (!g) { state.msg = "未找到该组（列表可能刚变化），请点「刷新目录」"; state.msgOk = false; drawShell(); return; }
      state.editing = g.internal_id;
      state.name = g.name || "";
      state.selected = new Set((g.members || []).map((m) => m.id));
      state.routing = g.routing || "smart";
      state.stays = g.stays || "auto";
      state.autoMode = String(g.public_id || "").indexOf("auto/") === 0;
      state.msg = "";
      drawShell();
      const nameInp = root.querySelector("[data-mbu-name]");
      if (nameInp) nameInp.focus();
    }

    root.addEventListener("input", (e) => {
      const t = e.target;
      if (t.getAttribute("data-mbu-search") !== null) {
        state.search = t.value;
        drawResults();
      } else if (t.getAttribute("data-mbu-name") !== null) {
        state.name = t.value;
        drawPreview();
      }
    });

    root.addEventListener("change", (e) => {
      const t = e.target;
      if (t.getAttribute("data-mbu-check") !== null) {
        const m = t.getAttribute("data-mbu-check");
        if (t.checked) state.selected.add(m); else state.selected.delete(m);
        drawSelected();
      } else if (t.getAttribute("data-mbu-automode") !== null) {
        state.autoMode = t.checked;
        drawPreview();
      } else if (t.getAttribute("data-mbu-routing") !== null) {
        state.routing = t.value;
      } else if (t.getAttribute("data-mbu-stays") !== null) {
        state.stays = t.value;
      }
    });

    root.addEventListener("click", async (e) => {
      const b = e.target.closest ? e.target.closest("button") : null;
      if (!b || b.disabled) return;
      if (b.getAttribute("data-mbu-refresh") !== null) { await refresh(true); return; }
      if (b.getAttribute("data-mbu-clear-sel") !== null) { state.selected = new Set(); drawSelected(); return; }
      if (b.getAttribute("data-mbu-pick-all") !== null) {
        const mm = metaMap();
        const q = state.search.trim().toLowerCase();
        for (const m of realModels()) if (matches(m, q, mm)) state.selected.add(m);
        drawSelected();
        return;
      }
      if (b.getAttribute("data-mbu-merge-name") !== null) {
        const mm = metaMap();
        // 未勾选任何模型时，自动用当前搜索结果作为种子（搜索 deepseek 后直接一键归并同名跨平台模型）
        const seedModels = state.selected.size ? Array.from(state.selected) : realModels().filter((m) => matches(m, state.search.trim().toLowerCase(), mm));
        if (!seedModels.length) {
          state.msg = "没有可归并的目标：请先输入关键词搜索模型（或勾选至少一个模型）";
          state.msgOk = false;
          drawShell();
          return;
        }
        for (const s of seedModels) state.selected.add(s);
        const dnSet = new Set();
        const tailSet = new Set();
        for (const m of seedModels) {
          const dn = ((mm.get(m) || {}).display_name || "").trim();
          if (dn) dnSet.add(dn);
          tailSet.add(m.split("/").pop());
        }
        let added = 0;
        for (const m of realModels()) {
          if (state.selected.has(m)) continue;
          const dn = ((mm.get(m) || {}).display_name || "").trim();
          if ((dn && dnSet.has(dn)) || (!dn && tailSet.has(m.split("/").pop())) || (dnSet.size && tailSet.has(m.split("/").pop()))) {
            // 优先 display_name 精确同名；无 display_name 的按尾段同名补充
            if (dn || tailSet.has(m.split("/").pop())) { state.selected.add(m); added++; }
          }
        }
        state.msg = `同名跨平台归并完成：新增 ${added} 个成员，当前共 ${state.selected.size} 个`;
        state.msgOk = true;
        drawShell();
        return;
      }
      const rm = b.getAttribute("data-mbu-rm");
      if (rm !== null) { state.selected.delete(rm); drawSelected(); return; }
      const useId = b.getAttribute("data-mbu-use");
      if (useId !== null) { pickModelId(useId); return; }
      const editId = b.getAttribute("data-mbu-edit");
      if (editId !== null) { await loadGroup(editId); return; }
      if (b.getAttribute("data-mbu-cancel-edit") !== null) { resetForm(); return; }
      const createdBtn = b.getAttribute("data-mbu-pick-created");
      if (createdBtn) { pickModelId(createdBtn); return; }

      if (b.getAttribute("data-mbu-save") !== null) {
        const name = state.name.trim();
        const members = Array.from(state.selected);
        if (!name) { state.msg = "请填组名（例如 deepseek-4.1-flash）"; state.msgOk = false; drawShell(); return; }
        if (!members.length) { state.msg = "请至少勾选一个模型成员"; state.msgOk = false; drawShell(); return; }
        state.busy = true;
        state.msg = state.editing ? "正在保存组配置…" : "正在创建组（调用 Magpie CLI 校验成员与策略）…";
        state.msgOk = true;
        drawShell();
        try {
          const body = { name, members, routing: state.routing, stays: state.stays };
          let pub = "";
          if (state.editing) {
            const v = await apiJson("PUT", "/api/routegroups/" + encodeURIComponent(state.editing), body);
            pub = (v.group && v.group.public_id) || state.editing;
          } else {
            if (state.autoMode) body.auto_model = name;
            const v = await apiJson("POST", "/api/routegroups", body);
            pub = (v.group && v.group.public_id) || ("group/" + slugPreview(name, true));
          }
          state.busy = false;
          state.editing = "";
          state.msg = `已保存并生效：${pub}`;
          state.msgOk = true;
          state.lastCreated = pub;
          drawShell();
          const cbox = root.querySelector("[data-mbu-created]");
          if (cbox) {
            cbox.hidden = false;
            cbox.innerHTML = `<span>组已就绪，后台会在所选平台模型间按 <code>${esc(state.routing)}</code> 路由。</span><button type="button" class="mbu-btn mbu-btn-accent" data-mbu-pick-created="${escAttr(pub)}">立即选用 ${esc(pub)}</button>`;
          }
          await refresh(false);
          if (typeof o.onCreated === "function") {
            try { await o.onCreated(pub, state); } catch (_) {}
          } else {
            pickModelId(pub);
          }
        } catch (err) {
          state.busy = false;
          state.msg = (state.editing ? "保存失败：" : "创建失败：") + err.message;
          state.msgOk = false;
          drawShell();
        }
      }
    });

    drawShell();
    refresh(true);

    return {
      el: root,
      refresh,
      loadGroup,
      reset: resetForm,
      getEditing: () => state.editing,
    };
  }

  window.RSI_MagpieUI = {
    providerLogo,
    modelLogo,
    pluginLogo,
    methodTag,
    methodOptionLabel,
    methodTip,
    defaultMethod,
    defaultMethodIndex,
    createLoginBox,
    createAutoGroupBuilder,
  };
})();
