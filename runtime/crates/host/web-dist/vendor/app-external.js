/* 外部 IDE / CLI 工作台（Claude Code / Codex / Gemini / OpenCode / Qwen / 自定义 ACP / 自定义命令）。
   整文件 IIFE + "use strict"，不泄漏全局词法绑定；仅暴露 window.RSI_OpenExternal。 */
(() => {
  "use strict";

  const ICON_SVG =
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">' +
    '<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="m7 9 3 3-3 3M13 15h4"/></svg>';
  const MODES = ["claude", "codex", "acp", "plain"];
  const MODE_LABELS = {
    claude: "Claude stream-json",
    codex: "Codex exec --json",
    acp: "ACP (JSON-RPC stdio)",
    plain: "自定义命令包装",
  };
  const MODE_PROTO = { claude: "stream-json", codex: "exec --json", acp: "ACP", plain: "自定义" };
  const CLAUDE_PERMS = [
    { id: "default", label: "default · 默认逐项确认" },
    { id: "acceptEdits", label: "acceptEdits · 自动接受文件编辑" },
    { id: "plan", label: "plan · 计划模式（只规划不改文件）" },
    { id: "bypassPermissions", label: "bypassPermissions · 跳过权限确认（谨慎）" },
  ];

  function esc(v) {
    return String(v == null ? "" : v).replace(/[&<>"']/g, (ch) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[ch]));
  }

  function toast(msg, isErr) {
    const text = String(msg == null ? "" : msg);
    try {
      if (typeof window.RSI_toast === "function") {
        window.RSI_toast(text, !!isErr);
        return;
      }
    } catch (_) {}
    try {
      const d = document.createElement("div");
      d.className = "excli-fallback-toast" + (isErr ? " err" : "");
      d.textContent = text;
      document.body.appendChild(d);
      setTimeout(() => { try { d.remove(); } catch (_) {} }, isErr ? 6500 : 3600);
    } catch (_) {}
  }

  function errMsg(data, status) {
    const d = data || {};
    const e = d.error;
    if (e && typeof e === "object") {
      const code = e.code ? String(e.code) : "";
      const m = e.message || e.msg || "";
      if (m) return (code && code !== "K400" ? "[" + code + "] " : "") + String(m);
      if (code) return "[" + code + "] 请求失败";
    }
    if (typeof e === "string" && e.trim()) return e;
    if (typeof d.message === "string" && d.message.trim()) return d.message;
    return "请求失败（HTTP " + status + "）";
  }

  async function api(method, path, bodyObj, opts) {
    const m = method || "GET";
    const timeoutMs = opts && typeof opts.timeoutMs === "number" ? opts.timeoutMs : 35000;
    const ctrl = new AbortController();
    const timer = timeoutMs > 0 ? setTimeout(() => { try { ctrl.abort(); } catch (_) {} }, timeoutMs) : null;
    try {
      const init = {
        method: m,
        cache: "no-store",
        headers: { "Content-Type": "application/json" },
        signal: ctrl.signal,
      };
      if (m !== "GET" && bodyObj !== undefined) init.body = JSON.stringify(bodyObj || {});
      const resp = await fetch(path, init);
      let data = null;
      try { data = await resp.json(); } catch (_) {}
      return {
        status: resp.status,
        ok: resp.ok && (!data || data.ok !== false),
        data: data && typeof data === "object" ? data : {},
      };
    } catch (e) {
      const aborted = e && e.name === "AbortError";
      return {
        status: 0,
        ok: false,
        data: { ok: false, error: { message: aborted ? "请求超时，请重试" : "网络请求失败：" + (e && e.message ? e.message : String(e)) } },
      };
    } finally {
      if (timer) clearTimeout(timer);
    }
  }

  async function copyText(text) {
    const s = String(text || "");
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(s);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement("textarea");
      ta.value = s;
      ta.style.cssText = "position:fixed;left:-9999px;top:-9999px;";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch (_) {
      return false;
    }
  }

  function toMs(ts) {
    const n = Number(ts);
    if (!isFinite(n) || n <= 0) return 0;
    return n < 1e12 ? n * 1000 : n;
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

  function clockText(ts) {
    const d = new Date(ts || Date.now());
    return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, "0")).join(":");
  }

  function fmtSecs(ms) {
    const n = Number(ms);
    if (!isFinite(n) || n < 0) return "";
    return (n / 1000).toFixed(1) + "s";
  }

  function curMainSid() {
    try {
      if (typeof session === "string" && session) return session;
    } catch (_) {}
    return "";
  }

  function isCustomPreset(p) {
    return !!p && (!p.bin || p.id === "acp-custom" || p.id === "plain-custom");
  }

  function modeProto(mode) {
    return MODE_PROTO[mode] || (mode ? String(mode) : "—");
  }

  function sessionProto(s) {
    const p = findPreset(s.preset_id);
    if (p && p.proto && p.mode === s.mode) return p.proto;
    return modeProto(s.mode);
  }

  function findPreset(id) {
    return state.presets.find((p) => p && p.id === id) || null;
  }

  function presetName(id) {
    const p = findPreset(id);
    return p ? p.name : (id || "外部 CLI");
  }

  // 外部 Agent 厂家 Logo：Claude Code / Codex / Gemini CLI / OpenCode / Qwen Code 专属标，
  // 其余预设回退统一 platformIconKey 或首字母方块。
  function presetLogoHtml(pid, cls) {
    const map = { claude: "claudecode", codex: "codex", gemini: "gemini", opencode: "opencode", qwen: "qwen" };
    const key = map[String(pid || "").toLowerCase()] || (window.RSI_PLATFORM_ICON_KEY ? window.RSI_PLATFORM_ICON_KEY(pid) : "");
    const svg = (key && window.RSI_ICON_SVG) ? window.RSI_ICON_SVG(key, cls || "vico excli-logo") : "";
    if (svg) return svg;
    const ch = String(presetName(pid) || pid || "A").trim().slice(0, 1).toUpperCase();
    return '<span class="' + (cls || "vico excli-logo") + ' mico-mono excli-logo-mono">' + esc(ch) + "</span>";
  }

  function toolKey(ev) {
    if (ev && ev.id != null && String(ev.id) !== "") return String(ev.id);
    return String((ev && ev.round) || 1) + "|" + String((ev && ev.name) || "");
  }

  function isAuthErrorText(msg) {
    return /auth|unauthorized|\b401\b|\blogin\b|登录|认证/i.test(String(msg || ""));
  }

  function statusInfo(s) {
    if (!s) return { label: "未知", dot: "", badge: "" };
    if (s.running || state.inFlight[s.session_id]) {
      return { label: "执行中", dot: "run", badge: "run" };
    }
    switch (String(s.status || "idle")) {
      case "ok": return { label: "上轮完成", dot: "ok", badge: "ok" };
      case "error": return { label: "出错", dot: "err", badge: "err" };
      case "cancelled": return { label: "已取消", dot: "warn", badge: "warn" };
      case "unknown": return { label: "超时未知", dot: "warn", badge: "warn" };
      default: return { label: "空闲", dot: "", badge: "" };
    }
  }

  function isBusy(sid) {
    if (!sid) return false;
    if (state.inFlight[sid]) return true;
    const s = state.sessions.find((x) => x && x.session_id === sid);
    return !!(s && s.running);
  }

  function richTextHtml(text) {
    const raw = String(text == null ? "" : text);
    if (!raw) return "";
    const parts = raw.split(/```[^\n`]*\n?/);
    let out = "";
    for (let i = 0; i < parts.length; i++) {
      if (i % 2 === 1) out += '<pre><code>' + esc(parts[i].replace(/\n$/, "")) + "</code></pre>";
      else if (parts[i]) out += esc(parts[i]);
    }
    return out || esc(raw);
  }

  function fmtListText(v) {
    if (Array.isArray(v)) {
      const simple = v.every((x) => typeof x === "string" && x && !/\s/.test(x));
      if (simple) return v.join(" ");
      try { return JSON.stringify(v); } catch (_) { return ""; }
    }
    return v == null ? "" : String(v);
  }

  function serializeEnv(v) {
    if (v && typeof v === "object" && !Array.isArray(v)) {
      const keys = Object.keys(v);
      const multiline = keys.some((k) => /\n/.test(String(v[k])));
      if (multiline) {
        try { return JSON.stringify(v, null, 2); } catch (_) { return ""; }
      }
      return keys.map((k) => k + "=" + String(v[k] == null ? "" : v[k])).join("\n");
    }
    return v == null ? "" : String(v);
  }

  function parseList(raw) {
    if (Array.isArray(raw)) {
      return { ok: true, value: raw.map((x) => (typeof x === "string" ? x : JSON.stringify(x))) };
    }
    const s = String(raw == null ? "" : raw).trim();
    if (!s) return { ok: true, value: [] };
    if (s.charAt(0) === "[") {
      try {
        const arr = JSON.parse(s);
        if (!Array.isArray(arr)) return { ok: false, error: "参数 JSON 必须是数组" };
        return { ok: true, value: arr.map((x) => (typeof x === "string" ? x : JSON.stringify(x))) };
      } catch (e) {
        return { ok: false, error: "参数 JSON 数组解析失败：" + (e && e.message ? e.message : e) };
      }
    }
    return { ok: true, value: s.split(/\s+/).filter(Boolean) };
  }

  function parseEnv(raw) {
    if (raw && typeof raw === "object" && !Array.isArray(raw)) {
      const out = {};
      Object.keys(raw).forEach((k) => {
        if (raw[k] != null) out[k] = typeof raw[k] === "string" ? raw[k] : String(raw[k]);
      });
      return { ok: true, value: out };
    }
    const s = String(raw == null ? "" : raw).trim();
    if (!s) return { ok: true, value: {} };
    if (s.charAt(0) === "{") {
      try {
        const obj = JSON.parse(s);
        if (!obj || typeof obj !== "object" || Array.isArray(obj)) return { ok: false, error: "env JSON 必须是对象" };
        return parseEnv(obj);
      } catch (e) {
        return { ok: false, error: "env JSON 解析失败：" + (e && e.message ? e.message : e) };
      }
    }
    const out = {};
    const lines = String(raw || "").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line || line.charAt(0) === "#") continue;
      const idx = line.indexOf("=");
      if (idx <= 0) {
        return { ok: false, error: "第 " + (i + 1) + " 行环境变量格式应为 KEY=VALUE：" + lines[i].slice(0, 40) };
      }
      const key = line.slice(0, idx).trim();
      if (!key) return { ok: false, error: "第 " + (i + 1) + " 行环境变量名为空" };
      out[key] = line.slice(idx + 1);
    }
    return { ok: true, value: out };
  }

  function clampTimeout(v) {
    const n = parseInt(v, 10);
    if (!isFinite(n)) return 900;
    return Math.min(86400, Math.max(5, n));
  }

  const state = {
    open: false,
    openSeq: 0,
    presets: [],
    workspace: "",
    presetsLoading: false,
    presetsLive: false,
    detecting: false,
    sessions: [],
    sessionsLoaded: false,
    sessionsLoading: false,
    lastSyncAt: 0,
    query: "",
    view: "empty", // "create" | "session" | "empty"
    selectedId: "",
    detailKey: "",
    showConfig: false,
    createForm: null,
    editForm: null,
    editSid: "",
    creating: false,
    savingConfig: false,
    pickingCwd: false,
    createErr: "",
    editErr: "",
    error: "",
    notice: "",
    trace: [],
    traceSid: "",
    traceSig: "",
    alertsSig: "",
    apprSig: "",
    approvals: [],
    approvalsLoading: false,
    openTools: {},
    inFlight: {}, // sid -> { startedAt, text }
    drafts: {}, // sid -> 输入草稿
    chatErrors: {}, // sid -> { code, message, turnStatus }
    confirm: null, // { sid, archiveTrace, busy }
    pollBusy: false,
    timers: { poll: null, timeouts: new Set() },
  };

  let rootEl = null;
  let listEl = null;
  let detailEl = null;
  let errBannerEl = null;
  let noticeBannerEl = null;
  let confirmEl = null;
  let searchEl = null;

  function later(fn, ms) {
    const id = setTimeout(() => {
      state.timers.timeouts.delete(id);
      fn();
    }, ms);
    state.timers.timeouts.add(id);
    return id;
  }

  function clearPanelTimers() {
    if (state.timers.poll) {
      clearInterval(state.timers.poll);
      state.timers.poll = null;
    }
    state.timers.timeouts.forEach((id) => clearTimeout(id));
    state.timers.timeouts.clear();
  }

  function setError(msg) {
    state.error = msg ? String(msg) : "";
    if (state.error) state.notice = "";
    renderBanners();
  }

  function setNotice(msg) {
    state.notice = msg ? String(msg) : "";
    if (state.notice) state.error = "";
    renderBanners();
  }

  function renderBanners() {
    if (!rootEl) return;
    if (state.error) {
      errBannerEl.textContent = state.error;
      errBannerEl.hidden = false;
    } else {
      errBannerEl.hidden = true;
    }
    if (state.notice) {
      noticeBannerEl.textContent = state.notice;
      noticeBannerEl.hidden = false;
    } else {
      noticeBannerEl.hidden = true;
    }
  }

  function ensureRoot() {
    if (rootEl && document.body.contains(rootEl)) return;
    rootEl = document.createElement("div");
    rootEl.className = "excli-root";
    rootEl.hidden = true;
    rootEl.innerHTML =
      '<div class="excli-backdrop"></div>' +
      '<div class="excli-dialog" role="dialog" aria-modal="true" aria-label="外部 IDE 与 CLI 工作台">' +
        '<div class="excli-head">' +
          '<div style="min-width:0">' +
            '<div class="excli-title">' + ICON_SVG + '<span>外部 IDE / CLI</span></div>' +
            '<div class="excli-sub" data-role="sub">Claude Code · Codex · Gemini · OpenCode · Qwen · ACP / 自定义命令</div>' +
          '</div>' +
          '<div class="excli-hacts">' +
            '<button type="button" class="excli-btn" data-act="detect" title="重新探测 PATH 中的 CLI（忽略 30 秒缓存）">检测 CLI</button>' +
            '<button type="button" class="excli-btn" data-act="refresh" title="刷新会话列表与当前流水">刷新</button>' +
            '<button type="button" class="excli-x" data-act="close" title="关闭 (Esc)" aria-label="关闭">×</button>' +
          '</div>' +
        '</div>' +
        '<div class="excli-banner err" data-role="banner-err" hidden></div>' +
        '<div class="excli-banner note" data-role="banner-note" hidden></div>' +
        '<div class="excli-body">' +
          '<aside class="excli-side">' +
            '<div class="excli-side-top">' +
              '<button type="button" class="excli-btn primary" data-act="new" style="width:100%;height:32px">+ 新建外部会话</button>' +
              '<input type="search" class="excli-search" data-role="search" placeholder="搜索标题 / 目录 / 模型 / ID" />' +
              '<div class="excli-side-row"><span data-role="side-count">外部会话</span><span data-role="cli-avail"></span></div>' +
            '</div>' +
            '<div class="excli-slist" data-role="session-list"></div>' +
            '<div class="excli-side-foot">' +
              '<span data-role="sync-time">尚未同步</span>' +
              '<span>轮询自动刷新</span>' +
            '</div>' +
          '</aside>' +
          '<section class="excli-detail" data-role="detail"></section>' +
        '</div>' +
        '<div class="excli-confirm" data-role="confirm" hidden></div>' +
      '</div>';

    document.body.appendChild(rootEl);
    listEl = rootEl.querySelector('[data-role="session-list"]');
    detailEl = rootEl.querySelector('[data-role="detail"]');
    errBannerEl = rootEl.querySelector('[data-role="banner-err"]');
    noticeBannerEl = rootEl.querySelector('[data-role="banner-note"]');
    confirmEl = rootEl.querySelector('[data-role="confirm"]');
    searchEl = rootEl.querySelector('[data-role="search"]');

    rootEl.addEventListener("click", onClick);
    rootEl.addEventListener("change", onChange);
    rootEl.addEventListener("input", onInput);
    rootEl.addEventListener("submit", onSubmit);
    rootEl.addEventListener("keydown", onRootKeydown);
    document.addEventListener("keydown", onGlobalKeydown, true);
  }

  const FALLBACK_PRESETS = [
    { id: "claude", name: "Claude Code", mode: "claude", bin: "claude", default_args: [], proto: "stream-json", description: "Claude Code headless stream-json", install_hint: "npm i -g @anthropic-ai/claude-code", available: false, permission_modes: ["default", "acceptEdits", "plan", "bypassPermissions"] },
    { id: "codex", name: "Codex CLI", mode: "codex", bin: "codex", default_args: [], proto: "exec --json", description: "OpenAI Codex CLI exec --json", install_hint: "npm i -g @openai/codex", available: false, permission_modes: [] },
    { id: "gemini", name: "Gemini CLI", mode: "acp", bin: "gemini", default_args: ["--acp"], proto: "ACP", description: "Gemini CLI ACP", install_hint: "npm i -g @google/gemini-cli", available: false, permission_modes: [] },
    { id: "opencode", name: "OpenCode", mode: "acp", bin: "opencode", default_args: ["acp"], proto: "ACP", description: "OpenCode ACP", install_hint: "npm i -g opencode-ai", available: false, permission_modes: [] },
    { id: "qwen", name: "Qwen Code", mode: "acp", bin: "qwen", default_args: ["--acp"], proto: "ACP", description: "Qwen Code ACP", install_hint: "npm i -g @qwen-code/qwen-code", available: false, permission_modes: [] },
    { id: "acp-custom", name: "自定义 ACP", mode: "acp", bin: "", default_args: [], proto: "ACP", description: "自定义 ACP CLI", install_hint: "填写本机 ACP CLI 路径", available: false, permission_modes: [] },
    { id: "plain-custom", name: "自定义命令包装", mode: "plain", bin: "", default_args: [], proto: "自定义", description: "包装任意一次性命令", install_hint: "填写任意可执行命令路径或脚本", available: false, permission_modes: [] },
  ];

  function ensurePresetList() {
    if (!Array.isArray(state.presets) || !state.presets.length) state.presets = FALLBACK_PRESETS.slice();
  }

  function defaultPresetId() {
    const preferred = ["claude", "codex", "gemini", "opencode"];
    for (const id of preferred) if (findPreset(id)) return id;
    return state.presets[0] ? state.presets[0].id : "claude";
  }

  function defaultForm(presetId) {
    ensurePresetList();
    const p = findPreset(presetId) || findPreset(defaultPresetId()) || FALLBACK_PRESETS[0];
    return {
      preset_id: p.id,
      mode: MODES.indexOf(p.mode) >= 0 ? p.mode : "acp",
      bin: p.bin || "",
      args: fmtListText(p.default_args || []),
      extra_args: "",
      model: "",
      permission_mode: p.permission_modes && p.permission_modes.length ? p.permission_modes[0] : "default",
      auth_method_id: "",
      cwd: "",
      title: "",
      env: "",
      stdin_prompt: false,
      timeout_secs: 900,
    };
  }

  function formFromRecord(rec) {
    return {
      preset_id: rec.preset_id || "",
      mode: rec.mode || "claude",
      bin: rec.bin || "",
      args: fmtListText(rec.args || []),
      extra_args: fmtListText(rec.extra_args || []),
      model: rec.model || "",
      permission_mode: rec.permission_mode || "default",
      auth_method_id: rec.auth_method_id || "",
      cwd: rec.cwd || "",
      title: rec.title || "",
      env: serializeEnv(rec.env || {}),
      stdin_prompt: !!rec.stdin_prompt,
      timeout_secs: rec.timeout_secs || 900,
    };
  }

  function collectFormValues(formEl, base) {
    const f = Object.assign({}, base || {});
    if (!formEl) return f;
    formEl.querySelectorAll("[data-f]").forEach((el) => {
      const k = el.getAttribute("data-f");
      if (!k) return;
      f[k] = el.type === "checkbox" ? !!el.checked : el.value;
    });
    return f;
  }

  function setFormError(scope, msg) {
    if (scope === "edit") state.editErr = msg || "";
    else state.createErr = msg || "";
    if (!rootEl) return;
    rootEl.querySelectorAll('[data-role="form-err"]').forEach((el) => {
      if (el.getAttribute("data-scope") !== scope) return;
      const m = scope === "edit" ? state.editErr : state.createErr;
      el.textContent = m || "";
      el.hidden = !m;
    });
  }

  function presetAvailabilityHtml(f) {
    const p = findPreset(f.preset_id);
    if (!p) return '<div class="excli-notebox">未找到预设信息（后端返回 preset_id=' + esc(f.preset_id) + "）</div>";
    const parts = ['<div class="excli-hint" style="margin-bottom:6px">' + esc(p.description || "") + "</div>"];
    const binVal = String(f.bin || "").trim();
    const customPath = binVal && binVal !== (p.bin || "");

    if (isCustomPreset(p)) {
      parts.push(
        '<div class="excli-warnbox" style="margin-top:0">' +
          "<div>自定义模式：填写 PATH 中的命令名或可执行文件绝对路径。</div>" +
          '<div class="excli-hint">后端允许自定义预设先创建后安装；若运行时报启动失败，可在此修改 bin / args 后保存。</div>' +
          (p.install_hint ? '<div class="excli-hint">提示：' + esc(p.install_hint) + "</div>" : "") +
        "</div>"
      );
      return parts.join("");
    }

    if (p.available) {
      parts.push(
        '<div class="excli-notebox" style="margin-top:0">' +
          '<span style="color:var(--ok,#3d8a5f);font-weight:600">已检测到默认命令</span> · <code>' + esc(p.bin_path || p.bin) + "</code>" +
          (customPath ? '<div class="excli-hint">当前表单将使用自定义 bin：<code>' + esc(binVal) + "</code></div>" : "") +
        "</div>"
      );
      return parts.join("");
    }

    if (customPath) {
      parts.push(
        '<div class="excli-warnbox" style="margin-top:0">' +
          "<div><b>默认命令未在 PATH 检测到，当前使用自定义路径</b></div>" +
          '<div>默认 <code>' + esc(p.bin) + "</code> 不可用；已填写 <code>" + esc(binVal) + "</code>。内置预设创建时后端会实际探测该路径，不存在则拒绝创建。</div>" +
          '<div class="excli-hint">安装参考：<code>' + esc(p.install_hint || "") + "</code></div>" +
        "</div>"
      );
    } else {
      const install = p.install_hint || "";
      parts.push(
        '<div class="excli-warnbox" style="margin-top:0">' +
          "<div><b>未在 PATH 检测到 " + esc(p.name) + " CLI（<code>" + esc(p.bin) + "</code>）</b></div>" +
          (install ? '<div>安装参考：<code>' + esc(install) + '</code> <button type="button" class="excli-btn link sm" data-act="copy-text" data-copy="' + esc(install) + '">复制安装命令</button></div>' : "") +
          '<div class="excli-hint">可在上方「可执行文件」中直接填写已安装 CLI 的绝对路径，然后重新检测或创建。</div>' +
          '<div class="excli-box-actions"><button type="button" class="excli-btn sm" data-act="detect">重新检测 PATH</button></div>' +
        "</div>"
      );
    }
    return parts.join("");
  }

  function modeOptionsHtml(cur) {
    return MODES.map((m) => '<option value="' + m + '"' + (cur === m ? " selected" : "") + ">" + esc(MODE_LABELS[m]) + "</option>").join("");
  }

  function permOptionsHtml(cur, p) {
    const allowed = p && Array.isArray(p.permission_modes) && p.permission_modes.length
      ? p.permission_modes
      : CLAUDE_PERMS.map((x) => x.id);
    return allowed.map((id) => {
      const hit = CLAUDE_PERMS.find((x) => x.id === id);
      return '<option value="' + esc(id) + '"' + (cur === id ? " selected" : "") + ">" + esc(hit ? hit.label : id) + "</option>";
    }).join("");
  }

  function renderFormInner(scope, f) {
    const p = findPreset(f.preset_id);
    const isCreate = scope === "create";
    const mode = MODES.indexOf(f.mode) >= 0 ? f.mode : (p ? p.mode : "claude");
    const busy = isCreate ? state.creating : state.savingConfig;
    const errMsgText = isCreate ? state.createErr : state.editErr;
    const canCancelCreate = state.sessions.length > 0 || !!state.selectedId;

    let presetBlock = "";
    if (isCreate) {
      const cards = state.presets.map((item) => {
        const custom = isCustomPreset(item);
        const sel = item.id === f.preset_id;
        const tag = custom ? "自定义" : (item.available ? "已就绪" : "未检测");
        return (
          '<button type="button" class="excli-pcard' + (sel ? " sel" : "") + '" data-act="pick-preset" data-preset-id="' + esc(item.id) + '">' +
            '<div class="excli-pc-top"><span class="excli-pc-name">' + presetLogoHtml(item.id) + '<span>' + esc(item.name) + '</span></span><span style="font-size:10px;font-weight:400;color:var(--muted,#6e6a61)">' + tag + '</span></div>' +
            '<div class="excli-pc-proto">' + esc(item.proto || modeProto(item.mode)) + ' · ' + esc(item.mode) + '</div>' +
          "</button>"
        );
      }).join("");
      presetBlock =
        '<div class="excli-sec-title"><span>选择预设</span><span class="excli-hint" style="font-weight:400">' +
          (state.presetsLive ? "来自 /api/external/presets 实时探测" : "实时探测接口未就绪，暂显示内置预设参考") +
          '</span></div><div class="excli-presets">' + cards + "</div>";
    } else {
      presetBlock =
        '<div class="excli-notebox" style="margin-top:0"><span class="excli-pc-name" style="display:inline-flex;vertical-align:middle;margin-right:4px">' + presetLogoHtml(f.preset_id) + '</span>预设：<b>' + esc(p ? p.name : f.preset_id || "—") + "</b>（<code>" + esc(f.preset_id) + "</code>） · 协议模式固定为 <code>" + esc(mode) + "</code>。预设与模式创建后不可修改。</div>";
    }

    let html =
      '<form data-excli-form="' + scope + '" autocomplete="off">' +
        '<input type="hidden" data-f="preset_id" value="' + esc(f.preset_id) + '" />' +
        presetBlock +
        '<div class="excli-sec-title"><span>运行配置</span><span class="excli-hint" style="font-weight:400">存于 rsi-agent 会话注册表</span></div>' +
        '<div class="excli-fgrid">' +
          '<div class="excli-field"><label>会话标题</label><input type="text" data-f="title" maxlength="80" value="' + esc(f.title) + '" placeholder="' + esc(p ? p.name + " 会话（可留空自动命名）" : "会话标题") + '" /></div>' +
          '<div class="excli-field"><label>协议 / 执行模式' + (isCreate ? "" : "（创建后不可修改）") + '</label><select data-f="mode"' + (isCreate ? "" : " disabled") + ">" + modeOptionsHtml(mode) + "</select></div>" +
          '<div class="excli-field full"><label>可执行文件 bin *（命令名或绝对路径）</label><div class="excli-igroup">' +
            '<input type="text" class="mono" data-f="bin" value="' + esc(f.bin) + '" placeholder="' + esc(p && p.bin ? p.bin + " 或绝对路径" : "例如 D:/tools/my-cli.exe 或命令名") + '" required />' +
            (isCreate && p && p.bin_path ? '<button type="button" class="excli-btn sm" data-act="use-bin-path" data-bin-path="' + esc(p.bin_path) + '" title="' + esc(p.bin_path) + '">用检测路径</button>' : "") +
          "</div></div>" +
          '<div class="excli-field full" data-role="bin-hint">' + presetAvailabilityHtml(Object.assign({}, f, { mode })) + "</div>" +
          '<div class="excli-field full"><label>工作目录 cwd（留空使用默认工作区；须已存在）</label><div class="excli-igroup">' +
            '<input type="text" class="mono" data-f="cwd" value="' + esc(f.cwd) + '" placeholder="' + esc(state.workspace || "默认工作区绝对路径") + '" />' +
            '<button type="button" class="excli-btn sm" data-act="pick-cwd"' + (state.pickingCwd ? " disabled" : "") + ">" + (state.pickingCwd ? "选择中…" : "浏览…") + "</button>" +
          "</div></div>";

    if (mode !== "plain") {
      const modelHint = mode === "claude" ? "传给 claude --model；留空使用 CLI 默认模型" : (mode === "codex" ? "传给 codex -m；留空使用 CLI 默认模型" : "后端会记录该字段；当前 ACP 运行器不将其传给 CLI，ACP 模型请在 CLI 自身配置");
      html += '<div class="excli-field"><label>模型 model</label><input type="text" class="mono" data-f="model" value="' + esc(f.model) + '" placeholder="留空使用默认模型" /><span class="excli-hint">' + esc(modelHint) + "</span></div>";
    }

    if (mode === "claude") {
      html += '<div class="excli-field"><label>权限模式 permission_mode</label><select data-f="permission_mode">' + permOptionsHtml(f.permission_mode || "default", p) + "</select></div>";
    }

    if (mode !== "claude" && mode !== "plain") {
      html += '<div class="excli-field full"><span class="excli-lbl">参数说明</span><span class="excli-hint">Claude / Codex 原生模式由后端拼装固定参数；下方 extra_args 会在每轮命令末尾追加。改 bin / args / cwd 会自动断开旧 ACP 连接以便下轮重连。</span></div>';
    }

    const argsHint = mode === "acp"
      ? "ACP 启动参数（如 --acp 或 acp）；留空且数组为空时后端回退预设 default_args"
      : (mode === "plain" ? "自定义命令的基础启动参数" : "原生模式固定参数由后端拼装；如需额外参数请写在下方 extra_args");
    html +=
      '<div class="excli-field"><label>启动参数 args</label><input type="text" class="mono" data-f="args" value="' + esc(fmtListText(f.args)) + '" placeholder=\'["--acp"] 或空格分隔\' /><span class="excli-hint">' + esc(argsHint) + "</span></div>" +
      '<div class="excli-field"><label>额外追加参数 extra_args</label><input type="text" class="mono" data-f="extra_args" value="' + esc(fmtListText(f.extra_args)) + '" placeholder="空格分隔，或 JSON 数组（含空格参数用 JSON）" /><span class="excli-hint">空格分隔；参数本身含空格时请用 JSON 字符串数组</span></div>';

    if (mode === "acp") {
      html += '<div class="excli-field full"><label>ACP 认证方法 auth_method_id（可选）</label><input type="text" class="mono" data-f="auth_method_id" value="' + esc(f.auth_method_id) + '" placeholder="CLI 返回的 authMethods[].id（仅在需要认证时触发 session/authenticate）" />' +
        '<span class="excli-hint">若遇未登录 / 认证失败：优先在本机终端直接运行该 CLI 完成交互登录，或在下方 env 配置 API Key；也可填写 ACP 认证方法 ID。</span></div>';
    }

    if (mode === "plain") {
      html += '<div class="excli-field full"><label class="excli-check"><input type="checkbox" data-f="stdin_prompt"' + (f.stdin_prompt ? " checked" : "") + " />将消息写入 stdin（勾选后不追加为命令行最后一个参数；stdout 作为回答）</label></div>";
    }

    html +=
      '<div class="excli-field full"><label>环境变量 env（每行 KEY=VALUE，或 JSON 对象）</label><textarea class="mono" data-f="env" rows="2" placeholder="OPENAI_API_KEY=...\nMY_FLAG=1">' + esc(f.env) + "</textarea></div>" +
      '<div class="excli-field"><label>单轮超时 timeout_secs（5–86400 秒）</label><input type="number" data-f="timeout_secs" min="5" max="86400" step="1" value="' + esc(f.timeout_secs) + '" /><span class="excli-hint">默认 900 秒；超时后后端终止子进程并标记 unknown / needs_resume，不自动重发</span></div>' +
      '<div class="excli-field" style="justify-content:flex-end"><span class="excli-hint">工具权限请求进入统一审批中心（本面板内也会显示待审批按钮）。Claude/Codex 多轮通过 CLI session id 自动 resume。</span></div>' +
        "</div>" +
        '<div class="excli-errbox" data-role="form-err" data-scope="' + scope + '"' + (errMsgText ? "" : " hidden") + ">" + esc(errMsgText) + "</div>" +
        '<div class="excli-form-foot">' +
          '<span class="excli-hint">' + (isCreate ? "创建后可在本面板直接对话，也可一键切到主聊天窗口继续" : "保存后立即写入注册表；新配置从下一条消息开始生效") + "</span>" +
          (isCreate
            ? (canCancelCreate ? '<button type="button" class="excli-btn" data-act="cancel-create">取消</button>' : '<button type="button" class="excli-btn" data-act="close">关闭</button>')
            : '<button type="button" class="excli-btn" data-act="toggle-config">收起</button>') +
          '<button type="submit" class="excli-btn primary"' + (busy ? " disabled" : "") + ">" +
            (isCreate ? (busy ? "创建中…" : "创建会话") : (busy ? "保存中…" : "保存配置")) +
          "</button>" +
        "</div>" +
      "</form>";
    return html;
  }

  function refreshFormDom(scope) {
    if (!rootEl || !state.open) return;
    if (scope === "create" && state.view === "create") {
      const slot = detailEl.querySelector('[data-role="form-slot"]');
      if (slot && state.createForm) slot.innerHTML = renderFormInner("create", state.createForm);
    } else if (scope === "edit" && state.view === "session" && state.showConfig && state.editForm) {
      const box = detailEl.querySelector('[data-role="config-body"]');
      if (box) box.innerHTML = renderFormInner("edit", state.editForm);
    }
  }

  function buildCreatePayload(f) {
    const presetId = String(f.preset_id || "").trim();
    if (!presetId || !findPreset(presetId)) return { ok: false, error: "请选择有效的预设 preset_id" };
    const mode = String(f.mode || "").trim();
    if (MODES.indexOf(mode) < 0) return { ok: false, error: "非法的执行模式 mode=" + mode };
    const bin = String(f.bin || "").trim();
    if (!bin) return { ok: false, error: "请填写可执行文件 bin（PATH 命令名或绝对路径）" };
    const args = parseList(f.args);
    if (!args.ok) return { ok: false, error: "启动参数 args：" + args.error };
    const extra = parseList(f.extra_args);
    if (!extra.ok) return { ok: false, error: "额外参数 extra_args：" + extra.error };
    const env = parseEnv(f.env);
    if (!env.ok) return { ok: false, error: env.error };

    const body = {
      preset_id: presetId,
      mode,
      bin,
      args: args.value,
      extra_args: extra.value,
      env: env.value,
      model: String(f.model || "").trim(),
      auth_method_id: String(f.auth_method_id || "").trim(),
      stdin_prompt: mode === "plain" ? !!f.stdin_prompt : false,
      timeout_secs: clampTimeout(f.timeout_secs),
    };
    const title = String(f.title || "").trim();
    if (title) body.title = title;
    const cwd = String(f.cwd || "").trim();
    if (cwd) body.cwd = cwd;
    if (mode === "claude") {
      const pm = String(f.permission_mode || "default");
      if (["default", "acceptEdits", "plan", "bypassPermissions"].indexOf(pm) < 0) {
        return { ok: false, error: "非法的 permission_mode=" + pm };
      }
      body.permission_mode = pm;
    } else {
      body.permission_mode = "";
    }
    return { ok: true, value: body };
  }

  function buildUpdatePayload(f, rec) {
    const args = parseList(f.args);
    if (!args.ok) return { ok: false, error: "启动参数 args：" + args.error };
    const extra = parseList(f.extra_args);
    if (!extra.ok) return { ok: false, error: "额外参数 extra_args：" + extra.error };
    const env = parseEnv(f.env);
    if (!env.ok) return { ok: false, error: env.error };

    const body = {
      session_id: rec.session_id,
      model: String(f.model || "").trim(),
      auth_method_id: String(f.auth_method_id || "").trim(),
      args: args.value,
      extra_args: extra.value,
      env: env.value,
      stdin_prompt: !!f.stdin_prompt,
      timeout_secs: clampTimeout(f.timeout_secs),
    };
    const title = String(f.title || "").trim();
    if (title) body.title = title;
    const bin = String(f.bin || "").trim();
    if (bin) body.bin = bin;
    const cwd = String(f.cwd || "").trim();
    if (cwd) body.cwd = cwd;
    if (rec.mode === "claude") body.permission_mode = String(f.permission_mode || "default");
    return { ok: true, value: body };
  }

  async function loadStatus() {
    const r = await api("GET", "/api/external/status");
    if (r.ok && r.data.ok !== false) {
      if (Array.isArray(r.data.presets) && r.data.presets.length) state.presets = r.data.presets;
      state.presetsLive = true;
      ensurePresetList();
      if (typeof r.data.workspace === "string") state.workspace = r.data.workspace;
      const sub = rootEl && rootEl.querySelector('[data-role="sub"]');
      if (sub) sub.textContent = "工作区：" + (state.workspace || "默认") + " · 原生 stream-json / exec --json 与 ACP / 自定义命令";
      updateSideSummary();
      return true;
    }
    ensurePresetList();
    updateSideSummary();
    setError("外部会话接口未就绪：" + errMsg(r.data, r.status));
    return false;
  }

  function updateDetectBtn() {
    if (!rootEl) return;
    const btn = rootEl.querySelector('[data-act="detect"]');
    if (btn) {
      btn.disabled = state.detecting;
      btn.textContent = state.detecting ? "检测中…" : "检测 CLI";
    }
  }

  async function detectPresets() {
    if (state.detecting) return;
    state.detecting = true;
    updateDetectBtn();
    try {
      const r = await api("GET", "/api/external/presets?refresh=1", undefined, { timeoutMs: 30000 });
      if (r.ok && Array.isArray(r.data.presets)) {
        state.presets = r.data.presets;
        state.presetsLive = true;
        const builtins = state.presets.filter((p) => p && !isCustomPreset(p));
        const ready = builtins.filter((p) => p.available).length;
        updateSideSummary();
        if (state.view === "create" && detailEl) {
          const curForm = detailEl.querySelector('form[data-excli-form="create"]');
          if (curForm) state.createForm = collectFormValues(curForm, state.createForm);
        }
        refreshFormDom("create");
        setNotice("CLI 检测完成：内置预设已就绪 " + ready + " / " + builtins.length);
      } else {
        setError(errMsg(r.data, r.status));
      }
    } finally {
      state.detecting = false;
      updateDetectBtn();
    }
  }

  function updateSideSummary() {
    if (!rootEl) return;
    const countEl = rootEl.querySelector('[data-role="side-count"]');
    if (countEl) countEl.textContent = "外部会话（" + state.sessions.length + "）";
    const availEl = rootEl.querySelector('[data-role="cli-avail"]');
    if (availEl) {
      const builtins = state.presets.filter((p) => p && !isCustomPreset(p));
      const ready = builtins.filter((p) => p.available).length;
      availEl.textContent = builtins.length ? "内置 CLI " + ready + "/" + builtins.length + " 就绪" : "";
    }
    const syncEl = rootEl.querySelector('[data-role="sync-time"]');
    if (syncEl && state.lastSyncAt) syncEl.textContent = "同步于 " + clockText(state.lastSyncAt);
  }

  function loadSessions(silent) {
    if (state.sessionsLoading && state.sessionsPromise) return state.sessionsPromise;
    state.sessionsLoading = true;
    const p = (async () => {
      try {
        const r = await api("GET", "/api/external/sessions");
        if (r.ok && r.data.ok !== false) {
          state.sessions = Array.isArray(r.data.sessions) ? r.data.sessions.filter((s) => s && s.session_id) : [];
          state.sessionsLoaded = true;
          state.lastSyncAt = Date.now();
          updateSideSummary();
          renderSessionList();

          if (state.view === "session" && state.selectedId) {
            const found = state.sessions.find((s) => s.session_id === state.selectedId);
            if (!found) {
              const nextId = state.sessions[0] ? state.sessions[0].session_id : "";
              state.selectedId = nextId;
              state.view = nextId ? "session" : "empty";
              state.showConfig = false;
              state.detailKey = "";
              state.trace = [];
              state.traceSid = "";
              state.approvals = [];
              renderSessionList();
              renderDetail();
              if (nextId) {
                loadTrace(nextId, true);
                loadApprovals(nextId);
              }
            } else {
              updateSessionDynamic();
            }
          }
          return true;
        }
        if (!silent) setError(errMsg(r.data, r.status));
        renderSessionList();
        return false;
      } finally {
        state.sessionsLoading = false;
        state.sessionsPromise = null;
      }
    })();
    state.sessionsPromise = p;
    return p;
  }

  async function loadTrace(sid, silent) {
    if (!sid) return;
    state.traceSeq = state.traceSeq || {};
    const seq = (state.traceSeq[sid] || 0) + 1;
    state.traceSeq[sid] = seq;
    const r = await api("GET", "/api/trace?session=" + encodeURIComponent(sid) + "&limit=400");
    if (seq !== state.traceSeq[sid]) return;
    if (r.ok && r.data.ok !== false) {
      if (state.open && state.view === "session" && state.selectedId === sid) {
        state.trace = Array.isArray(r.data.items) ? r.data.items : [];
        state.traceSid = sid;
        renderTrace();
      }
    } else if (!silent && state.open) {
      setError("读取会话流水失败：" + errMsg(r.data, r.status));
    }
  }

  async function loadApprovals(sid) {
    if (!sid) return;
    state.apprSeq = state.apprSeq || {};
    const seq = (state.apprSeq[sid] || 0) + 1;
    state.apprSeq[sid] = seq;
    const r = await api("GET", "/api/approvals?session=" + encodeURIComponent(sid));
    if (seq !== state.apprSeq[sid]) return;
    if (r.ok && r.data.ok !== false) {
      if (state.open && state.view === "session" && state.selectedId === sid) {
        const all = Array.isArray(r.data.items) ? r.data.items : [];
        state.approvals = all.filter((it) => it && (!it.session_id || String(it.session_id) === sid));
        renderApprovalsBox();
      }
    }
  }

  function openCreateView(presetId) {
    ensurePresetList();
    state.view = "create";
    state.selectedId = "";
    state.showConfig = false;
    state.createForm = defaultForm(presetId || defaultPresetId());
    state.createErr = "";
    state.detailKey = "";
    renderDetail();
    renderSessionList();
    const first = detailEl && detailEl.querySelector('[data-f="bin"]');
    if (first) { try { first.focus(); } catch (_) {} }
  }

  function selectSession(sid) {
    if (!sid) return;
    if (state.view === "session" && state.selectedId === sid) {
      updateSessionDynamic();
      return;
    }
    if (state.view === "session" && state.selectedId) {
      const input = rootEl && rootEl.querySelector('[data-role="chat-input"]');
      if (input) state.drafts[state.selectedId] = input.value;
    }
    state.selectedId = sid;
    state.view = "session";
    state.showConfig = false;
    state.detailKey = "";
    state.trace = [];
    state.traceSid = "";
    state.traceSig = "";
    state.alertsSig = "";
    state.apprSig = "";
    state.approvals = [];
    renderSessionList();
    renderDetail();
    loadTrace(sid, true);
    loadApprovals(sid);
  }

  async function pickCwd(formEl) {
    if (state.pickingCwd) return;
    state.pickingCwd = true;
    if (formEl) refreshButtonsInForm(formEl);
    try {
      const r = await api("POST", "/api/pick-folder", {}, { timeoutMs: 0 });
      if (r.ok && r.data.path) {
        const scope = formEl ? formEl.getAttribute("data-excli-form") : "create";
        const cur = formEl ? collectFormValues(formEl, scope === "edit" ? state.editForm : state.createForm) : null;
        if (cur) {
          cur.cwd = r.data.path;
          if (scope === "edit") state.editForm = cur; else state.createForm = cur;
        }
        if (formEl) {
          const inp = formEl.querySelector('[data-f="cwd"]');
          if (inp) inp.value = r.data.path;
        }
      } else {
        const m = errMsg(r.data, r.status);
        if (m.indexOf("未选择") === -1 && m.indexOf("取消") === -1) toast(m, true);
      }
    } finally {
      state.pickingCwd = false;
      if (formEl) refreshButtonsInForm(formEl);
    }
  }

  function refreshButtonsInForm(formEl) {
    if (!formEl) return;
    const btn = formEl.querySelector('[data-act="pick-cwd"]');
    if (btn) {
      btn.disabled = state.pickingCwd;
      btn.textContent = state.pickingCwd ? "选择中…" : "浏览…";
    }
  }

  async function submitCreate(formEl) {
    if (state.creating) return;
    state.createForm = collectFormValues(formEl, state.createForm);
    setFormError("create", "");
    const built = buildCreatePayload(state.createForm);
    if (!built.ok) {
      setFormError("create", built.error);
      return;
    }
    state.creating = true;
    refreshFormDom("create");
    try {
      const r = await api("POST", "/api/external/session/new", built.value, { timeoutMs: 45000 });
      if (r.ok && r.data.ok !== false && r.data.session_id) {
        const sid = String(r.data.session_id);
        state.createErr = "";
        state.selectedId = sid;
        state.view = "session";
        state.showConfig = false;
        state.detailKey = "";
        state.trace = [];
        state.traceSid = "";
        state.traceSig = "";
        state.alertsSig = "";
        state.apprSig = "";
        state.approvals = [];
        toast(r.data.background_prompt ? "已创建会话，首条指令正在后台执行" : "已创建外部会话");
        renderDetail();
        renderSessionList();
        loadSessions(true).then(() => loadTrace(sid, true));
      } else {
        const m = errMsg(r.data, r.status);
        setFormError("create", m);
      }
    } finally {
      state.creating = false;
      refreshFormDom("create");
    }
  }

  async function submitUpdate(formEl) {
    if (state.savingConfig) return;
    const sid = state.editSid || state.selectedId;
    const rec = state.sessions.find((s) => s.session_id === sid);
    if (!rec) {
      setFormError("edit", "该外部会话已不存在");
      return;
    }
    state.editForm = collectFormValues(formEl, state.editForm);
    setFormError("edit", "");
    const built = buildUpdatePayload(state.editForm, rec);
    if (!built.ok) {
      setFormError("edit", built.error);
      return;
    }
    state.savingConfig = true;
    refreshFormDom("edit");
    try {
      const r = await api("POST", "/api/external/session/update", built.value);
      if (r.ok && r.data.ok !== false && r.data.session) {
        const updated = r.data.session;
        const idx = state.sessions.findIndex((s) => s.session_id === updated.session_id);
        if (idx >= 0) {
          updated.running = !!state.sessions[idx].running;
          state.sessions[idx] = updated;
        } else {
          updated.running = false;
          state.sessions.unshift(updated);
        }
        state.showConfig = false;
        state.editForm = null;
        toast("配置已保存");
        renderSessionList();
        renderDetail();
        loadSessions(true);
      } else {
        setFormError("edit", errMsg(r.data, r.status));
      }
    } finally {
      state.savingConfig = false;
      refreshFormDom("edit");
    }
  }

  function renderSessionList() {
    if (!listEl) return;
    const q = String(state.query || "").trim().toLowerCase();
    const filtered = state.sessions.filter((s) => {
      if (!q) return true;
      return [s.title, s.session_id, s.bin, s.model, s.cwd, s.preset_id].join(" ").toLowerCase().indexOf(q) >= 0;
    });
    const parts = filtered.map((s) => [
      s.session_id, s.title, s.status, s.running, s.model, s.cwd, s.preset_id, s.mode, s.updated_at, s.needs_resume,
      state.inFlight[s.session_id] ? 1 : 0,
    ].join("|"));
    const sig = (state.selectedId || "") + "::" + q + "::" + parts.join("~") + "::loaded=" + (state.sessionsLoaded ? 1 : 0);
    if (listEl._sig === sig) return;
    listEl._sig = sig;

    if (!state.sessionsLoaded) {
      listEl.innerHTML = '<div class="excli-hint" style="padding:16px 8px;text-align:center">正在加载外部会话…</div>';
      return;
    }
    if (!filtered.length) {
      listEl.innerHTML = state.sessions.length === 0
        ? '<div class="excli-hint" style="padding:20px 10px;text-align:center;line-height:1.7">还没有接入外部 CLI 会话。<br/>点击上方「+ 新建外部会话」选择预设接入。</div>'
        : '<div class="excli-hint" style="padding:20px 10px;text-align:center">没有匹配的会话</div>';
      return;
    }

    listEl.innerHTML = filtered.map((s) => {
      const st = statusInfo(s);
      const sel = state.view === "session" && state.selectedId === s.session_id;
      const activeDot = st.dot || "idle";
      const modelTxt = s.mode === "plain" ? "命令包装" : (s.model || "默认模型");
      const cwdTxt = s.cwd || state.workspace || "默认工作区";
      return (
        '<button type="button" class="excli-sitem' + (sel ? " active" : "") + '" data-act="select-session" data-sid="' + esc(s.session_id) + '">' +
          '<div class="excli-si-head">' +
            '<span class="excli-dot ' + esc(activeDot === "idle" ? "" : activeDot) + '" style="' + (activeDot === "idle" ? "background:var(--faint,#99948a)" : "") + '"></span>' +
            '<span class="excli-si-title" title="' + esc(s.title || s.session_id) + '">' + esc(s.title || s.session_id) + "</span>" +
          "</div>" +
          '<div class="excli-badges">' +
            '<span class="excli-badge ' + esc(st.badge) + '">' + esc(st.label) + "</span>" +
            '<span class="excli-badge proto">' + esc(sessionProto(s)) + "</span>" +
            '<span class="excli-badge">' + esc(modelTxt) + "</span>" +
            (s.needs_resume ? '<span class="excli-badge warn" title="上一轮被取消/超时或 ACP 退出，下一轮将尝试恢复会话">需恢复</span>' : "") +
          "</div>" +
          '<div class="excli-si-cwd" title="' + esc(cwdTxt) + '">' + esc(cwdTxt) + "</div>" +
          '<div class="excli-si-foot"><span class="excli-si-preset">' + presetLogoHtml(s.preset_id, "vico excli-logo sm") + '<span>' + esc(presetName(s.preset_id)) + '</span></span><span>' + esc(relTime(s.updated_at)) + "</span></div>" +
        "</button>"
      );
    }).join("");
  }

  function selectedRecord() {
    return state.sessions.find((s) => s.session_id === state.selectedId) || null;
  }

  function renderDetail() {
    if (!detailEl) return;
    let key = "empty";
    if (state.view === "create") key = "create";
    else if (state.view === "session") {
      if (!selectedRecord()) {
        state.view = "empty";
        key = "empty";
      } else {
        key = "s:" + state.selectedId;
      }
    }

    if (state.detailKey !== key) {
      state.detailKey = key;
      if (key === "create") {
        detailEl.innerHTML =
          '<div class="excli-create-wrap">' +
            '<div class="excli-form-head" style="margin-bottom:4px">' +
              "<div><div class=\"excli-form-title\">新建外部 CLI 会话</div>" +
              '<div class="excli-form-sub">选择后端支持的真实预设，配置可执行文件、协议、模型与工作目录</div></div>' +
            "</div>" +
            '<div data-role="form-slot"></div>' +
          "</div>";
        const slot = detailEl.querySelector('[data-role="form-slot"]');
        if (slot && state.createForm) slot.innerHTML = renderFormInner("create", state.createForm);
        return;
      }
      if (key === "session") {
        detailEl.innerHTML =
          '<div class="excli-shead" data-role="shead"></div>' +
          '<div class="excli-config-panel" data-role="config-panel" hidden><div data-role="config-body"></div></div>' +
          '<div class="excli-alerts" data-role="alerts"></div>' +
          '<div class="excli-alerts" data-role="approvals"></div>' +
          '<div class="excli-trace" data-role="trace"></div>' +
          '<div class="excli-composer">' +
            '<div class="excli-cstat"><span data-role="chat-status"></span><span data-role="chat-proto"></span></div>' +
            '<div class="excli-crow">' +
              '<textarea class="excli-cinput" data-role="chat-input" rows="1" placeholder="向外部 CLI 发送消息…（同一会话同时只执行一轮）"></textarea>' +
              '<div class="excli-cbtns">' +
                '<button type="button" class="excli-btn danger" data-act="stop">停止</button>' +
                '<button type="button" class="excli-btn primary" data-act="send">发送</button>' +
              "</div>" +
            "</div>" +
          "</div>";
        const input = detailEl.querySelector('[data-role="chat-input"]');
        if (input) {
          input.value = state.drafts[state.selectedId] || "";
          autoGrow(input);
        }
        renderSessionHeader();
        renderAlertsBox();
        renderApprovalsBox();
        renderTrace();
        updateComposerState();
        return;
      }
      detailEl.innerHTML =
        '<div class="excli-empty">' +
          ICON_SVG +
          "<h3>连接本机外部 CLI，作为独立会话运行</h3>" +
          "<p>支持 Claude Code（stream-json）、Codex CLI（exec --json）、Gemini / OpenCode / Qwen（ACP）以及自定义命令包装。外部事件写入会话 trace，可随时在主聊天窗口继续。</p>" +
          '<div class="excli-empty-actions">' +
            '<button type="button" class="excli-btn primary" data-act="new">+ 新建外部会话</button>' +
            '<button type="button" class="excli-btn" data-act="detect">检测本机 CLI</button>' +
          "</div>" +
        "</div>";
    } else if (key === "session") {
      updateSessionDynamic();
    }
  }

  function renderSessionHeader() {
    if (!detailEl || state.view !== "session") return;
    const rec = selectedRecord();
    const box = detailEl.querySelector('[data-role="shead"]');
    if (!rec || !box) return;
    const st = statusInfo(rec);
    const busy = isBusy(rec.session_id);
    const metaSecond = [];
    if (rec.bin) metaSecond.push('<span>命令 <code>' + esc(rec.bin) + "</code></span>");
    if (rec.timeout_secs) metaSecond.push("<span>超时 <code>" + esc(rec.timeout_secs) + "s</code></span>");
    if (rec.cli_session_id) metaSecond.push('<span>CLI session <code>' + esc(rec.cli_session_id) + "</code></span>");
    if (rec.acp_session_id) metaSecond.push('<span>ACP session <code>' + esc(rec.acp_session_id) + "</code></span>");

    const html =
      '<div class="excli-sh-top">' +
        '<div class="excli-sh-title-wrap">' +
          '<div class="excli-sh-title" title="' + esc(rec.title || rec.session_id) + '">' + esc(rec.title || rec.session_id) + "</div>" +
          '<span class="excli-badge ' + esc(st.badge) + '">' + esc(st.label) + "</span>" +
          (rec.needs_resume ? '<span class="excli-badge warn" title="上轮超时/取消/异常退出，下轮会尝试恢复 CLI 会话">需恢复</span>' : "") +
        "</div>" +
        '<div class="excli-sh-acts">' +
          '<button type="button" class="excli-btn warm sm" data-act="continue-main" data-sid="' + esc(rec.session_id) + '" title="切换主聊天窗口到该外部会话（共享 trace 与多轮上下文）">在主聊天窗口继续</button>' +
          '<button type="button" class="excli-btn sm" data-act="toggle-config">' + (state.showConfig ? "收起配置" : "会话配置") + "</button>" +
          '<button type="button" class="excli-btn sm" data-act="stop" data-sid="' + esc(rec.session_id) + '"' + (busy ? "" : " disabled") + ">停止</button>" +
          '<button type="button" class="excli-btn danger sm" data-act="ask-delete" data-sid="' + esc(rec.session_id) + '">删除</button>' +
        "</div>" +
      "</div>" +
      '<div class="excli-meta">' +
        "<span>预设 <code>" + esc(presetName(rec.preset_id)) + "</code></span>" +
        "<span>协议 <code>" + esc(sessionProto(rec)) + "</code></span>" +
        "<span>模型 <code>" + esc(rec.model || "默认") + "</code></span>" +
        "<span>cwd <code>" + esc(rec.cwd || state.workspace || "默认") + "</code></span>" +
        '<span>ID <code class="excli-sid" data-act="copy-text" data-copy="' + esc(rec.session_id) + '" title="点击复制会话 ID">' + esc(rec.session_id) + "</code></span>" +
      "</div>" +
      (metaSecond.length ? '<div class="excli-meta">' + metaSecond.join("") + "</div>" : "");

    if (box._sig !== html) {
      box._sig = html;
      box.innerHTML = html;
    }
  }

  function toggleConfigPanel(forceOpen) {
    if (state.view !== "session") return;
    const rec = selectedRecord();
    if (!rec) return;
    const wantOpen = typeof forceOpen === "boolean" ? forceOpen : !state.showConfig;
    if (wantOpen) {
      state.editForm = formFromRecord(rec);
      state.editSid = rec.session_id;
      state.editErr = "";
      state.showConfig = true;
      const box = detailEl.querySelector('[data-role="config-body"]');
      if (box) box.innerHTML = renderFormInner("edit", state.editForm);
    } else {
      state.showConfig = false;
    }
    const panel = detailEl.querySelector('[data-role="config-panel"]');
    if (panel) panel.hidden = !state.showConfig;
    renderSessionHeader();
  }

  function updateSessionDynamic() {
    if (state.view !== "session" || !detailEl) return;
    const panel = detailEl.querySelector('[data-role="config-panel"]');
    if (panel) panel.hidden = !state.showConfig;
    renderSessionHeader();
    renderAlertsBox();
    renderApprovalsBox();
    renderTrace();
    updateComposerState();
  }

  function renderAlertsBox() {
    if (!detailEl) return;
    const box = detailEl.querySelector('[data-role="alerts"]');
    if (!box) return;
    if (state.view !== "session") {
      box.innerHTML = "";
      box._sig = "";
      return;
    }
    const rec = selectedRecord();
    if (!rec) return;
    const out = [];
    const openCfgBtn = '<button type="button" class="excli-btn sm" data-act="open-config">修改会话配置</button>';

    if (rec.last_error) {
      const msg = String(rec.last_error);
      if (isAuthErrorText(msg)) {
        out.push(
          '<div class="excli-warnbox">' +
            '<div class="excli-box-title">CLI 未登录或认证失败</div>' +
            "<div>" + esc(msg) + "</div>" +
            '<div class="excli-hint" style="margin-top:5px;color:var(--muted,#6e6a61)">请在本机终端直接运行 <code>' + esc(rec.bin || "") + "</code> 完成交互登录；或在会话配置的 env 中设置 API Key" +
              (rec.mode === "acp" ? " / 配置 ACP auth_method_id" : "") + "。</div>" +
            '<div class="excli-box-actions">' + openCfgBtn +
              '<button type="button" class="excli-btn sm" data-act="copy-text" data-copy="' + esc(rec.bin || "") + '">复制 bin 命令</button></div>' +
          "</div>"
        );
      } else if (rec.status === "unknown" || /\bK504\b|已超时/.test(msg)) {
        out.push(
          '<div class="excli-warnbox">' +
            '<div class="excli-box-title">上一轮超时，外部任务最终状态未知</div>' +
            "<div>" + esc(msg) + "</div>" +
            '<div class="excli-hint" style="margin-top:4px;color:var(--muted,#6e6a61)">后端已终止子进程且不会自动重发 prompt；确认状态后再手动发送下一条指令。</div>' +
          "</div>"
        );
      } else {
        out.push(
          '<div class="excli-errbox">' +
            '<div class="excli-box-title">最近一次执行报错</div>' +
            "<div>" + esc(msg) + "</div>" +
            '<div class="excli-box-actions">' + openCfgBtn + "</div>" +
          "</div>"
        );
      }
    }

    const ce = state.chatErrors[rec.session_id];
    if (ce) {
      const dup = rec.last_error && ce.message && rec.last_error.indexOf(String(ce.message).slice(0, 60)) !== -1;
      if (!dup) {
        if (ce.code === "K499" || ce.turnStatus === "cancelled") {
          out.push('<div class="excli-notebox">上一轮已取消（K499），可以发送新消息继续。</div>');
        } else if (ce.code === "K409") {
          out.push(
            '<div class="excli-warnbox">该外部会话正在执行中（K409），本条消息未写入流水、未重复执行。</div>'
          );
        } else {
          out.push(
            '<div class="excli-errbox">' +
              "<div>" + esc((ce.code && ce.code !== "K500" ? "[" + ce.code + "] " : "") + ce.message) + "</div>" +
              (ce.message ? '<div class="excli-box-actions"><button type="button" class="excli-btn sm" data-act="restore-draft" data-sid="' + esc(rec.session_id) + '">把本条原文放回输入框</button></div>' : "") +
            "</div>"
          );
        }
      }
    }

    const p = findPreset(rec.preset_id);
    if (p && !isCustomPreset(p) && !p.available && rec.bin === p.bin && !rec.last_error) {
      out.push(
        '<div class="excli-warnbox">' +
          "<div>当前默认命令 <code>" + esc(rec.bin) + "</code> 最近探测不在 PATH 中。若已安装在其他位置，请在配置中把 bin 改为绝对路径。</div>" +
          '<div class="excli-box-actions">' + openCfgBtn +
            '<button type="button" class="excli-btn sm" data-act="detect">重新检测</button></div>' +
        "</div>"
      );
    }

    const html = out.join("");
    if (box._sig !== html) {
      box._sig = html;
      box.innerHTML = html;
    }
  }

  function approvalDetailPreview(detail) {
    if (!detail || typeof detail !== "object") return "";
    try {
      const tc = detail.toolCall && typeof detail.toolCall === "object" ? detail.toolCall : detail;
      const slim = {};
      if (tc.title) slim.title = tc.title;
      if (tc.kind) slim.kind = tc.kind;
      if (tc.rawInput && typeof tc.rawInput === "object") slim.rawInput = tc.rawInput;
      if (tc.input && typeof tc.input === "object" && !tc.rawInput) slim.input = tc.input;
      const keys = Object.keys(slim);
      const src = keys.length ? slim : detail;
      const txt = JSON.stringify(src, null, 2);
      return txt.length > 500 ? txt.slice(0, 500) + "…" : txt;
    } catch (_) {
      return "";
    }
  }

  function renderApprovalsBox() {
    if (!detailEl) return;
    const box = detailEl.querySelector('[data-role="approvals"]');
    if (!box) return;
    if (state.view !== "session") {
      box.innerHTML = "";
      box._sig = "";
      return;
    }
    const items = state.approvals.filter((it) => it && it.id);
    const busyMap = items.map((it) => (state.apprBusyMap && state.apprBusyMap[it.id] ? "1" : "0")).join("");
    const html = items.length
      ? items.map((it) => {
        const opts = Array.isArray(it.options) ? it.options : [];
        const preview = approvalDetailPreview(it.detail);
        const buttons = opts.map((o) => {
          const kind = String(o.kind || o.id || "");
          const cls = kind.indexOf("allow") === 0 || kind.indexOf("proceed") === 0 ? "excli-btn warm sm" : "excli-btn sm";
          const dis = state.apprBusyMap[it.id] ? " disabled" : "";
          return '<button type="button" class="' + cls + '" data-act="appr-answer" data-appr-id="' + esc(it.id) + '" data-appr-ans="' + esc(o.id) + '"' + dis + ">" + esc(o.label || o.id) + "</button>";
        }).join("");
        return (
          '<div class="excli-apcard">' +
            '<div class="excli-ap-title">需要权限确认 · ' + esc(it.title || "工具操作审批") + "</div>" +
            (preview ? '<div class="excli-ap-detail">' + esc(preview) + "</div>" : "") +
            '<div class="excli-ap-opts">' + buttons +
              '<button type="button" class="excli-btn link sm" data-act="appr-center">打开审批中心</button>' +
            "</div>" +
          "</div>"
        );
      }).join("")
      : "";
    const sig = html + "::" + busyMap;
    if (box._sig === sig) return;
    box._sig = sig;
    box.innerHTML = html;
  }

  function traceItemsHtml(items, rec) {
    const results = new Map();
    const callKeys = new Set();
    items.forEach((ev) => {
      const kind = ev.kind || ev.type;
      if (kind === "tool_result") results.set(toolKey(ev), ev);
      else if (kind === "tool_call") callKeys.add(toolKey(ev));
    });

    const brand = presetName(rec ? rec.preset_id : "");
    let html = "";
    let count = 0;

    items.forEach((ev) => {
      const kind = ev.kind || ev.type;
      if (kind === "user") {
        count++;
        html += '<div class="excli-msg user"><div class="excli-ububble">' + esc(ev.text) + "</div></div>";
      } else if (kind === "assistant") {
        count++;
        const secs = fmtSecs(ev.elapsed_ms);
        const think = ev.reasoning && String(ev.reasoning).trim()
          ? '<details class="excli-tool"><summary><span class="excli-tname">思考过程</span><span class="excli-chev">›</span></summary><div class="excli-tool-body"><div class="excli-atext">' + richTextHtml(ev.reasoning) + "</div></div></details>"
          : "";
        html +=
          '<div class="excli-msg assistant"><div class="excli-acard">' +
            '<div class="excli-ameta">' + presetLogoHtml(rec ? rec.preset_id : "", "vico excli-logo sm") + '<span>' + esc(brand) + "</span>" + (secs ? "<span>用时 " + esc(secs) + "</span>" : "") + "</div>" +
            think +
            '<div class="excli-atext">' + richTextHtml(ev.answer) + "</div>" +
          "</div></div>";
      } else if (kind === "tool_call") {
        count++;
        const key = toolKey(ev);
        const res = results.get(key);
        const tkey = "c:" + key;
        const hasPref = Object.prototype.hasOwnProperty.call(state.openTools, tkey);
        const isOpen = hasPref ? state.openTools[tkey] : !res;
        const dotCls = res ? (res.ok !== false ? "ok" : "err") : "run";
        const msTxt = res && res.ms ? fmtSecs(res.ms) : (res && res.ms === 0 ? "0.0s" : "");
        let argText = "";
        try { argText = typeof ev.args === "string" ? ev.args : JSON.stringify(ev.args || {}, null, 2); } catch (_) { argText = String(ev.args); }
        html +=
          '<details class="excli-tool" data-tkey="' + esc(tkey) + '"' + (isOpen ? " open" : "") + ">" +
            "<summary>" +
              '<span class="excli-dot ' + dotCls + '"></span>' +
              '<span class="excli-tname">' + esc(ev.name || "tool") + "</span>" +
              '<span class="excli-tmeta">' + (ev.round ? "round " + esc(ev.round) + " · " : "") + (res ? (res.ok !== false ? "完成" : "失败") : "运行中") + (msTxt ? " · " + esc(msTxt) : "") + "</span>" +
              '<span class="excli-chev">›</span>' +
            "</summary>" +
            '<div class="excli-tool-body">' +
              '<div class="excli-tool-lbl">参数</div><pre class="excli-pre">' + esc(argText) + "</pre>" +
              (res
                ? '<div class="excli-tool-lbl">结果</div><div class="excli-tresult' + (res.ok !== false ? "" : " err") + '"><pre class="excli-pre">' + esc(res.result_truncated != null ? res.result_truncated : "") + "</pre></div>"
                : "") +
            "</div>" +
          "</details>";
      } else if (kind === "tool_result" && !callKeys.has(toolKey(ev))) {
        count++;
        const key = toolKey(ev);
        const tkey = "r:" + key;
        const isOpen = !!state.openTools[tkey];
        const dotCls = ev.ok !== false ? "ok" : "err";
        html +=
          '<details class="excli-tool" data-tkey="' + esc(tkey) + '"' + (isOpen ? " open" : "") + ">" +
            '<summary><span class="excli-dot ' + dotCls + '"></span><span class="excli-tname">' + esc(ev.name || "tool") + " 结果</span>" +
              '<span class="excli-tmeta">' + (ev.ok !== false ? "成功" : "失败") + "</span><span class=\"excli-chev\">›</span></summary>" +
            '<div class="excli-tool-body"><pre class="excli-pre">' + esc(ev.result_truncated != null ? ev.result_truncated : "") + "</pre></div>" +
          "</details>";
      } else if (kind === "error") {
        count++;
        const m = ev.message && typeof ev.message === "object" ? (ev.message.message || JSON.stringify(ev.message)) : (ev.message || "未知错误");
        html += '<div class="excli-errline">[' + esc(ev.where || "external") + "] " + esc(m) + "</div>";
      }
    });

    const busy = rec ? isBusy(rec.session_id) : false;
    if (busy) {
      html += '<div class="excli-running-line"><span class="excli-dot run"></span>外部 CLI 正在执行中，工具调用与回复会自动刷新到这里…</div>';
    }

    if (count === 0 && !busy) {
      return (
        '<div class="excli-trace-empty">' +
          "<h4>会话已就绪，开始第一条对话</h4>" +
          "<p>消息通过 <code>POST /api/chat</code>（session_id=" + esc(rec ? rec.session_id : "") + "）路由到该外部 CLI；工具调用、权限请求和回复写入本会话 trace。</p>" +
          '<div class="excli-quick">' +
            '<button type="button" class="excli-btn sm" data-act="quick-prompt" data-prompt="请先查看当前工作目录结构，简要介绍这个项目。">查看当前目录与项目结构</button>' +
            '<button type="button" class="excli-btn sm" data-act="quick-prompt" data-prompt="请检查 git status 和最近的提交，总结当前未提交的改动。">总结 git 未提交改动</button>' +
          "</div>" +
        "</div>"
      );
    }
    return html || '<div class="excli-hint">正在等待外部输出…</div>';
  }

  function renderTrace() {
    if (!detailEl || state.view !== "session") return;
    const box = detailEl.querySelector('[data-role="trace"]');
    if (!box) return;
    const sid = state.selectedId;
    if (state.traceSid !== sid) {
      const loadingHtml = '<div class="excli-hint" style="padding:24px;text-align:center">正在读取会话流水…</div>';
      if (box._sig !== loadingHtml) {
        box._sig = loadingHtml;
        box.innerHTML = loadingHtml;
      }
      return;
    }
    const rec = selectedRecord();
    box.querySelectorAll("details[data-tkey]").forEach((d) => {
      state.openTools[d.getAttribute("data-tkey")] = !!d.open;
    });
    const html = traceItemsHtml(state.trace || [], rec);
    if (box._sig === html) return;
    const nearBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 90;
    const hadContent = !!box._sig;
    box._sig = html;
    box.innerHTML = html;
    if (!hadContent || nearBottom) box.scrollTop = box.scrollHeight;
  }

  function updateComposerState() {
    if (!detailEl || state.view !== "session") return;
    const rec = selectedRecord();
    if (!rec) return;
    const busy = isBusy(rec.session_id);
    const sendBtn = detailEl.querySelector('[data-act="send"]');
    const stopBtn = detailEl.querySelector('.excli-composer [data-act="stop"]');
    const stEl = detailEl.querySelector('[data-role="chat-status"]');
    const prEl = detailEl.querySelector('[data-role="chat-proto"]');
    if (sendBtn) {
      sendBtn.disabled = busy;
      sendBtn.textContent = busy ? "执行中…" : "发送";
    }
    if (stopBtn) stopBtn.disabled = !busy;
    if (stEl) {
      if (busy) {
        const inf = state.inFlight[rec.session_id];
        const secs = inf ? Math.max(0, Math.floor((Date.now() - inf.startedAt) / 1000)) : 0;
        stEl.innerHTML = '<span class="excli-busy-txt">外部 CLI 正在执行（' + secs + "s）… 可随时点击「停止」中断</span>";
      } else {
        stEl.textContent = "Enter 发送 · Shift+Enter 换行 · 同一会话每轮串行执行";
      }
    }
    if (prEl) prEl.textContent = (rec.bin || "") + " · 超时 " + (rec.timeout_secs || 900) + "s";
  }

  function autoGrow(el) {
    if (!el) return;
    try {
      el.style.height = "auto";
      el.style.height = Math.min(170, Math.max(44, el.scrollHeight)) + "px";
    } catch (_) {}
  }

  function renderConfirm() {
    if (!confirmEl) return;
    if (!state.confirm) {
      confirmEl.hidden = true;
      confirmEl.innerHTML = "";
      return;
    }
    const c = state.confirm;
    const rec = state.sessions.find((s) => s.session_id === c.sid);
    confirmEl.hidden = false;
    confirmEl.innerHTML =
      '<div class="excli-cbox" role="alertdialog" aria-label="删除外部会话确认">' +
        "<h3>删除外部会话？</h3>" +
        "<p>会话：<b>" + esc(rec ? rec.title : c.sid) + "</b>（<code>" + esc(c.sid) + "</code>）\n将先停止子进程 / 断开 ACP 连接，并从外部会话注册表移除。</p>" +
        '<p>默认保留已产生的 trace 聊天流水；勾选下方选项会同时归档并移走会话记录。</p>' +
        '<label class="excli-check" style="margin-top:6px"><input type="checkbox" data-cf-archive="1"' + (c.archiveTrace ? " checked" : "") + " />归档会话记录（archive_trace=true）</label>" +
        '<div class="excli-cacts">' +
          '<button type="button" class="excli-btn" data-act="confirm-cancel"' + (c.busy ? " disabled" : "") + ">取消</button>" +
          '<button type="button" class="excli-btn danger" data-act="confirm-ok"' + (c.busy ? " disabled" : "") + ">" + (c.busy ? "删除中…" : "确认删除") + "</button>" +
        "</div>" +
      "</div>";
  }

  state.apprBusyMap = {};
  state.stopBusyMap = {};

  function refreshNeedsBadge() {
    try {
      if (typeof window.RSI_RefreshNeedsBadge === "function") window.RSI_RefreshNeedsBadge();
    } catch (_) {}
  }

  async function sendChat() {
    const rec = selectedRecord();
    if (!rec) return;
    const sid = rec.session_id;
    const input = detailEl ? detailEl.querySelector('[data-role="chat-input"]') : null;
    const text = (input ? input.value : state.drafts[sid] || "").trim();
    if (!text) return;
    if (isBusy(sid)) {
      toast("该外部会话正在执行中，请等待完成或先点击「停止」", true);
      return;
    }

    if (input) {
      input.value = "";
      autoGrow(input);
    }
    state.drafts[sid] = "";
    delete state.chatErrors[sid];
    state.inFlight[sid] = { startedAt: Date.now(), text };
    renderSessionList();
    renderSessionHeader();
    renderTrace();
    updateComposerState();

    // chat_external 在写 user trace 后才开始跑子进程，延迟拉一次流水让提问气泡尽快显示。
    later(() => {
      if (state.open && state.view === "session" && state.selectedId === sid) loadTrace(sid, true);
    }, 350);

    let r;
    try {
      // /api/chat 阻塞到外部一轮收敛（可达 timeout_secs，默认 900s）；由后端超时兜底，不设前端短超时。
      r = await api("POST", "/api/chat", { session_id: sid, message: text }, { timeoutMs: 0 });
    } catch (err) {
      r = { status: 0, ok: false, data: { ok: false, error: { message: "请求异常：" + (err && err.message ? err.message : String(err)) } } };
    } finally {
      delete state.inFlight[sid];
    }
    const d = r.data || {};
    if (d.ok === true) {
      delete state.chatErrors[sid];
    } else {
      const eo = d.error || {};
      const code = eo.code || (d.turn_status === "cancelled" ? "K499" : "");
      const msg = eo.message || (typeof eo === "string" ? eo : "") || "外部 CLI 返回失败（HTTP " + r.status + "）";
      const turnStatus = d.turn_status || "";
      state.chatErrors[sid] = { code, message: msg, turnStatus, prompt: text };

      // chat_external 中 K400 / K404 / K409 都在写 user trace 之前返回，消息未落盘，可直接恢复草稿。
      if (code === "K400" || code === "K404" || code === "K409") {
        if (state.open && state.selectedId === sid) {
          const curInput = detailEl && detailEl.querySelector('[data-role="chat-input"]');
          if (curInput && !curInput.value.trim()) {
            curInput.value = text;
            state.drafts[sid] = text;
            autoGrow(curInput);
          }
        }
      }
      if (r.status === 0) toast(msg, true);
    }

    if (state.open) {
      await loadSessions(true);
      await Promise.all([loadTrace(sid, true), loadApprovals(sid)]);
    }
    refreshNeedsBadge();
  }

  async function stopSession(sid) {
    if (!sid || state.stopBusyMap[sid]) return;
    state.stopBusyMap[sid] = true;
    try {
      const r = await api("POST", "/api/external/stop", { session_id: sid });
      if (r.ok && r.data.ok !== false) {
        toast("已发送停止信号（子进程终止与 ACP 取消由后端处理）");
        await loadSessions(true);
        later(() => {
          if (state.open && state.selectedId === sid) {
            loadSessions(true);
            loadTrace(sid, true);
            loadApprovals(sid);
          }
        }, 450);
      } else {
        const m = errMsg(r.data, r.status);
        setError("停止失败：" + m);
        toast("停止失败：" + m, true);
      }
    } finally {
      delete state.stopBusyMap[sid];
    }
  }

  async function doDeleteSession() {
    const c = state.confirm;
    if (!c || c.busy) return;
    if (confirmEl) {
      const cb = confirmEl.querySelector("[data-cf-archive]");
      if (cb) c.archiveTrace = !!cb.checked;
    }
    const sid = c.sid;
    c.busy = true;
    renderConfirm();
    try {
      const r = await api("POST", "/api/external/delete", {
        session_id: sid,
        archive_trace: !!c.archiveTrace,
      });
      if (r.ok && r.data.ok !== false) {
        state.sessions = state.sessions.filter((s) => s.session_id !== sid);
        delete state.drafts[sid];
        delete state.chatErrors[sid];
        delete state.inFlight[sid];
        state.confirm = null;
        renderConfirm();
        toast("已删除外部会话");
        if (state.selectedId === sid) {
          state.selectedId = "";
          state.view = "empty";
          state.showConfig = false;
          state.trace = [];
          state.traceSid = "";
          state.traceSig = "";
          state.alertsSig = "";
          state.apprSig = "";
          state.detailKey = "";
          state.approvals = [];
        }
        updateSideSummary();
        renderSessionList();
        renderDetail();
        loadSessions(true);
      } else {
        c.busy = false;
        renderConfirm();
        setError("删除失败：" + errMsg(r.data, r.status));
      }
    } finally {
      if (state.confirm === c) {
        c.busy = false;
        renderConfirm();
      }
    }
  }

  function continueInMain(sid) {
    if (!sid) return;
    closeModal();
    let ok = false;
    try {
      if (typeof window.switchSession === "function") {
        window.switchSession(sid);
        ok = true;
      } else if (typeof switchSession === "function") {
        switchSession(sid);
        ok = true;
      }
    } catch (e) {
      toast("切换主聊天会话失败：" + (e && e.message ? e.message : e), true);
      return;
    }
    if (ok) toast("已在主聊天窗口打开该外部会话（共享 trace 与上下文）");
    else toast("当前页面未提供 switchSession，无法切换主聊天窗口", true);
  }

  async function answerApproval(apprId, optionId) {
    if (!apprId || !optionId || state.apprBusyMap[apprId]) return;
    state.apprBusyMap[apprId] = true;
    renderApprovalsBox();
    try {
      const r = await api("POST", "/api/approvals/answer", { id: apprId, answer: optionId });
      if (!r.ok) {
        toast("提交审批失败：" + errMsg(r.data, r.status), true);
      }
    } finally {
      later(() => {
        delete state.apprBusyMap[apprId];
        if (state.open && state.selectedId) {
          loadApprovals(state.selectedId);
          renderApprovalsBox();
        }
        refreshNeedsBadge();
      }, 600);
    }
  }

  function openApprovalsCenter() {
    try {
      if (typeof window.RSI_OpenApprovals === "function") {
        window.RSI_OpenApprovals({ all: true });
        return;
      }
    } catch (e) {
      toast("打开审批中心失败：" + (e && e.message ? e.message : e), true);
      return;
    }
    toast("审批中心模块尚未加载，可在本面板直接点击上方选项审批", true);
  }

  async function manualRefresh() {
    setError("");
    await Promise.all([loadStatus(), loadSessions(false)]);
    if (state.view === "session" && state.selectedId) {
      await Promise.all([
        loadTrace(state.selectedId, false),
        loadApprovals(state.selectedId),
      ]);
    }
    setNotice("已刷新外部会话与进程状态");
  }

  function fallbackInitialView() {
    const curMain = curMainSid();
    const mainMatch = curMain && state.sessions.find((s) => s.session_id === curMain);
    if (mainMatch) { selectSession(mainMatch.session_id); return; }
    if (state.view === "create" && state.createForm) { renderDetail(); return; }
    if (state.view === "session" && selectedRecord()) { renderDetail(); return; }
    if (state.sessions[0]) { selectSession(state.sessions[0].session_id); return; }
    openCreateView(state.createForm && state.createForm.preset_id ? state.createForm.preset_id : defaultPresetId());
  }

  function onGlobalKeydown(e) {
    if (!state.open || !rootEl || rootEl.hidden) return;
    if (e.key !== "Escape") return;
    // 若审批中心浮层叠在本面板上方，Esc 优先交给审批中心关闭自己。
    const appr = document.querySelector(".appr-root");
    if (appr && !appr.hidden) return;
    e.preventDefault();
    e.stopPropagation();
    if (typeof e.stopImmediatePropagation === "function") e.stopImmediatePropagation();
    if (state.confirm) {
      if (!state.confirm.busy) {
        state.confirm = null;
        renderConfirm();
      }
    } else {
      closeModal();
    }
  }

  function onRootKeydown(e) {
    const t = e.target;
    if (!t || !t.getAttribute) return;
    if (t.getAttribute("data-role") !== "chat-input") return;
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229) {
      e.preventDefault();
      e.stopPropagation();
      sendChat();
    }
  }

  function onClick(e) {
    if (!e || !rootEl) return;
    if (e.target === confirmEl && state.confirm && !state.confirm.busy) {
      state.confirm = null;
      renderConfirm();
      return;
    }
    if (e.target && e.target.classList && e.target.classList.contains("excli-backdrop")) {
      closeModal();
      return;
    }
    const t = e.target && typeof e.target.closest === "function" ? e.target.closest("[data-act]") : null;
    if (!t || !rootEl.contains(t)) return;
    if (t.disabled) return;
    const act = t.getAttribute("data-act");

    switch (act) {
      case "close":
        closeModal();
        break;
      case "detect":
        detectPresets();
        break;
      case "refresh":
        manualRefresh();
        break;
      case "new":
        openCreateView();
        break;
      case "select-session":
        selectSession(t.getAttribute("data-sid") || "");
        break;
      case "cancel-create":
        if (state.sessions[0]) selectSession(state.sessions[0].session_id);
        else {
          state.view = "empty";
          state.detailKey = "";
          renderDetail();
          renderSessionList();
        }
        break;
      case "toggle-config":
        toggleConfigPanel();
        break;
      case "open-config":
        toggleConfigPanel(true);
        break;
      case "pick-preset": {
        const pid = t.getAttribute("data-preset-id") || "";
        const np = findPreset(pid);
        if (!np || !state.createForm) break;
        const formEl = t.closest("form[data-excli-form]");
        state.createForm = collectFormValues(formEl, state.createForm);
        state.createForm.preset_id = np.id;
        state.createForm.mode = MODES.indexOf(np.mode) >= 0 ? np.mode : "acp";
        state.createForm.bin = np.bin || "";
        state.createForm.args = fmtListText(np.default_args || []);
        state.createForm.permission_mode = np.permission_modes && np.permission_modes.length ? np.permission_modes[0] : "default";
        state.createForm.auth_method_id = "";
        state.createForm.model = "";
        state.createErr = "";
        refreshFormDom("create");
        break;
      }
      case "use-bin-path": {
        const formEl = t.closest("form[data-excli-form]");
        if (!formEl) break;
        const scope = formEl.getAttribute("data-excli-form");
        const f = scope === "edit" ? state.editForm : state.createForm;
        if (!f) break;
        f.bin = t.getAttribute("data-bin-path") || f.bin;
        const inp = formEl.querySelector('[data-f="bin"]');
        if (inp) inp.value = f.bin;
        const hint = formEl.querySelector('[data-role="bin-hint"]');
        if (hint) hint.innerHTML = presetAvailabilityHtml(f);
        break;
      }
      case "pick-cwd":
        pickCwd(t.closest("form[data-excli-form]"));
        break;
      case "copy-text": {
        const txt = t.getAttribute("data-copy") || "";
        copyText(txt).then((ok) => toast(ok ? "已复制" : "复制失败，请手动选中复制", !ok));
        break;
      }
      case "send":
        sendChat();
        break;
      case "stop":
        stopSession(t.getAttribute("data-sid") || state.selectedId);
        break;
      case "continue-main":
        continueInMain(t.getAttribute("data-sid") || state.selectedId);
        break;
      case "ask-delete": {
        const sid = t.getAttribute("data-sid") || state.selectedId;
        if (sid) {
          state.confirm = { sid, archiveTrace: false, busy: false };
          renderConfirm();
        }
        break;
      }
      case "confirm-cancel":
        if (state.confirm && !state.confirm.busy) {
          state.confirm = null;
          renderConfirm();
        }
        break;
      case "confirm-ok":
        doDeleteSession();
        break;
      case "quick-prompt": {
        const input = detailEl && detailEl.querySelector('[data-role="chat-input"]');
        const prompt = t.getAttribute("data-prompt") || "";
        if (input && prompt) {
          input.value = input.value.trim() ? input.value.trim() + "\n" + prompt : prompt;
          state.drafts[state.selectedId] = input.value;
          autoGrow(input);
          input.focus();
        }
        break;
      }
      case "restore-draft": {
        const sid = t.getAttribute("data-sid") || state.selectedId;
        const ce = state.chatErrors[sid];
        const input = detailEl && detailEl.querySelector('[data-role="chat-input"]');
        if (ce && ce.prompt && input && !isBusy(sid)) {
          input.value = input.value.trim() ? input.value : ce.prompt;
          state.drafts[sid] = input.value;
          delete state.chatErrors[sid];
          autoGrow(input);
          input.focus();
          renderAlertsBox();
          updateComposerState();
        }
        break;
      }
      case "appr-answer":
        answerApproval(t.getAttribute("data-appr-id") || "", t.getAttribute("data-appr-ans") || "");
        break;
      case "appr-center":
        openApprovalsCenter();
        break;
      default:
        break;
    }
  }

  function onChange(e) {
    const t = e.target;
    if (!t || !t.getAttribute) return;
    if (t.hasAttribute("data-cf-archive")) {
      if (state.confirm) state.confirm.archiveTrace = !!t.checked;
      return;
    }
    if (!t.hasAttribute("data-f")) return;
    const formEl = t.closest("form[data-excli-form]");
    if (!formEl) return;
    const scope = formEl.getAttribute("data-excli-form");
    const key = t.getAttribute("data-f");
    if (scope === "edit") state.editForm = collectFormValues(formEl, state.editForm);
    else state.createForm = collectFormValues(formEl, state.createForm);
    if (key === "mode") refreshFormDom(scope);
  }

  function onInput(e) {
    const t = e.target;
    if (!t || !t.getAttribute) return;
    if (t.getAttribute("data-role") === "search") {
      state.query = t.value || "";
      renderSessionList();
      return;
    }
    if (t.getAttribute("data-role") === "chat-input") {
      if (state.selectedId) state.drafts[state.selectedId] = t.value;
      autoGrow(t);
      return;
    }
    if (t.getAttribute("data-f") === "bin") {
      const formEl = t.closest("form[data-excli-form]");
      if (!formEl) return;
      const scope = formEl.getAttribute("data-excli-form");
      const f = scope === "edit" ? state.editForm : state.createForm;
      if (!f) return;
      f.bin = t.value;
      const hint = formEl.querySelector('[data-role="bin-hint"]');
      if (hint) hint.innerHTML = presetAvailabilityHtml(f);
    }
  }

  function onSubmit(e) {
    const target = e.target;
    if (!target || typeof target.closest !== "function") return;
    const formEl = target.closest("form[data-excli-form]");
    if (!formEl || !rootEl.contains(formEl)) return;
    e.preventDefault();
    e.stopPropagation();
    const scope = formEl.getAttribute("data-excli-form");
    if (scope === "create") submitCreate(formEl);
    else if (scope === "edit") submitUpdate(formEl);
  }

  function startPolling() {
    if (state.timers.poll) clearInterval(state.timers.poll);
    state.timers.poll = setInterval(() => { pollTick(true); }, 2200);
  }

  async function pollTick(isInterval) {
    if (!state.open || state.pollBusy) return;
    state.pollBusy = true;
    try {
      await loadSessions(true);
      if (state.open && state.view === "session" && state.selectedId) {
        const sid = state.selectedId;
        await Promise.all([loadTrace(sid, true), loadApprovals(sid)]);
      }
      if (isInterval) updateSideSummary();
    } finally {
      state.pollBusy = false;
    }
  }

  function openModal(opts) {
    const o = opts && typeof opts === "object" ? opts : {};
    ensureRoot();
    ensurePresetList();
    document.body.appendChild(rootEl); // 置到 body 末尾，保持在同层级弹层上方
    rootEl.hidden = false;
    state.open = true;
    state.confirm = null;
    state.error = "";
    state.notice = "";
    state.detailKey = state.detailKey || ""; // 保留下方视图结构，仅刷新数据
    if (searchEl) searchEl.value = state.query || "";

    if (!state.createForm) state.createForm = defaultForm(defaultPresetId());
    renderBanners();
    renderConfirm();
    renderSessionList();
    renderDetail();
    startPolling();
    pollTick(true);

    const seq = ++state.openSeq;
    (async () => {
      await loadStatus();
      await loadSessions(true);
      if (!state.open || seq !== state.openSeq) return;

      const explicitSid = o.sessionId || o.session_id || o.sid || "";
      const presetOpt = o.presetId || o.preset || "";
      if (explicitSid && state.sessions.some((s) => s.session_id === explicitSid)) {
        selectSession(explicitSid);
      } else if (presetOpt && findPreset(presetOpt)) {
        openCreateView(presetOpt);
      } else if (explicitSid) {
        toast("未找到指定的外部会话：" + explicitSid, true);
        fallbackInitialView();
      } else {
        fallbackInitialView();
      }

      if (typeof o.prompt === "string" && o.prompt && state.view === "session" && detailEl) {
        const input = detailEl.querySelector('[data-role="chat-input"]');
        if (input) {
          input.value = o.prompt;
          state.drafts[state.selectedId] = o.prompt;
          autoGrow(input);
          input.focus();
        }
      }
    })().catch((e) => {
      if (state.open) setError("初始化外部面板失败：" + (e && e.message ? e.message : e));
    });
  }

  function closeModal() {
    state.open = false;
    state.openSeq++;
    state.confirm = null;
    clearPanelTimers();
    if (rootEl) rootEl.hidden = true;
  }

  window.RSI_OpenExternal = (opts) => {
    try {
      openModal(opts || {});
    } catch (e) {
      toast("打开外部 CLI 面板失败：" + (e && e.message ? e.message : e), true);
    }
  };
})();
