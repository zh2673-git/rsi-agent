/* DeepSeek Harness (DSH) 多模式前端面板
   IIFE + "use strict"，零顶层词法绑定泄漏；暴露 window.RSI_OpenDsh 供 orca-hub.js 调度。 */
(() => {
  "use strict";

  const VALID_MODES = ["headless", "acp", "sdk", "sdk-preset"];
  const VALID_PERMISSIONS = ["read-only", "workspace-write", "danger-full-access"];
  const VALID_APPROVALS = ["never", "ask"];
  const VALID_PRESETS = ["standard", "ptc", "minimal", "cordis", "chat"];

  const ICON_SVG =
    '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3l8 4.5v9L12 21l-8-4.5v-9L12 3z"/><path d="M12 12l8-4.5M12 12v9M12 12L4 7.5"/></svg>';

  // 与后端 modes_catalog() / 执行分支一致的静态兜底说明（优先使用 /api/dsh/status 返回值）
  const FALLBACK_MODES = [
    {
      id: "headless",
      name: "Headless（一次性 CLI）",
      summary: "一次性脚本化任务，--json NDJSON 输出，可通过 --session-id 续跑。",
      scenarios: "最适合 CI、批处理、一次性无人值守 worker：启动成本最低、输出契约简单、无长驻进程。每轮重传 --add-dir 并用 --session-id 续跑；无协议内 prompt 取消，取消/超时只能杀进程树。headless 主要按 profile 默认 preset 运行，agent preset 切换主要用于 sdk-preset。",
      supports_slash: false,
      supports_plan_card: false,
      supports_cancel: false,
    },
    {
      id: "acp",
      name: "ACP（标准 Agent 协议）",
      summary: "跨 agent 标准协议，支持 session/cancel 与标准权限请求。",
      scenarios: "适合需要标准化跨 agent 接入、细粒度工具权限弹窗审批与协议内取消的交互场景。属于 automation-only：不支持原生 /plan 评审卡、不支持 /goal slash 通道，也不支持 additionalDirectories。进程重启后会通过 session/load（或回退 session/new）重建会话。",
      supports_slash: false,
      supports_plan_card: false,
      supports_cancel: true,
    },
    {
      id: "sdk",
      name: "SDK（长驻子进程）",
      summary: "原生斜杠命令与 session/query / resume / wait 完整会话生命周期。",
      scenarios: "适合长驻交互式编码任务：原生支持 /goal、/plan、/permission、/compact 斜杠命令（含中文别名），支持 session/query、session/resume、session/wait。默认使用 sdk profile 的单 agent preset。协议无 prompt cancel / session close，超时绝不自动重发。",
      supports_slash: true,
      supports_plan_card: true,
      supports_cancel: false,
    },
    {
      id: "sdk-preset",
      name: "SDK Preset（多 Agent 预设）",
      summary: "完整 SDK 协议，并可选择 standard / ptc / minimal / cordis / chat preset。",
      scenarios: "适合需要显式切换 agent 行为 preset（standard/ptc/minimal/cordis/chat）的长驻会话，兼具 SDK 全部原生 slash、resume 与审批能力。切换 preset 会在新子进程生效并优先 session/resume；协议无 prompt cancel / close，超时绝不重发同一 prompt。",
      supports_slash: true,
      supports_plan_card: true,
      supports_cancel: false,
    },
  ];

  const FALLBACK_PERMISSIONS = [
    { id: "read-only", name: "read-only（只读）", danger: false, description: "只允许读取与分析，不修改文件。" },
    { id: "workspace-write", name: "workspace-write（工作区可写）", danger: false, description: "默认推荐：允许写入当前工作区，配合 approval_policy=never 适合无人值守。" },
    { id: "danger-full-access", name: "danger-full-access（完全访问 · 高危）", danger: true, description: "高危：放开文件与系统访问限制，必须二次确认并建议仅在隔离环境使用。" },
  ];

  const FALLBACK_PRESETS = [
    { id: "standard", name: "standard", description: "标准编码 agent preset（默认，不传额外 preset 参数）。" },
    { id: "ptc", name: "ptc", description: "PTC preset（仅 sdk-preset 原生生效；可用 preset_args 指定官方参数）。" },
    { id: "minimal", name: "minimal", description: "极简工具面 preset（仅 sdk-preset 原生生效）。" },
    { id: "cordis", name: "cordis", description: "Cordis preset（仅 sdk-preset 原生生效）。" },
    { id: "chat", name: "chat", description: "纯对话 preset（仅 sdk-preset 原生生效）。" },
  ];

  function esc(v) {
    return String(v == null ? "" : v).replace(/[&<>"']/g, (ch) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[ch]));
  }

  function mdRender(text) {
    const s = String(text == null ? "" : text);
    try {
      if (typeof window.md === "function") return window.md(s);
    } catch (_) {}
    return "<p>" + esc(s).replace(/\n/g, "<br>") + "</p>";
  }

  function toast(msg, isErr) {
    try {
      if (typeof window.RSI_toast === "function") {
        window.RSI_toast(msg, !!isErr);
        return;
      }
    } catch (_) {}
    try {
      const d = document.createElement("div");
      d.textContent = String(msg || "");
      d.style.cssText =
        "position:fixed;right:20px;bottom:78px;z-index:13000;max-width:380px;padding:9px 13px;border-radius:9px;" +
        "background:var(--paper,#fbfaf8);border:1px solid var(--border);box-shadow:0 8px 28px rgba(0,0,0,.14);font-size:12px;color:" +
        (isErr ? "var(--err,#c94f4f)" : "var(--text,#26251e)") + ";";
      document.body.appendChild(d);
      setTimeout(() => { try { d.remove(); } catch (_) {} }, isErr ? 6000 : 3600);
    } catch (_) {}
  }

  function errText(data, status) {
    if (data && data.error) {
      if (typeof data.error === "string") return data.error;
      if (data.error.message) return String(data.error.message);
      if (data.error.code) return String(data.error.code);
    }
    if (data && typeof data.message === "string" && data.message && data.ok === false) return data.message;
    return "请求失败（HTTP " + status + "）";
  }

  async function api(path, method, bodyObj) {
    const m = method || "GET";
    const opt = { method: m, cache: "no-store", headers: { "Content-Type": "application/json" } };
    if (m !== "GET") opt.body = JSON.stringify(bodyObj || {});
    let resp;
    try {
      resp = await fetch(path, opt);
    } catch (e) {
      return { status: 0, ok: false, data: { ok: false, error: { message: "网络请求失败：" + (e && e.message ? e.message : e) } } };
    }
    let data = {};
    try { data = await resp.json(); } catch (_) {}
    const ok = resp.ok && data && data.ok !== false;
    return { status: resp.status, ok, data: data || {} };
  }

  function relTime(ts) {
    const n = Number(ts) || 0;
    if (!n) return "";
    const ms = n < 1e12 ? n * 1000 : n;
    const diff = Math.max(0, Date.now() - ms);
    if (diff < 45000) return "刚刚";
    if (diff < 3600000) return Math.floor(diff / 60000) + " 分钟前";
    if (diff < 86400000) return Math.floor(diff / 3600000) + " 小时前";
    return Math.floor(diff / 86400000) + " 天前";
  }

  function fmtTime(ts) {
    const n = Number(ts) || 0;
    if (!n) return "";
    const d = new Date(n < 1e12 ? n * 1000 : n);
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    return (d.getMonth() + 1) + "-" + String(d.getDate()).padStart(2, "0") + " " + hh + ":" + mm;
  }

  function shortModeName(id) {
    return { headless: "headless", acp: "acp", sdk: "sdk", "sdk-preset": "sdk-preset" }[id] || String(id || "");
  }

  function linesToArr(s) {
    return String(s || "").split(/[\r\n]+/).map((x) => x.trim()).filter(Boolean);
  }

  function arrToLines(v) {
    return Array.isArray(v) ? v.join("\n") : "";
  }

  const state = {
    open: false,
    tab: "chat", // chat | guide | config
    status: null,
    statusLoading: false,
    config: null,
    sessions: [],
    workspace: "",
    selectedSid: "",
    search: "",
    showNew: false,
    busyAction: false,
    sending: {}, // sid -> true
    traceCache: {}, // sid -> items[]
    traceSig: "",
    listSig: "",
    detailSid: "",
    apprItems: [],
    apprSig: "",
    apprBusy: {},
    customAppr: {},
    error: "",
    notice: "",
    confirm: null, // {title, body, confirmText, danger, onOk}
    timers: [],
  };

  let rootEl = null;
  let bannerEl = null;
  let statusBarEl = null;
  let sessListEl = null;
  let newFormEl = null;
  let mainEl = null;
  let guideEl = null;
  let configEl = null;
  let confirmEl = null;

  function banner(msg, isErr) {
    state.error = isErr ? String(msg || "") : "";
    state.notice = isErr ? "" : String(msg || "");
    if (!bannerEl) return;
    const text = state.error || state.notice;
    bannerEl.hidden = !text;
    bannerEl.className = "dsh-banner " + (state.error ? "err" : "notice");
    bannerEl.textContent = text;
  }

  function confirmDialog(opts) {
    state.confirm = opts;
    renderConfirm();
  }

  function renderConfirm() {
    if (!confirmEl) return;
    if (!state.confirm) {
      confirmEl.hidden = true;
      confirmEl.innerHTML = "";
      return;
    }
    confirmEl.hidden = false;
    confirmEl.innerHTML =
      '<div class="dsh-confirm-card">' +
        '<div class="dsh-confirm-title">' + esc(state.confirm.title || "请确认") + '</div>' +
        '<div class="dsh-confirm-body">' + esc(state.confirm.body || "") + '</div>' +
        '<div class="dsh-confirm-acts">' +
          '<button type="button" class="dsh-btn" data-dsh-confirm="no">取消</button>' +
          '<button type="button" class="dsh-btn ' + (state.confirm.danger ? "danger" : "primary") + '" data-dsh-confirm="yes">' + esc(state.confirm.confirmText || "确认") + '</button>' +
        '</div>' +
      '</div>';
  }

  function optionHtml(val, cur, label) {
    return '<option value="' + esc(val) + '"' + (val === cur ? " selected" : "") + '>' + esc(label || val) + '</option>';
  }

  function ensureRoot() {
    if (rootEl && document.body.contains(rootEl)) return;
    rootEl = document.createElement("div");
    rootEl.className = "dsh-root";
    rootEl.hidden = true;
    rootEl.innerHTML =
      '<div class="dsh-backdrop" data-dsh-act="close"></div>' +
      '<div class="dsh-dialog" role="dialog" aria-modal="true" aria-label="DeepSeek Harness 多模式面板">' +
        '<div class="dsh-head">' +
          '<div>' +
            '<div class="dsh-title">' + ICON_SVG + '<span>DeepSeek Harness（DSH 多模式）</span></div>' +
            '<div class="dsh-sub">headless / acp / sdk / sdk-preset 四种运行模式 · Agent 预设 · 权限与审批 · Plan / Goal 与斜杠命令</div>' +
          '</div>' +
          '<div class="dsh-head-right">' +
            '<button type="button" class="dsh-btn" data-dsh-act="recheck-status" title="重新执行 node --version 与 dsh --version 自检">重新自检环境</button>' +
            '<button type="button" class="dsh-close" data-dsh-act="close" title="关闭 (Esc)">×</button>' +
          '</div>' +
        '</div>' +
        '<div class="dsh-statusbar"></div>' +
        '<div class="dsh-tabs">' +
          '<button type="button" class="dsh-tab active" data-dsh-tab="chat">会话工作台</button>' +
          '<button type="button" class="dsh-tab" data-dsh-tab="guide">模式指南（怎么选？）</button>' +
          '<button type="button" class="dsh-tab" data-dsh-tab="config">全局配置</button>' +
          '<span class="dsh-tabs-right" data-dsh-role="tabs-note">会话开启期间每 2.5 秒自动刷新状态与消息</span>' +
        '</div>' +
        '<div class="dsh-banner" hidden></div>' +
        '<section class="dsh-view" data-dsh-view="chat">' +
          '<div class="dsh-workbench">' +
            '<aside class="dsh-side">' +
              '<div class="dsh-side-bar">' +
                '<div class="dsh-side-bar-row">' +
                  '<button type="button" class="dsh-btn primary" style="flex:1" data-dsh-act="toggle-new">+ 新建 DSH 会话</button>' +
                  '<button type="button" class="dsh-btn" data-dsh-act="refresh-sessions" title="刷新会话列表">刷新</button>' +
                '</div>' +
                '<input type="text" class="dsh-input" data-dsh-input="search" placeholder="搜索标题 / 会话 ID / 目录…" />' +
              '</div>' +
              '<form class="dsh-newform" data-dsh-role="new-form" hidden>' +
                '<div class="dsh-newform-grid">' +
                  '<div class="field full dsh-field"><label class="dsh-label">会话标题（可选）</label><input class="dsh-input" name="title" placeholder="留空自动取模式或首条指令前 24 字" maxlength="80" /></div>' +
                  '<div class="dsh-field"><label class="dsh-label">运行模式 mode *</label><select class="dsh-select" name="mode">' +
                    VALID_MODES.map((m) => optionHtml(m, "sdk")).join("") +
                  '</select></div>' +
                  '<div class="dsh-field"><label class="dsh-label">Agent Preset</label><select class="dsh-select" name="agent_preset">' +
                    VALID_PRESETS.map((p) => optionHtml(p, "standard")).join("") +
                  '</select></div>' +
                  '<div class="dsh-field"><label class="dsh-label">权限预设</label><select class="dsh-select" name="permission_mode">' +
                    VALID_PERMISSIONS.map((p) => optionHtml(p, "workspace-write")).join("") +
                  '</select></div>' +
                  '<div class="dsh-field"><label class="dsh-label">审批策略</label><select class="dsh-select" name="approval_policy">' +
                    VALID_APPROVALS.map((a) => optionHtml(a, "never", a === "never" ? "never（不询问）" : "ask（弹窗询问）")).join("") +
                  '</select></div>' +
                  '<div class="field full dsh-field"><label class="dsh-label">工作目录 cwd *</label><input class="dsh-input dsh-mono" name="cwd" required /></div>' +
                  '<div class="dsh-field full"><label class="dsh-label">附加目录 add_dirs（每行一个）</label><textarea class="dsh-textarea dsh-mono" name="add_dirs" rows="2" placeholder="可选额外可访问目录"></textarea></div>' +
                  '<div class="dsh-field"><label class="dsh-label">超时秒数 timeout_secs</label><input class="dsh-input" type="number" min="1" max="86400" name="timeout_secs" value="900" /></div>' +
                  '<div class="dsh-field full"><label class="dsh-label">首条指令 prompt（可选，创建后后台执行）</label><textarea class="dsh-textarea" name="prompt" rows="2" placeholder="例如：阅读项目结构并给出重构建议"></textarea></div>' +
                  '<div class="dsh-field full"><div class="dsh-hint">prompt_arg / auto_approve / preset_args / API Key 等请前往「全局配置」修改。agent_preset 的 ptc/minimal/cordis/chat 仅在 sdk-preset 模式原生生效。</div></div>' +
                  '<div class="dsh-field full" style="display:flex;gap:6px;justify-content:flex-end">' +
                    '<button type="button" class="dsh-btn" data-dsh-act="toggle-new">取消</button>' +
                    '<button type="submit" class="dsh-btn primary" data-dsh-role="create-submit">创建会话</button>' +
                  '</div>' +
                '</div>' +
              '</form>' +
              '<div class="dsh-sess-list"></div>' +
            '</aside>' +
            '<div class="dsh-main" data-dsh-role="main"></div>' +
          '</div>' +
        '</section>' +
        '<section class="dsh-view scroll" data-dsh-view="guide" hidden><div data-dsh-role="guide-body"></div></section>' +
        '<section class="dsh-view scroll" data-dsh-view="config" hidden>' +
          '<form data-dsh-role="config-form"></form>' +
        '</section>' +
        '<div class="dsh-confirm-layer" hidden></div>' +
      '</div>';

    document.body.appendChild(rootEl);
    bannerEl = rootEl.querySelector(".dsh-banner");
    statusBarEl = rootEl.querySelector(".dsh-statusbar");
    sessListEl = rootEl.querySelector(".dsh-sess-list");
    newFormEl = rootEl.querySelector('[data-dsh-role="new-form"]');
    mainEl = rootEl.querySelector('[data-dsh-role="main"]');
    guideEl = rootEl.querySelector('[data-dsh-role="guide-body"]');
    configEl = rootEl.querySelector('[data-dsh-role="config-form"]');
    confirmEl = rootEl.querySelector(".dsh-confirm-layer");

    rootEl.addEventListener("click", onClick);
    rootEl.addEventListener("change", onChange);
    rootEl.addEventListener("input", onInput);
    rootEl.addEventListener("submit", onSubmit);
    document.addEventListener("keydown", onKeydown, true);
  }

  function onKeydown(e) {
    if (!state.open || !rootEl || rootEl.hidden) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      if (e.stopImmediatePropagation) e.stopImmediatePropagation();
      if (state.confirm) {
        state.confirm = null;
        renderConfirm();
      } else {
        closeModal();
      }
    }
  }

  function currentSession() {
    return state.sessions.find((s) => s.session_id === state.selectedSid) || null;
  }

  function modeCatalog() {
    const list = state.status && Array.isArray(state.status.modes) ? state.status.modes : null;
    return list && list.length ? list : FALLBACK_MODES;
  }
  function permCatalog() {
    const list = state.status && Array.isArray(state.status.permission_presets) ? state.status.permission_presets : null;
    return list && list.length ? list : FALLBACK_PERMISSIONS;
  }
  function presetCatalog() {
    const list = state.status && Array.isArray(state.status.agent_presets) ? state.status.agent_presets : null;
    return list && list.length ? list : FALLBACK_PRESETS;
  }

  function renderTabs() {
    rootEl.querySelectorAll("[data-dsh-tab]").forEach((b) => {
      b.classList.toggle("active", b.getAttribute("data-dsh-tab") === state.tab);
    });
    rootEl.querySelectorAll("[data-dsh-view]").forEach((v) => {
      v.hidden = v.getAttribute("data-dsh-view") !== state.tab;
    });
    const note = rootEl.querySelector('[data-dsh-role="tabs-note"]');
    if (note) note.textContent = state.tab === "chat" ? "面板开启时每 2.5 秒自动刷新会话与消息" : state.tab === "guide" ? "数据来自本机 /api/dsh/status 自检与后端模式目录" : "仅保存你点击「保存配置」时提交的内容";
  }

  function renderStatus() {
    if (!statusBarEl) return;
    const st = state.status;
    if (!st) {
      statusBarEl.innerHTML = '<div class="dsh-stat" style="grid-column:1/-1"><div class="dsh-stat-top"><span class="dsh-dot"></span>正在执行本机自检（node --version / dsh --version）…</div></div>';
      return;
    }
    const node = st.node || {};
    const dsh = st.dsh || {};
    const cfg = st.config || state.config || {};

    const dshDot = !dsh.available ? "err" : dsh.ok ? "ok" : "warn";
    const dshTitle = !dsh.available ? "DSH 未安装 / 未找到" : dsh.ok ? "DSH 已就绪" : "DSH 命令异常";
    const dshPath = dsh.path || (cfg.dsh_bin ? cfg.dsh_bin : cfg.dsh_entry ? (cfg.node_bin || "node") + " " + cfg.dsh_entry : "未在 PATH 找到 dsh / dsh.cmd");
    const installCmd = st.install_command || "npm install -g @deepseek-ai/dsh@0.4.0-rc.1";

    const nodeDot = node.ok ? "ok" : "warn";
    const keyOk = !!cfg.has_api_key;
    const srcLabel = { config: "配置文件", env: "环境变量 DEEPSEEK_API_KEY", llm_fallback: "LLM_API_KEY 回退", none: "无" }[cfg.key_source] || cfg.key_source || "无";

    statusBarEl.innerHTML =
      '<div class="dsh-stat">' +
        '<div class="dsh-stat-top"><span class="dsh-dot ' + dshDot + '"></span><span>' + dshTitle + '</span><span style="color:var(--muted);font-weight:400">' + esc(dsh.version || "") + '</span></div>' +
        '<div class="dsh-stat-body dsh-mono" title="' + esc(dshPath) + '">' + esc(dshPath) + '</div>' +
        (dsh.error ? '<div class="dsh-stat-body" style="color:var(--err)">' + esc(dsh.error) + '</div>' : "") +
        (!dsh.available || !dsh.ok ? '<div class="dsh-stat-actions"><button type="button" class="dsh-btn sm" data-dsh-act="copy-install">复制安装命令</button><button type="button" class="dsh-btn sm" data-dsh-act="goto-config">配置路径</button></div>' : "") +
      '</div>' +
      '<div class="dsh-stat">' +
        '<div class="dsh-stat-top"><span class="dsh-dot ' + nodeDot + '"></span><span>Node：' + esc(node.version || node.raw || "未检测到") + '</span></div>' +
        '<div class="dsh-stat-body">0.4.0 推荐 ≥ ' + esc(node.min_version || "24.22.3") + (node.ok ? "（满足）" : "（低于推荐值；以 DSH 自检为准）") + '</div>' +
        '<div class="dsh-stat-body dsh-mono" title="' + esc(node.path || node.bin || "") + '">命令：' + esc(node.bin || "node") + '</div>' +
      '</div>' +
      '<div class="dsh-stat">' +
        '<div class="dsh-stat-top"><span class="dsh-dot ' + (keyOk ? "ok" : "warn") + '"></span><span>API Key：' + (keyOk ? "已配置" : "未配置") + '</span></div>' +
        '<div class="dsh-stat-body">' + (keyOk ? '<span class="dsh-mono">' + esc(cfg.masked_key || "") + '</span> · 来源：' + esc(srcLabel) : "请在全局配置填写或设置 DEEPSEEK_API_KEY 环境变量") + '</div>' +
        '<div class="dsh-stat-body dsh-mono">Base URL：' + esc(cfg.base_url || "（默认官方端点）") + '</div>' +
      '</div>' +
      '<div class="dsh-stat">' +
        '<div class="dsh-stat-top"><span>默认新建配置</span></div>' +
        '<div class="dsh-stat-body">模式 <b>' + esc(cfg.mode || "sdk") + '</b> · preset <b>' + esc(cfg.agent_preset || "standard") + '</b></div>' +
        '<div class="dsh-stat-body">本机 Profiles：<span class="dsh-mono">' + esc((st.profiles || []).join(", ") || "未检测到") + '</span></div>' +
        '<div class="dsh-stat-body">权限 <b>' + esc(cfg.permission_mode || "workspace-write") + '</b> · 审批 <b>' + esc(cfg.approval_policy || "never") + '</b></div>' +
        (installCmd && dsh.available ? '<div class="dsh-stat-actions"><button type="button" class="dsh-btn sm" data-dsh-act="goto-config">编辑全局配置</button></div>' : "") +
      '</div>';
  }

  // ───────────────────────── 会话列表 ─────────────────────────

  function statusBadge(sess) {
    const st = sess.running ? "running" : String(sess.status || "idle");
    const map = {
      running: ["running", "执行中"],
      idle: ["", "空闲"],
      done: ["ok", "已完成"],
      stopped: ["warn", "已停止"],
      unknown: ["err", "状态未知"],
      error: ["err", "出错"],
    };
    const pair = map[st] || ["", st];
    return '<span class="dsh-badge ' + pair[0] + '">' + esc(pair[1]) + '</span>';
  }

  function renderSessionList(force) {
    if (!sessListEl) return;
    const q = state.search.trim().toLowerCase();
    const list = state.sessions.filter((s) => {
      if (!q) return true;
      return [s.title, s.session_id, s.cwd, s.mode, s.agent_preset].some((v) => String(v || "").toLowerCase().indexOf(q) >= 0);
    });
    const sig = JSON.stringify([
      state.selectedSid,
      q,
      list.map((s) => [s.session_id, s.title, s.mode, s.permission_mode, s.agent_preset, s.status, s.running, s.needs_resume, s.turn_count, s.updated_at, s.plan_soft]),
    ]);
    if (!force && sig === state.listSig) return;
    state.listSig = sig;

    const prevScroll = sessListEl.scrollTop;
    if (!list.length) {
      sessListEl.innerHTML =
        '<div class="dsh-empty">' + (state.sessions.length ? "没有匹配的会话" : "还没有 DSH 会话<br>点击上方「+ 新建 DSH 会话」开始") + '</div>';
      return;
    }
    sessListEl.innerHTML = list.map((s) => {
      const sel = s.session_id === state.selectedSid;
      return '<div class="dsh-sess-card' + (sel ? " selected" : "") + '" data-dsh-select="' + esc(s.session_id) + '">' +
        '<div class="dsh-sc-top"><span class="dsh-sc-title">' + esc(s.title || s.session_id) + '</span>' + statusBadge(s) + '</div>' +
        '<div class="dsh-sc-meta">' +
          '<span class="dsh-badge mode">' + esc(s.mode || "sdk") + '</span>' +
          (s.mode === "sdk-preset" ? '<span class="dsh-badge">preset:' + esc(s.agent_preset || "standard") + '</span>' : "") +
          '<span class="dsh-badge">' + esc(s.permission_mode || "workspace-write") + '</span>' +
          (s.needs_resume ? '<span class="dsh-badge warn">需恢复 resume</span>' : "") +
          (s.plan_soft ? '<span class="dsh-badge warn">soft plan</span>' : "") +
        '</div>' +
        '<div class="dsh-sc-sub"><span title="' + esc(s.cwd || "") + '">' + esc(s.cwd || "") + '</span><span>' + Number(s.turn_count || 0) + ' 轮 · ' + esc(relTime(s.updated_at)) + '</span></div>' +
      '</div>';
    }).join("");
    sessListEl.scrollTop = prevScroll;
  }

  // ───────────────────────── 会话详情与内嵌聊天 ─────────────────────────

  function buildMainSkeleton(sess) {
    const sid = sess.session_id;
    mainEl.innerHTML =
      '<div class="dsh-detail-head" data-dsh-role="detail-head"></div>' +
      '<div class="dsh-appr-box" data-dsh-role="appr-box" hidden></div>' +
      '<div class="dsh-msgs" data-dsh-role="msgs"></div>' +
      '<div class="dsh-composer">' +
        '<div class="dsh-slash-bar">' +
          '<span style="font-size:11px;color:var(--muted);margin-right:2px">快捷斜杠：</span>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-cmd="/plan">/plan</button>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-cmd="/plan off">/plan off</button>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-act="fill-slash" data-cmd="/goal "> /goal 目标</button>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-cmd="/permission">/permission</button>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-cmd="/compact">/compact</button>' +
          '<button type="button" class="dsh-slash-chip" data-dsh-act="fill-slash" data-cmd="/permission read-only">/permission read-only</button>' +
        '</div>' +
        '<div class="dsh-slash-cmd">' +
          '<input type="text" class="dsh-input dsh-mono" data-dsh-role="cmd-input" placeholder="自定义斜杠命令（走 /api/dsh/command）：/plan、/goal、/permission、/compact 及中文别名" />' +
          '<button type="button" class="dsh-btn" data-dsh-act="run-cmd">执行命令</button>' +
        '</div>' +
        '<div class="dsh-input-row">' +
          '<textarea class="dsh-textarea" data-dsh-role="chat-input" placeholder="给当前 DSH 会话发送消息（Ctrl+Enter 发送；输入 /plan 等也会按模式自动分流）…"></textarea>' +
          '<div class="dsh-send-btns">' +
            '<button type="button" class="dsh-btn primary" data-dsh-act="send-msg" data-dsh-role="send-btn">发送</button>' +
            '<button type="button" class="dsh-btn" data-dsh-act="continue-main">在主聊天继续</button>' +
          '</div>' +
        '</div>' +
        '<div class="dsh-hint" data-dsh-role="composer-hint"></div>' +
      '</div>';
    state.detailSid = sid;
    state.traceSig = "";
    state.apprSig = "";
    renderDetailHead(true);
    renderMessages(true);
  }

  function renderDetailHead(force) {
    const sess = currentSession();
    const head = mainEl && mainEl.querySelector('[data-dsh-role="detail-head"]');
    if (!sess || !head) {
      if (head) head.innerHTML = "";
      return;
    }
    if (head.contains(document.activeElement) && !force && state.detailSigSid === sess.session_id) {
      // 焦点在下拉框/输入框内时不打断编辑，仅更新状态徽章区域
      const live = head.querySelector("[data-dsh-live-badges]");
      if (live) live.innerHTML = statusBadge(sess) + (sess.needs_resume ? ' <span class="dsh-badge warn">需恢复 resume</span>' : "");
      updateComposerHint(sess);
      return;
    }
    state.detailSigSid = sess.session_id;

    const m = sess.mode || "sdk";
    const curPm = sess.permission_mode || "workspace-write";
    const curAp = sess.approval_policy || "never";
    const curPreset = sess.agent_preset || "standard";
    const dsid = sess.dsh_session_id ? String(sess.dsh_session_id) : "（尚未分配）";

    head.innerHTML =
      '<div class="dsh-dh-row">' +
        '<span class="dsh-dh-title">' + esc(sess.title || sess.session_id) + '</span>' +
        '<span data-dsh-live-badges>' + statusBadge(sess) + (sess.needs_resume ? ' <span class="dsh-badge warn">需恢复 resume</span>' : "") + '</span>' +
        '<span class="dsh-spacer" style="flex:1"></span>' +
        '<button type="button" class="dsh-btn sm" data-dsh-act="resume" title="POST /api/dsh/resume：恢复落盘会话（绝不自动重发上一条 prompt）"' + (state.busyAction ? " disabled" : "") + '>恢复会话</button>' +
        '<button type="button" class="dsh-btn sm" data-dsh-act="stop" title="POST /api/dsh/stop：停止当前执行（SDK 模式会终止本地 runtime 并标记 needs_resume）">停止</button>' +
        '<button type="button" class="dsh-btn sm danger" data-dsh-act="delete">删除</button>' +
      '</div>' +
      '<div class="dsh-dh-sub">' +
        '<span>RSI 会话：<code>' + esc(sess.session_id) + '</code></span>' +
        '<span>DSH sessionId：<code>' + esc(dsid) + '</code></span>' +
        '<span>cwd：<code>' + esc(sess.cwd || "") + '</code></span>' +
        '<span>已进行 ' + Number(sess.turn_count || 0) + ' 轮 · 超时 ' + Number(sess.timeout_secs || 900) + 's</span>' +
      '</div>' +
      '<div class="dsh-quickbar">' +
        '<div class="dsh-modes-row">' +
          '<span style="font-size:11.5px;color:var(--muted)">一键切换运行模式（/mode）：</span>' +
          VALID_MODES.map((id) => '<button type="button" class="dsh-mchip' + (m === id ? " active" : "") + '" data-dsh-setmode="' + id + '"' + (state.busyAction ? " disabled" : "") + ' title="点击切换会话运行模式">' + id + '</button>').join("") +
          '<span style="font-size:11px;color:var(--muted);margin-left:auto">危险操作后或超时请优先点「恢复会话」</span>' +
        '</div>' +
        '<div class="dsh-cfg-row">' +
          '<div class="dsh-field"><select class="dsh-select" data-dsh-field="agent_preset" title="Agent Preset（sdk-preset 模式原生生效）">' +
            VALID_PRESETS.map((p) => optionHtml(p, curPreset, "preset: " + p)).join("") + '</select></div>' +
          '<div class="dsh-field"><select class="dsh-select" data-dsh-field="permission_mode" title="权限预设 permission_mode">' +
            VALID_PERMISSIONS.map((p) => optionHtml(p, curPm, "权限: " + p)).join("") + '</select></div>' +
          '<div class="dsh-field"><select class="dsh-select" data-dsh-field="approval_policy" title="审批策略 approval_policy">' +
            VALID_APPROVALS.map((a) => optionHtml(a, curAp, "审批: " + a)).join("") + '</select></div>' +
          '<div class="dsh-field"><input class="dsh-input" type="number" min="1" max="86400" data-dsh-field="timeout_secs" value="' + Number(sess.timeout_secs || 900) + '" title="超时秒数" /></div>' +
          '<button type="button" class="dsh-btn sm ink" data-dsh-act="apply-mode-fields"' + (state.busyAction ? " disabled" : "") + '>应用预设/权限</button>' +
        '</div>' +
        '<div class="dsh-mode-note">' + esc(modeHintText(m)) + '</div>' +
      '</div>';
    updateComposerHint(sess);
  }

  function modeHintText(m) {
    if (m === "sdk") return "SDK 长驻模式：走 --profile sdk，原生支持 /goal、/plan（含评审卡）、/permission、/compact；协议无 prompt 级取消，停止会终止本地 runtime 并标记需恢复（session/resume）。";
    if (m === "sdk-preset") return "SDK Preset 模式：走 --profile sdk-preset，支持全部原生斜杠与 session/resume；切换 agent_preset 会销毁旧子进程连接并在新子进程生效。";
    if (m === "acp") return "ACP 标准协议：支持 session/cancel 与工具权限请求弹窗；automation-only（无原生 /plan 评审卡、无 /goal slash 通道，/plan 在此为 soft plan 提示词约束）。";
    return "Headless 一次性 CLI：每轮以 --session-id 与 --add-dir 续跑，支持杀进程树停止；/plan 为 soft plan（非原生评审卡），/compact 不支持。切换模式后下轮自动重连并优先 session/resume。";
  }

  function updateComposerHint(sess) {
    if (!mainEl) return;
    const el = mainEl.querySelector('[data-dsh-role="composer-hint"]');
    const btn = mainEl.querySelector('[data-dsh-role="send-btn"]');
    const s = sess || currentSession();
    const busy = s && !!state.sending[s.session_id];
    if (btn) {
      btn.disabled = !!busy || !s;
      btn.textContent = busy ? "执行中…" : "发送";
    }
    if (!el || !s) return;
    if (state.sending[s.session_id]) {
      el.textContent = "本轮正在执行（已同步写入 trace，工具调用会实时显示在上方）。可点击「停止」终止；协议不会自动重发同一 prompt。";
    } else if (s.needs_resume) {
      el.textContent = "注意：该会话标记 needs_resume（子进程连接已重建或曾被停止）。下一轮会自动尝试 session/resume；也可先点「恢复会话」确认进度后再发指令。";
    } else {
      el.textContent = "内嵌对话通过 /api/chat 直达 DSH（dsh- 前缀自动路由）；点击「在主聊天继续」可切到主窗口会话车道。";
    }
  }

  function traceItemHtml(ev) {
    const type = String(ev.type || ev.kind || "");
    if (type === "user") {
      return '<div class="dsh-msg user">' + esc(ev.text != null ? ev.text : ev.message) + '</div>';
    }
    if (type === "assistant") {
      const body = ev.answer != null ? ev.answer : (ev.text != null ? ev.text : "");
      let html = '<div class="dsh-msg assistant">';
      if (ev.reasoning) {
        html += '<details class="dsh-reasoning"><summary>思考 / 推理过程（含 plan 摘要）</summary><pre>' + esc(ev.reasoning) + '</pre></details>';
      }
      html += mdRender(body);
      if (ev.elapsed_ms != null) html += '<div class="dsh-msg-meta">耗时 ' + (Number(ev.elapsed_ms) / 1000).toFixed(1) + ' s</div>';
      return html + '</div>';
    }
    if (type === "error") {
      const msg = ev.message || (ev.error && ev.error.message) || JSON.stringify(ev);
      return '<div class="dsh-msg error">执行出错：' + esc(msg) + '</div>';
    }
    return "";
  }

  function renderMessages(force) {
    const wrap = mainEl && mainEl.querySelector('[data-dsh-role="msgs"]');
    if (!wrap) return;
    const sess = currentSession();
    if (!sess) {
      wrap.innerHTML = '<div class="dsh-empty">左侧选择或新建一个 DSH 会话<br>不确定选哪种模式？点上方「模式指南」查看场景对照与一键切换</div>';
      return;
    }
    const items = state.traceCache[sess.session_id] || [];
    const sending = !!state.sending[sess.session_id];
    const sig = sess.session_id + "|" + sending + "|" + JSON.stringify(items.map((ev) => [ev.type || ev.kind, ev.text, ev.answer, ev.message, ev.name, ev.id, ev.ok, ev.result_truncated, ev.ms, ev.elapsed_ms, ev.reasoning && ev.reasoning.length]));
    if (!force && sig === state.traceSig) return;
    state.traceSig = sig;

    // 将 tool_result 合并进对应的 tool_call 卡片
    const cards = [];
    const toolIndex = {};
    for (const ev of items) {
      const type = String(ev.type || ev.kind || "");
      if (type === "tool_call") {
        const key = String(ev.id || "");
        const idx = cards.length;
        if (key) toolIndex[key] = idx;
        cards.push({ kind: "tool", ev, result: null });
      } else if (type === "tool_result") {
        const key = String(ev.id || "");
        if (key && Object.prototype.hasOwnProperty.call(toolIndex, key)) {
          cards[toolIndex[key]].result = ev;
        } else {
          cards.push({ kind: "tool", ev: { name: ev.name, args: null }, result: ev });
        }
      } else {
        const h = traceItemHtml(ev);
        if (h) cards.push({ kind: "html", html: h });
      }
    }

    let html = "";
    if (!cards.length && !sending) {
      html += '<div class="dsh-empty">会话已就绪（' + esc(sess.mode) + ' 模式）<br>发送第一条指令开始工作；支持斜杠命令与工具权限审批。</div>';
    }
    for (const c of cards) {
      if (c.kind === "html") { html += c.html; continue; }
      const ev = c.ev;
      const r = c.result;
      let s = '<div class="dsh-tool"><div class="dsh-tool-head">' +
        '<span class="dsh-tool-name">⚙ ' + esc(ev.name || "tool") + '</span>' +
        (r ? '<span class="dsh-badge ' + (r.ok ? "ok" : "err") + '">' + (r.ok ? "成功" : "失败") + '</span>' : '<span class="dsh-badge">执行中…</span>') +
        (r && r.ms ? '<span>' + Number(r.ms) + ' ms</span>' : "") +
        '</div>';
      const hasArgs = ev.args && !(typeof ev.args === "object" && !Object.keys(ev.args).length);
      if (hasArgs || (r && r.result_truncated)) {
        s += '<details><summary>参数与结果详情</summary>';
        if (hasArgs) s += '<pre>' + esc(typeof ev.args === "string" ? ev.args : JSON.stringify(ev.args, null, 2)) + '</pre>';
        if (r && r.result_truncated) s += '<pre>' + esc(r.result_truncated) + '</pre>';
        s += '</details>';
      }
      s += '</div>';
      html += s;
    }
    if (sending) html += '<div class="dsh-typing">DSH 正在执行本轮任务…（如需中断请点击右上角「停止」）</div>';

    const prevBottom = wrap.scrollHeight - wrap.scrollTop - wrap.clientHeight;
    const nearBottom = prevBottom < 140;
    wrap.innerHTML = html;
    if (nearBottom || force) wrap.scrollTop = wrap.scrollHeight;
  }

  // ───────────────────────── 内嵌审批 ─────────────────────────

  function renderApprovals(force) {
    if (!mainEl) return;
    const box = mainEl.querySelector('[data-dsh-role="appr-box"]');
    if (!box) return;
    const items = state.apprItems.filter((it) => it && it.session_id === state.selectedSid);
    const sig = state.selectedSid + "|" + JSON.stringify(items.map((it) => [it.id, it.title, it.options, state.apprBusy[it.id] ? 1 : 0]));
    if (!force && sig === state.apprSig) return;
    state.apprSig = sig;
    box.hidden = items.length === 0;
    if (!items.length) { box.innerHTML = ""; return; }

    box.innerHTML = items.map((it) => {
      const id = String(it.id);
      const busy = !!state.apprBusy[id];
      const opts = Array.isArray(it.options) ? it.options : [];
      const isQuestion = it.kind === "user_question";
      let html = '<div class="dsh-appr-card">' +
        '<div class="dsh-appr-title">' + esc(it.kind === "permission" ? "[权限审批] " : it.kind === "user_question" ? "[Agent 提问] " : "[审批] ") + esc(it.title || "") + '</div>';
      if (it.detail && typeof it.detail === "object") {
        const raw = JSON.stringify(it.detail, null, 2);
        if (raw && raw.length > 4) html += '<details class="dsh-appr-detail"><summary>请求参数详情</summary><pre>' + esc(raw.slice(0, 6000)) + '</pre></details>';
      }
      if (opts.length) {
        html += '<div class="dsh-appr-opts">' + opts.map((o) => {
          const oid = o && typeof o === "object" ? (o.id != null ? o.id : o.label) : o;
          const lab = o && typeof o === "object" ? (o.label != null ? o.label : o.id) : o;
          if (oid == null) return "";
          return '<button type="button" class="dsh-btn sm" data-dsh-appr-opt="' + esc(oid) + '" data-dsh-appr-id="' + esc(id) + '"' + (busy ? " disabled" : "") + '>' + esc(lab) + '</button>';
        }).join("") + '</div>';
      }
      const val = state.customAppr[id] != null ? state.customAppr[id] : "";
      html += '<div class="dsh-appr-custom">' +
        '<input type="text" class="dsh-input" data-dsh-appr-text="' + esc(id) + '" value="' + esc(val) + '" placeholder="' + (isQuestion ? "输入回答…" : "自定义回复（可选）…") + '" />' +
        '<button type="button" class="dsh-btn sm primary" data-dsh-appr-send="' + esc(id) + '"' + (busy ? " disabled" : "") + '>提交</button>' +
        '<button type="button" class="dsh-btn sm danger" data-dsh-appr-dismiss="' + esc(id) + '"' + (busy ? " disabled" : "") + '>拒绝/取消</button>' +
        '</div></div>';
      return html;
    }).join("");
  }

  async function submitApproval(id, answer, dismiss) {
    if (!id || state.apprBusy[id]) return;
    state.apprBusy[id] = true;
    renderApprovals(true);
    try {
      const r = await fetch("/api/approvals/answer", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id, answer: answer == null ? "" : String(answer), dismiss: !!dismiss }),
      });
      if (!(r.ok || r.status === 202)) throw new Error("HTTP " + r.status);
      state.apprItems = state.apprItems.filter((it) => String(it.id) !== String(id));
      delete state.customAppr[id];
      toast(dismiss ? "已拒绝 / 取消该请求" : "已提交审批回复");
      try { if (typeof window.RSI_RefreshNeedsBadge === "function") window.RSI_RefreshNeedsBadge(); } catch (_) {}
    } catch (e) {
      toast("审批回复失败：" + (e && e.message ? e.message : e), true);
    } finally {
      delete state.apprBusy[id];
      state.apprSig = "";
      renderApprovals(true);
      setTimeout(() => { if (state.open) loadApprovals(true); }, 600);
    }
  }

  // ───────────────────────── 数据加载 ─────────────────────────

  async function loadStatus() {
    if (state.statusLoading) return;
    state.statusLoading = true;
    renderStatus();
    try {
      const r = await api("/api/dsh/status", "GET");
      if (r.ok) {
        state.status = r.data;
        if (r.data.config) {
          state.config = r.data.config;
          if (!newFormEl.dataset.touched) applyConfigDefaultsToNewForm();
        }
      } else {
        banner(errText(r.data, r.status), true);
      }
    } finally {
      state.statusLoading = false;
      renderStatus();
      if (state.tab === "guide") renderGuide();
    }
  }

  async function loadConfig(silent) {
    const r = await api("/api/dsh/config", "GET");
    if (r.ok && r.data.config) {
      state.config = r.data.config;
      renderConfigForm();
      if (!newFormEl.dataset.touched) applyConfigDefaultsToNewForm();
      return true;
    }
    if (!silent) banner(errText(r.data, r.status), true);
    return false;
  }

  async function loadSessions(silent) {
    const r = await api("/api/dsh/sessions", "GET");
    if (!r.ok) {
      if (!silent) banner(errText(r.data, r.status), true);
      return;
    }
    state.sessions = Array.isArray(r.data.sessions) ? r.data.sessions : [];
    if (r.data.workspace) state.workspace = r.data.workspace;
    if (!state.selectedSid || !state.sessions.some((s) => s.session_id === state.selectedSid)) {
      state.selectedSid = state.sessions.length ? state.sessions[0].session_id : "";
    }
    const cur = currentSession();
    if (state.selectedSid !== state.detailSid) {
      if (cur && mainEl) buildMainSkeleton(cur);
      else if (!cur && mainEl) {
        mainEl.innerHTML = '<div class="dsh-msgs" data-dsh-role="msgs"><div class="dsh-empty">左侧选择或新建一个 DSH 会话<br>也可以到「模式指南」按场景挑选并一键创建</div></div>';
        state.detailSid = "";
      }
    } else if (cur) {
      renderDetailHead(false);
      renderMessages(false);
    }
    renderSessionList(false);
  }

  async function loadTrace(sid, silent) {
    if (!sid) return;
    const r = await api("/api/trace?session=" + encodeURIComponent(sid) + "&limit=400", "GET");
    if (r.ok) {
      state.traceCache[sid] = Array.isArray(r.data.items) ? r.data.items : [];
      if (state.selectedSid === sid) renderMessages(false);
    } else if (!silent) {
      banner("加载消息流水失败：" + errText(r.data, r.status), true);
    }
  }

  async function loadApprovals(silent) {
    if (!state.selectedSid) {
      state.apprItems = [];
      renderApprovals(false);
      return;
    }
    const r = await api("/api/approvals?session=" + encodeURIComponent(state.selectedSid), "GET");
    if (r.ok) {
      state.apprItems = Array.isArray(r.data.items) ? r.data.items : [];
      renderApprovals(false);
    } else if (!silent) {
      // 静默忽略单次审批轮询失败，避免闪烁报错
    }
  }

  // ───────────────────────── 模式指南 ─────────────────────────

  function modeExtraLimits(id) {
    if (id === "headless") return "限制：不支持原生斜杠通道（/compact 不可用；/plan 为 soft plan 约束；/goal 为 prompt 包装）；协议内无 prompt 取消，停止=杀进程树；agent_preset 主要按 profile 默认运行。";
    if (id === "acp") return "限制：automation-only，不支持原生 Plan 评审卡、不支持 /goal slash 通道与 additionalDirectories；不支持 /compact；权限变更通过会话字段生效。";
    if (id === "sdk") return "限制：固定 --profile sdk（不在此模式切换 agent preset）；协议无 prompt cancel / session close，超时/停止会杀掉本地 runtime，状态变 unknown 且 needs_resume=true，需 session/resume 恢复，绝不自动重发 prompt。";
    return "限制：agent_preset 切换会销毁旧连接并在新子进程生效（优先 session/resume）；协议同样无 prompt 级 cancel / close，超时绝不自动重发。";
  }

  function renderGuide() {
    if (!guideEl) return;
    const modes = modeCatalog();
    const perms = permCatalog();
    const presets = presetCatalog();
    const cur = currentSession();

    guideEl.innerHTML =
      '<div class="dsh-guide-intro">' +
        '<b>一句话结论：</b>DeepSeek Harness 在本后端中有 <b>4 种运行模式（mode）</b>——它决定的是「进程与协议怎么跑」；' +
        '<b>Agent Preset</b> 决定「agent 用什么行为风格/工具面」；<b>权限预设（permission_mode）与审批策略（approval_policy）</b> 决定「能改什么、何时弹窗问你」；' +
        '<b>Plan / Goal / Compact</b> 则是「斜杠命令 / 执行约束」，不是运行模式。' +
        '<div class="dsh-mini-grid" style="margin-top:10px">' +
          '<div class="dsh-mini-card"><div class="dsh-mini-title">只想跑一次性脚本 / CI / 批处理？</div><div class="dsh-mini-body">选 <b>headless</b>：启动快、NDJSON 输出契约简单、无长驻进程。</div><div style="margin-top:7px"><button type="button" class="dsh-btn sm primary" data-dsh-use-new="headless">用 headless 新建</button></div></div>' +
          '<div class="dsh-mini-card"><div class="dsh-mini-title">复杂编码 + 工具权限弹窗 + 能取消？</div><div class="dsh-mini-body">要标准协议内取消选 <b>acp</b>；要原生 /plan /compact 等斜杠选 <b>sdk</b>。</div><div style="margin-top:7px;display:flex;gap:6px;flex-wrap:wrap"><button type="button" class="dsh-btn sm" data-dsh-use-new="acp" data-pm="workspace-write" data-ap="ask">acp + 审批弹窗</button><button type="button" class="dsh-btn sm" data-dsh-use-new="sdk">sdk 长驻编码</button></div></div>' +
          '<div class="dsh-mini-card"><div class="dsh-mini-title">要指定 preset 或复用团队配置？</div><div class="dsh-mini-body">选 <b>sdk-preset</b>：原生按 --agent-preset 切换 standard/ptc/minimal/cordis/chat，并可配 preset_args。</div><div style="margin-top:7px"><button type="button" class="dsh-btn sm primary" data-dsh-use-new="sdk-preset">用 sdk-preset 新建</button></div></div>' +
        '</div>' +
      '</div>' +

      '<div class="dsh-guide-sec-title">一、4 种运行模式（Runtime Mode）对照表</div>' +
      '<div class="dsh-guide-sec-desc">切换会话模式通过 <code>POST /api/dsh/mode</code> 保存；模式/预设/权限变化会销毁旧子进程连接，下轮自动重连并优先 session/resume（不会重发上一 prompt）。</div>' +
      '<div class="dsh-table-wrap" style="margin-bottom:14px"><table class="dsh-table">' +
        '<thead><tr><th>运行模式</th><th>协议与进程</th><th>原生斜杠</th><th>Plan 评审卡</th><th>协议内取消</th><th>典型场景与核心限制</th><th>一键使用</th></tr></thead><tbody>' +
        modes.map((m) => {
          const proto = m.id === "headless" ? "一次性 CLI 子进程<br><code>--json</code> NDJSON" :
            m.id === "acp" ? "长驻 RPC 子进程<br>ACP 标准协议" : "长驻 RPC 子进程<br>SDK 协议（--profile sdk" + (m.id === "sdk-preset" ? "-preset" : "") + "）";
          return '<tr>' +
            '<td><b>' + esc(m.id) + '</b><br><span style="color:var(--muted);font-size:11px">' + esc(m.name) + '</span></td>' +
            '<td>' + proto + '</td>' +
            '<td>' + (m.supports_slash ? '<span class="dsh-badge ok">支持</span>' : '<span class="dsh-badge">不支持原生通道</span>') + '</td>' +
            '<td>' + (m.supports_plan_card ? '<span class="dsh-badge ok">原生支持</span>' : '<span class="dsh-badge">仅 soft plan</span>') + '</td>' +
            '<td>' + (m.supports_cancel ? '<span class="dsh-badge ok">支持 session/cancel</span>' : '<span class="dsh-badge warn">无协议取消</span>') + '</td>' +
            '<td>' + esc(m.scenarios || "") + '<br><span style="color:var(--warn)">' + esc(modeExtraLimits(m.id)) + '</span></td>' +
            '<td style="white-space:nowrap">' +
              '<button type="button" class="dsh-btn sm primary" data-dsh-use-new="' + esc(m.id) + '">新建会话</button> ' +
              (cur ? '<button type="button" class="dsh-btn sm" data-dsh-use-cur="' + esc(m.id) + '" title="将当前选中会话 ' + esc(cur.session_id) + ' 切换到此模式">应用到当前会话</button>' : "") +
            '</td></tr>';
        }).join("") +
      '</tbody></table></div>' +

      '<div class="dsh-mode-grid">' +
        modes.map((m) =>
          '<div class="dsh-mode-card">' +
            '<div class="dsh-mode-card-head"><span class="dsh-mode-card-title">' + esc(m.name) + '</span><span class="dsh-badge mode">' + esc(m.id) + '</span></div>' +
            '<div class="dsh-mode-card-summary">' + esc(m.summary || "") + '</div>' +
            '<div class="dsh-mode-card-scen"><b>适用场景：</b>' + esc(m.scenarios || "") + '</div>' +
            '<div class="dsh-mode-card-scen" style="color:var(--muted)"><b>限制边界：</b>' + esc(modeExtraLimits(m.id)) + '</div>' +
            '<div class="dsh-mode-card-acts">' +
              '<button type="button" class="dsh-btn sm primary" data-dsh-use-new="' + esc(m.id) + '">以此模式新建会话</button>' +
              (cur ? '<button type="button" class="dsh-btn sm" data-dsh-use-cur="' + esc(m.id) + '">当前会话切换为 ' + esc(m.id) + '</button>' : '') +
            '</div>' +
          '</div>'
        ).join("") +
      '</div>' +

      '<div class="dsh-guide-sec-title">二、Agent Preset（Agent 行为预设）≠ 运行模式</div>' +
      '<div class="dsh-guide-sec-desc">preset 通过启动参数影响 agent 的工具集/行为风格，不改变底层协议。后端启动规则：<code>sdk</code> 固定 <code>--profile sdk</code>；<code>sdk-preset</code> 使用 <code>--profile sdk-preset</code> 并按 <code>preset_flag</code>（默认 <code>--agent-preset</code>）传入 preset；<code>acp</code> 固定 <code>--profile acp</code>（可用全局 <code>acp_args</code> 覆盖）；<code>headless</code> 附加 preset 参数但主要按 profile 默认 preset 运行。因此 <b>ptc / minimal / cordis / chat 推荐在 sdk-preset 模式使用</b>。</div>' +
      '<div class="dsh-mini-grid">' +
        presets.map((p) =>
          '<div class="dsh-mini-card"><div class="dsh-mini-title"><span class="dsh-mono">' + esc(p.id) + '</span>' +
            '<button type="button" class="dsh-btn sm" data-dsh-use-new="sdk-preset" data-preset="' + esc(p.id) + '">sdk-preset + ' + esc(p.id) + '</button></div>' +
            '<div class="dsh-mini-body">' + esc(p.description || "") + '</div></div>'
        ).join("") +
      '</div>' +

      '<div class="dsh-guide-sec-title">三、权限预设（permission_mode）与审批策略（approval_policy）</div>' +
      '<div class="dsh-guide-sec-desc">两者与运行模式正交，可在会话详情中随时通过「应用预设/权限」修改（/mode 接口）。注意后端安全逻辑：当 <code>approval_policy=never</code> 且 <code>permission_mode != danger-full-access</code> 时，SDK 的 <code>approval/request</code> 与 ACP 的权限请求会自动放行；若为 <code>danger-full-access</code> 或 <code>approval_policy=ask</code>，则会弹出审批卡片（ACP 在 ask 下走 session/request_permission）。全局开关 <code>auto_approve</code> 开启后也会自动放行 RPC 审批请求。</div>' +
      '<div class="dsh-mini-grid">' +
        perms.map((p) =>
          '<div class="dsh-mini-card" style="' + (p.danger ? "border-color:rgba(201,79,79,.45)" : "") + '">' +
            '<div class="dsh-mini-title"><span>' + esc(p.name || p.id) + '</span><button type="button" class="dsh-btn sm" data-dsh-use-new="sdk" data-pm="' + esc(p.id) + '">用此权限新建</button></div>' +
            '<div class="dsh-mini-body">' + esc(p.description || "") + '</div></div>'
        ).join("") +
        '<div class="dsh-mini-card"><div class="dsh-mini-title">approval_policy：never vs ask</div>' +
          '<div class="dsh-mini-body"><b>never</b>：不向用户询问审批（非高危权限自动允许一次），适合无人值守与自动化。<br><b>ask</b>：工具权限请求进入宿主「待处理审批」，在本面板内嵌卡片或全局审批中心手动选择「允许/拒绝」。<br>二者均可与 4 种运行模式任意组合。</div></div>' +
      '</div>' +

      '<div class="dsh-guide-sec-title">四、Plan / Goal / Compact：是斜杠命令与执行约束，不是运行模式</div>' +
      '<div class="dsh-table-wrap"><table class="dsh-table">' +
        '<thead><tr><th>能力 / 写法</th><th>sdk / sdk-preset</th><th>headless / acp</th><th>本质与说明</th></tr></thead><tbody>' +
          '<tr><td><b>Plan 原生评审卡</b><br><code>/plan</code></td><td><span class="dsh-badge ok">原生支持</span> DSH 原生 plan 流程与评审卡</td><td><span class="dsh-badge warn">soft plan</span> 非原生评审卡</td><td>sdk/sdk-preset 的 <code>supports_plan_card=true</code>；headless/acp 下后端把消息转成「[计划约束 / Soft Plan] 先给出分步计划再执行」的 prompt 前缀，并记录 <code>plan_soft</code> 会话标记。</td></tr>' +
          '<tr><td><b>Soft plan 开关</b><br><code>/plan</code> / <code>/plan off</code></td><td>走原生 /plan slash</td><td>仅发 <code>/plan</code> 切换 soft plan 开关；<code>/plan off</code> 关闭；<code>/plan 任务内容</code> 立即带计划约束执行</td><td>headless/acp 下纯本地回复切换开关时不会启动任务；发送普通消息时若 <code>plan_soft=true</code> 会自动附带计划约束。</td></tr>' +
          '<tr><td><b>Goal 目标</b><br><code>/goal 目标描述</code></td><td><span class="dsh-badge ok">原生 slash</span> 进入 session/query</td><td><span class="dsh-badge">包装为目标 prompt</span></td><td>headless/acp 无原生 /goal slash 通道（ACP 为 automation-only），后端会把目标包装为「请围绕以下目标持续推进并汇报结果」发送；空 <code>/goal</code> 仅返回说明。</td></tr>' +
          '<tr><td><b>压缩上下文</b><br><code>/compact</code></td><td><span class="dsh-badge ok">原生支持</span></td><td><span class="dsh-badge err">不支持（报错提示）</span></td><td>headless 可新建会话获得干净上下文；ACP 为 automation-only 不支持该 slash。</td></tr>' +
          '<tr><td><b>权限切换命令</b><br><code>/permission workspace-write</code></td><td><span class="dsh-badge ok">原生 + 更新会话字段</span></td><td><span class="dsh-badge">宿主更新后续轮次权限字段</span></td><td>仅接受 read-only / workspace-write / danger-full-access；非法值会在 /command 入口直接 400 拒绝。支持中文别名 <code>/权限</code>、<code>/计划</code>、<code>/目标</code>、<code>/压缩</code>。</td></tr>' +
        '</tbody></table></div>' +

      '<div class="dsh-guide-sec-title">五、典型场景一键配方</div>' +
      '<div class="dsh-scen-grid">' +
        '<div class="dsh-scen-card"><div class="dsh-scen-title">快速一次性脚本任务 / 批处理 / 定时任务</div><div class="dsh-scen-body">推荐 <b>headless</b> + workspace-write + approval_policy=never。每轮通过 --session-id 续跑、自动重传 --add-dir；无人值守不等审批。若需高危权限请确认仅在隔离环境使用。</div><button type="button" class="dsh-btn sm primary" data-dsh-use-new="headless" data-pm="workspace-write" data-ap="never">一键使用此配方</button></div>' +
        '<div class="dsh-scen-card"><div class="dsh-scen-title">需要细粒度工具交互审批与协议内取消的复杂编码</div><div class="dsh-scen-body">推荐 <b>acp</b> + workspace-write + approval_policy=ask。ACP 支持 session/cancel（点「停止」会发送 session/cancel 并终止子进程）与标准权限弹窗。</div><button type="button" class="dsh-btn sm primary" data-dsh-use-new="acp" data-pm="workspace-write" data-ap="ask">一键使用此配方</button></div>' +
        '<div class="dsh-scen-card"><div class="dsh-scen-title">长驻多轮编码会话，频繁使用 /plan、/goal、/compact</div><div class="dsh-scen-body">推荐 <b>sdk</b>（默认 profile）+ workspace-write。完整 session/query、session/resume、session/wait 生命周期与原生斜杠能力。</div><button type="button" class="dsh-btn sm primary" data-dsh-use-new="sdk" data-pm="workspace-write">一键使用此配方</button></div>' +
        '<div class="dsh-scen-card"><div class="dsh-scen-title">指定 profile / preset 复用团队配置（如 PTC、极简或纯对话）</div><div class="dsh-scen-body">推荐 <b>sdk-preset</b> + 选择对应 agent_preset。团队官方参数可在「全局配置」的 <code>preset_args</code>（按 preset 名称配置额外参数对象）与 <code>preset_flag</code> 中统一复用；也可通过 <code>extra_args</code> 追加公共启动参数。</div><button type="button" class="dsh-btn sm primary" data-dsh-use-new="sdk-preset" data-preset="ptc">一键使用（preset 可换）</button></div>' +
      '</div>';
  }

  // ───────────────────────── 全局配置 ─────────────────────────

  function renderConfigForm(force) {
    if (!configEl) return;
    if (!force && configEl.contains(document.activeElement)) return;
    const c = state.config || {};
    const apiKeyText = c.has_api_key ? ("已配置 " + (c.masked_key || "") + "（来源：" + (c.key_source || "") + "）；输入新值可覆盖") : "输入 DeepSeek API Key（sk-...）";

    configEl.innerHTML =
      '<div class="dsh-cfg-card"><h3>启动器与运行时路径</h3>' +
        '<div class="dsh-cfg-grid">' +
          '<div class="dsh-field"><label class="dsh-label">dsh_bin（直接指定 dsh 可执行文件路径，优先）</label><input class="dsh-input dsh-mono" name="dsh_bin" value="' + esc(c.dsh_bin || "") + '" placeholder="留空自动查找 PATH 中的 dsh / dsh.cmd" /></div>' +
          '<div class="dsh-field"><label class="dsh-label">dsh_entry（未配 dsh_bin 时：用 node 执行此 JS 入口）</label><input class="dsh-input dsh-mono" name="dsh_entry" value="' + esc(c.dsh_entry || "") + '" placeholder="例如 .../dsh/bin/dsh.js" /></div>' +
          '<div class="dsh-field"><label class="dsh-label">node_bin（Node 命令或绝对路径，需 ≥ 24.22.3）</label><input class="dsh-input dsh-mono" name="node_bin" value="' + esc(c.node_bin || "node") + '" /></div>' +
        '</div>' +
      '</div>' +

      '<div class="dsh-cfg-card"><h3>默认运行参数（新建会话时的默认值）</h3>' +
        '<div class="dsh-cfg-grid">' +
          '<div class="dsh-field"><label class="dsh-label">默认运行模式 mode</label><select class="dsh-select" name="mode">' + VALID_MODES.map((m) => optionHtml(m, c.mode || "sdk")).join("") + '</select></div>' +
          '<div class="dsh-field"><label class="dsh-label">默认 Agent Preset</label><select class="dsh-select" name="agent_preset">' + VALID_PRESETS.map((p) => optionHtml(p, c.agent_preset || "standard")).join("") + '</select></div>' +
          '<div class="dsh-field"><label class="dsh-label">超时时间 timeout_secs（秒）</label><input class="dsh-input" type="number" min="1" max="86400" name="timeout_secs" value="' + Number(c.timeout_secs || 900) + '" /></div>' +
          '<div class="dsh-field"><label class="dsh-label">默认权限 permission_mode</label><select class="dsh-select" name="permission_mode">' + VALID_PERMISSIONS.map((p) => optionHtml(p, c.permission_mode || "workspace-write")).join("") + '</select></div>' +
          '<div class="dsh-field"><label class="dsh-label">默认审批策略 approval_policy</label><select class="dsh-select" name="approval_policy">' + VALID_APPROVALS.map((a) => optionHtml(a, c.approval_policy || "never", a === "never" ? "never（不询问，非高危自动允许）" : "ask（弹窗询问）")).join("") + '</select></div>' +
          '<div class="dsh-field"><label class="dsh-label">preset_flag（指定 preset 的 CLI 参数名）</label><input class="dsh-input dsh-mono" name="preset_flag" value="' + esc(c.preset_flag || "--agent-preset") + '" /></div>' +
        '</div>' +
      '</div>' +

      '<div class="dsh-cfg-card"><h3>模型接入与 API Key（密钥脱敏存储，永不回显原文）</h3>' +
        '<div class="dsh-cfg-grid-2">' +
          '<div class="dsh-field"><label class="dsh-label">base_url（可选自定义 DeepSeek API 地址）</label><input class="dsh-input dsh-mono" name="base_url" value="' + esc(c.base_url || "") + '" placeholder="留空使用 DEEPSEEK_BASE_URL 或官方默认" /></div>' +
          '<div class="dsh-field"><label class="dsh-label">api_key（当前：' + esc(c.has_api_key ? c.masked_key || "已配置" : "未配置") + '）</label>' +
            '<div style="display:flex;gap:6px"><input type="password" class="dsh-input dsh-mono" name="api_key" placeholder="' + esc(apiKeyText) + '" autocomplete="off" /><label class="dsh-check" style="white-space:nowrap"><input type="checkbox" name="clear_api_key" />清除已存 Key</label></div>' +
            '<div class="dsh-hint">留空且不勾选清除 = 保持原密钥不变。环境变量 DEEPSEEK_API_KEY 始终作为后备来源。</div></div>' +
        '</div>' +
      '</div>' +

      '<div class="dsh-cfg-card"><h3>高级行为与参数</h3>' +
        '<div class="dsh-cfg-checks">' +
          '<label class="dsh-check"><input type="checkbox" name="isolate_dsh_home" ' + (c.isolate_dsh_home !== false ? "checked" : "") + ' />为每个会话隔离 DSH_HOME</label>' +
          '<label class="dsh-check"><input type="checkbox" name="prompt_arg" ' + (c.prompt_arg ? "checked" : "") + ' />headless 以命令行参数传 prompt（默认走 stdin）</label>' +
          '<label class="dsh-check"><input type="checkbox" name="auto_approve" ' + (c.auto_approve ? "checked" : "") + ' />auto_approve：自动批准所有 RPC approval/request</label>' +
        '</div>' +
        '<div class="dsh-cfg-grid" style="margin-top:12px">' +
          '<div class="dsh-field"><label class="dsh-label">extra_args（追加公共参数，每行一项）</label><textarea class="dsh-textarea dsh-mono" name="extra_args" rows="3">' + esc(arrToLines(c.extra_args)) + '</textarea></div>' +
          '<div class="dsh-field"><label class="dsh-label">add_dirs（额外 --add-dir 目录，每行一项）</label><textarea class="dsh-textarea dsh-mono" name="add_dirs" rows="3">' + esc(arrToLines(c.add_dirs)) + '</textarea></div>' +
          '<div class="dsh-field"><label class="dsh-label">acp_args（非空则覆盖 ACP 默认 --profile acp）</label><textarea class="dsh-textarea dsh-mono" name="acp_args" rows="3">' + esc(arrToLines(c.acp_args)) + '</textarea></div>' +
          '<div class="dsh-field full" style="grid-column:1/-1"><label class="dsh-label">preset_args（JSON：按 preset 名映射额外参数数组，例如 {"ptc":["--foo","bar"]}；或全局参数数组）</label><textarea class="dsh-textarea dsh-mono" name="preset_args" rows="2">' + esc(JSON.stringify(c.preset_args || {}, null, 2)) + '</textarea></div>' +
        '</div>' +
      '</div>' +

      '<div style="display:flex;gap:8px;align-items:center;margin-bottom:20px">' +
        '<button type="submit" class="dsh-btn primary" data-dsh-role="save-cfg-btn">保存全局配置</button>' +
        '<button type="button" class="dsh-btn" data-dsh-act="reload-config">放弃修改并重新加载</button>' +
        '<span style="font-size:11.5px;color:var(--muted)">保存接口：POST /api/dsh/config（部分字段更新，保存后自动重新自检环境）</span>' +
      '</div>';
  }

  function applyConfigDefaultsToNewForm() {
    if (!newFormEl) return;
    const c = state.config || {};
    const set = (name, val) => { const el = newFormEl.elements[name]; if (el && val != null) el.value = val; };
    set("mode", c.mode || "sdk");
    set("agent_preset", c.agent_preset || "standard");
    set("permission_mode", c.permission_mode || "workspace-write");
    set("approval_policy", c.approval_policy || "never");
    set("timeout_secs", c.timeout_secs || 900);
    const cwdEl = newFormEl.elements["cwd"];
    if (cwdEl && !cwdEl.value) cwdEl.value = state.workspace || (state.status && state.status.workspace) || "";
  }

  function openNewForm(presetOpts) {
    state.showNew = true;
    newFormEl.hidden = false;
    applyConfigDefaultsToNewForm();
    const o = presetOpts || {};
    if (o.mode && VALID_MODES.includes(o.mode)) newFormEl.elements["mode"].value = o.mode;
    if (o.preset && VALID_PRESETS.includes(o.preset)) newFormEl.elements["agent_preset"].value = o.preset;
    if (o.permission_mode && VALID_PERMISSIONS.includes(o.permission_mode)) newFormEl.elements["permission_mode"].value = o.permission_mode;
    if (o.approval_policy && VALID_APPROVALS.includes(o.approval_policy)) newFormEl.elements["approval_policy"].value = o.approval_policy;
    if (!newFormEl.elements["cwd"].value) newFormEl.elements["cwd"].value = state.workspace || "";
    newFormEl.dataset.touched = "1";
    setTimeout(() => { try { newFormEl.elements["prompt"].focus(); } catch (_) {} }, 30);
  }

  async function submitCreateForm(form) {
    const fd = new FormData(form);
    const pm = String(fd.get("permission_mode") || "workspace-write");
    const doCreate = async (confirmDanger) => {
      const body = {
        mode: String(fd.get("mode") || "sdk"),
        agent_preset: String(fd.get("agent_preset") || "standard"),
        permission_mode: pm,
        approval_policy: String(fd.get("approval_policy") || "never"),
        cwd: String(fd.get("cwd") || "").trim(),
        timeout_secs: Number(fd.get("timeout_secs")) || 900,
        add_dirs: linesToArr(fd.get("add_dirs")),
      };
      const title = String(fd.get("title") || "").trim();
      const prompt = String(fd.get("prompt") || "").trim();
      if (title) body.title = title;
      if (prompt) body.prompt = prompt;
      if (confirmDanger) body.confirm_danger = true;

      if (!body.cwd) { banner("请填写工作目录 cwd", true); return; }
      state.busyAction = true;
      const btn = form.querySelector('[data-dsh-role="create-submit"]');
      if (btn) { btn.disabled = true; btn.textContent = "创建中…"; }
      try {
        const r = await api("/api/dsh/session/new", "POST", body);
        if (!r.ok) {
          banner("新建会话失败：" + errText(r.data, r.status), true);
          return;
        }
        banner(r.data.warning ? ("已创建，但注意：" + r.data.warning) : (prompt ? "会话已创建，首条指令正在后台执行…" : "会话已创建"));
        state.showNew = false;
        newFormEl.hidden = true;
        delete newFormEl.dataset.touched;
        newFormEl.reset();
        form.elements["cwd"].value = body.cwd;
        state.tab = "chat";
        await loadSessions(true);
        if (r.data.session_id) {
          state.selectedSid = r.data.session_id;
          await loadSessions(true);
          await loadTrace(state.selectedSid, true);
          if (prompt) pollBackgroundTurn(state.selectedSid);
        }
        renderTabs();
      } finally {
        state.busyAction = false;
        if (btn) { btn.disabled = false; btn.textContent = "创建会话"; }
      }
    };

    if (pm === "danger-full-access") {
      confirmDialog({
        title: "确认使用 danger-full-access 高危权限？",
        body: "danger-full-access 会放开文件与系统访问限制。\n请确认工作目录与任务来源可信，最好在隔离环境/容器中运行。\n\n确认后将携带 confirm_danger=true 创建会话。",
        confirmText: "确认高危权限并创建",
        danger: true,
        onOk: () => doCreate(true),
      });
    } else {
      await doCreate(false);
    }
  }

  function pollBackgroundTurn(sid) {
    // 首条 prompt 由后端 tokio::spawn 后台执行，轮询 trace 与会话直到不在 running
    let ticks = 0;
    const check = async () => {
      if (!state.open || ticks++ > 240) return;
      await loadSessions(true);
      if (state.selectedSid === sid) {
        await loadTrace(sid, true);
        await loadApprovals(true);
      }
      const s = state.sessions.find((x) => x.session_id === sid);
      if (s && (s.running || s.status === "running") && ticks < 240) {
        const t = setTimeout(check, 2000);
        state.timers.push(t);
      }
    };
    const t = setTimeout(check, 800);
    state.timers.push(t);
  }

  // ───────────────────────── 动作 ─────────────────────────

  async function postSessionAction(path, body, successPrefix) {
    if (state.busyAction) return null;
    state.busyAction = true;
    renderDetailHead(true);
    try {
      const r = await api(path, "POST", body);
      if (!r.ok) {
        banner((successPrefix || "操作") + "失败：" + errText(r.data, r.status), true);
        return r.data;
      }
      if (r.data.note) banner(r.data.note);
      else if (r.data.message) banner(r.data.message);
      else banner((successPrefix || "操作") + "成功");
      return r.data;
    } finally {
      state.busyAction = false;
      await loadSessions(true);
      renderDetailHead(true);
      updateComposerHint(currentSession());
    }
  }

  async function changeSessionMode(patch) {
    const sid = state.selectedSid;
    if (!sid) return;
    await postSessionAction("/api/dsh/mode", Object.assign({ session_id: sid }, patch), "切换");
  }

  async function switchCurrentMode(mode, extra) {
    const sid = state.selectedSid;
    if (!sid || !mode) return;
    const patch = Object.assign({ mode }, extra || {});
    if (patch.permission_mode === "danger-full-access") {
      confirmDialog({
        title: "确认为当前会话开启 danger-full-access？",
        body: "高危权限将允许 DSH 读写并执行系统级操作，请确认环境已隔离。",
        confirmText: "确认切换并开启",
        danger: true,
        onOk: () => changeSessionMode(patch),
      });
      return;
    }
    await changeSessionMode(patch);
  }

  async function sendChatMessage(rawText) {
    const sess = currentSession();
    if (!sess) { toast("请先选择或新建一个 DSH 会话", true); return; }
    const sid = sess.session_id;
    const text = String(rawText || "").trim();
    if (!text) return;
    if (state.sending[sid]) { toast("该会话正在执行上一轮，请稍候或先停止", true); return; }

    state.sending[sid] = true;
    banner("");
    updateComposerHint(sess);
    renderMessages(true);

    try {
      const r = await api("/api/chat", "POST", { session_id: sid, message: text });
      if (!r.ok || r.data.ok === false) {
        const msg = errText(r.data, r.status);
        if (r.data && r.data.needs_resume) {
          banner("本轮未完成且需要恢复（needs_resume）：" + msg + "。请先点「恢复会话」确认落盘进度，后端不会自动重发 prompt。", true);
        } else if (msg.indexOf("网络请求") < 0) {
          banner("本轮执行返回错误（详情见消息流水）：" + msg, true);
        } else {
          banner(msg + "（若后台仍在执行，可通过下方刷新查看 trace 进度）", true);
        }
      }
    } finally {
      state.sending[sid] = false;
      await Promise.all([loadSessions(true), loadTrace(sid, true), loadApprovals(true)]);
      renderDetailHead(true);
      renderMessages(true);
      updateComposerHint(currentSession());
    }
  }

  async function runSlashCommand(cmdText) {
    const sess = currentSession();
    if (!sess) { toast("请先选择会话", true); return; }
    const sid = sess.session_id;
    const cmd = String(cmdText || "").trim();
    if (!cmd) return;
    if (state.sending[sid]) { toast("该会话正在执行中，请稍候或先停止", true); return; }
    state.sending[sid] = true;
    updateComposerHint(sess);
    renderMessages(true);
    try {
      const r = await api("/api/dsh/command", "POST", { session_id: sid, command: cmd });
      if (!r.ok || r.data.ok === false) {
        banner("斜杠命令未完成：" + errText(r.data, r.status), true);
      } else {
        banner("斜杠命令已执行");
      }
    } finally {
      state.sending[sid] = false;
      await Promise.all([loadSessions(true), loadTrace(sid, true), loadApprovals(true)]);
      renderDetailHead(true);
      renderMessages(true);
      updateComposerHint(currentSession());
    }
  }

  async function saveConfigForm(form) {
    const fd = new FormData(form);
    let presetArgs;
    try {
      presetArgs = JSON.parse(String(fd.get("preset_args") || "{}"));
    } catch (e) {
      banner("preset_args 不是合法 JSON：" + (e && e.message ? e.message : e), true);
      return;
    }
    if (!presetArgs || typeof presetArgs !== "object") {
      banner("preset_args 必须是 JSON 对象或数组", true);
      return;
    }
    const body = {
      dsh_bin: String(fd.get("dsh_bin") || "").trim(),
      dsh_entry: String(fd.get("dsh_entry") || "").trim(),
      node_bin: String(fd.get("node_bin") || "node").trim() || "node",
      base_url: String(fd.get("base_url") || "").trim(),
      preset_flag: String(fd.get("preset_flag") || "--agent-preset").trim() || "--agent-preset",
      mode: String(fd.get("mode") || "sdk"),
      permission_mode: String(fd.get("permission_mode") || "workspace-write"),
      approval_policy: String(fd.get("approval_policy") || "never"),
      agent_preset: String(fd.get("agent_preset") || "standard"),
      timeout_secs: Number(fd.get("timeout_secs")) || 900,
      isolate_dsh_home: fd.get("isolate_dsh_home") === "on",
      prompt_arg: fd.get("prompt_arg") === "on",
      auto_approve: fd.get("auto_approve") === "on",
      extra_args: linesToArr(fd.get("extra_args")),
      add_dirs: linesToArr(fd.get("add_dirs")),
      acp_args: linesToArr(fd.get("acp_args")),
      preset_args: presetArgs,
    };
    if (fd.get("clear_api_key") === "on") body.api_key = "__clear__";
    else if (String(fd.get("api_key") || "").trim()) body.api_key = String(fd.get("api_key")).trim();

    const btn = form.querySelector('[data-dsh-role="save-cfg-btn"]');
    if (btn) { btn.disabled = true; btn.textContent = "保存中…"; }
    try {
      const r = await api("/api/dsh/config", "POST", body);
      if (!r.ok) { banner("保存配置失败：" + errText(r.data, r.status), true); return; }
      state.config = r.data.config || state.config;
      delete newFormEl.dataset.touched;
      banner("全局配置已保存，正在重新自检环境…");
      renderConfigForm(true);
      await loadStatus();
      banner("全局配置已保存，环境自检已刷新");
    } finally {
      if (btn) { btn.disabled = false; btn.textContent = "保存全局配置"; }
    }
  }

  async function copyText(text) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.cssText = "position:fixed;left:-9999px;top:-9999px;";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch (_) { return false; }
  }

  function goContinueInMainChat() {
    const sid = state.selectedSid;
    if (!sid) return;
    closeModal();
    try {
      if (typeof window.switchSession === "function") {
        window.switchSession(sid);
        toast("已切换到主聊天会话：" + sid);
      } else {
        toast("主界面 switchSession 不可用", true);
      }
    } catch (e) {
      toast("切换主聊天会话失败：" + (e && e.message ? e.message : e), true);
    }
  }

  // ───────────────────────── 事件分发 ─────────────────────────

  function onClick(e) {
    const t = e.target;
    if (!t || !t.closest) return;

    const confirmBtn = t.closest("[data-dsh-confirm]");
    if (confirmBtn) {
      const yes = confirmBtn.getAttribute("data-dsh-confirm") === "yes";
      const fn = state.confirm && state.confirm.onOk;
      state.confirm = null;
      renderConfirm();
      if (yes && typeof fn === "function") fn();
      return;
    }

    const tabBtn = t.closest("[data-dsh-tab]");
    if (tabBtn) {
      state.tab = tabBtn.getAttribute("data-dsh-tab");
      renderTabs();
      if (state.tab === "guide") renderGuide();
      if (state.tab === "config") loadConfig(true);
      return;
    }

    const selCard = t.closest("[data-dsh-select]");
    if (selCard) {
      state.selectedSid = selCard.getAttribute("data-dsh-select");
      renderSessionList(false);
      const cur = currentSession();
      if (cur) buildMainSkeleton(cur);
      loadTrace(state.selectedSid, true);
      loadApprovals(true);
      return;
    }

    const mchip = t.closest("[data-dsh-setmode]");
    if (mchip) {
      switchCurrentMode(mchip.getAttribute("data-dsh-setmode"));
      return;
    }

    const useNew = t.closest("[data-dsh-use-new]");
    if (useNew) {
      const mode = useNew.getAttribute("data-dsh-use-new");
      const pm = useNew.getAttribute("data-pm");
      const ap = useNew.getAttribute("data-ap");
      const preset = useNew.getAttribute("data-preset");
      state.tab = "chat";
      renderTabs();
      openNewForm({ mode, permission_mode: pm, approval_policy: ap, preset });
      return;
    }

    const useCur = t.closest("[data-dsh-use-cur]");
    if (useCur) {
      const mode = useCur.getAttribute("data-dsh-use-cur");
      state.tab = "chat";
      renderTabs();
      switchCurrentMode(mode);
      return;
    }

    const slashFill = t.closest('[data-dsh-act="fill-slash"]');
    if (slashFill) {
      const input = mainEl && mainEl.querySelector('[data-dsh-role="chat-input"]');
      if (input) {
        input.value = slashFill.getAttribute("data-cmd") || "";
        input.focus();
      }
      return;
    }

    const chipCmd = t.closest("[data-dsh-cmd]");
    if (chipCmd) {
      runSlashCommand(chipCmd.getAttribute("data-dsh-cmd"));
      return;
    }

    const optBtn = t.closest("[data-dsh-appr-opt]");
    if (optBtn) {
      submitApproval(optBtn.getAttribute("data-dsh-appr-id"), optBtn.getAttribute("data-dsh-appr-opt"), false);
      return;
    }
    const sendAppr = t.closest("[data-dsh-appr-send]");
    if (sendAppr) {
      const id = sendAppr.getAttribute("data-dsh-appr-send");
      submitApproval(id, state.customAppr[id] != null ? state.customAppr[id] : "", false);
      return;
    }
    const disAppr = t.closest("[data-dsh-appr-dismiss]");
    if (disAppr) {
      submitApproval(disAppr.getAttribute("data-dsh-appr-dismiss"), "", true);
      return;
    }

    const btn = t.closest("[data-dsh-act]");
    if (!btn) return;
    const act = btn.getAttribute("data-dsh-act");
    if (act === "close") { closeModal(); return; }
    if (act === "recheck-status") {
      toast("正在重新执行环境自检（最多约 6 秒）…");
      loadStatus().then(() => toast("环境自检已刷新"));
      return;
    }
    if (act === "copy-install") {
      const cmd = (state.status && state.status.install_command) || "npm install -g @deepseek-ai/dsh@0.4.0-rc.1";
      copyText(cmd).then((ok) => toast(ok ? "已复制安装命令：" + cmd : "复制失败，请手动复制：" + cmd, !ok));
      return;
    }
    if (act === "goto-config") { state.tab = "config"; renderTabs(); loadConfig(true); return; }
    if (act === "toggle-new") {
      if (state.showNew) {
        state.showNew = false;
        newFormEl.hidden = true;
      } else {
        openNewForm();
      }
      return;
    }
    if (act === "refresh-sessions") { loadSessions(false); return; }
    if (act === "resume") {
      postSessionAction("/api/dsh/resume", { session_id: state.selectedSid }, "恢复会话").then((res) => {
        if (res) loadTrace(state.selectedSid, true);
      });
      return;
    }
    if (act === "stop") {
      postSessionAction("/api/dsh/stop", { session_id: state.selectedSid }, "停止").then(() => {
        loadTrace(state.selectedSid, true);
      });
      return;
    }
    if (act === "delete") {
      const sess = currentSession();
      if (!sess) return;
      confirmDialog({
        title: "删除该 DSH 会话？",
        body: "将停止正在执行的子进程并删除会话记录（session_id=" + sess.session_id + "）。\n默认归档记忆 trace（archive_trace=true），不会重发任何 prompt。",
        confirmText: "确认删除",
        danger: true,
        onOk: async () => {
          const r = await api("/api/dsh/session/delete", "POST", { session_id: sess.session_id, archive_trace: true });
          if (!r.ok) { banner("删除失败：" + errText(r.data, r.status), true); return; }
          banner("已删除会话 " + sess.session_id);
          state.selectedSid = "";
          await loadSessions(true);
        },
      });
      return;
    }
    if (act === "apply-mode-fields") {
      const sess = currentSession();
      if (!sess) return;
      const get = (k) => { const el = mainEl.querySelector('[data-dsh-field="' + k + '"]'); return el ? el.value : ""; };
      const patch = {
        agent_preset: get("agent_preset"),
        permission_mode: get("permission_mode"),
        approval_policy: get("approval_policy"),
        timeout_secs: Number(get("timeout_secs")) || sess.timeout_secs || 900,
      };
      if (patch.permission_mode === "danger-full-access" && sess.permission_mode !== "danger-full-access") {
        confirmDialog({
          title: "确认应用 danger-full-access 权限？",
          body: "完全访问权限属于高危设置，请确认当前会话工作目录与任务可信。",
          confirmText: "确认应用",
          danger: true,
          onOk: () => changeSessionMode(patch),
        });
      } else {
        changeSessionMode(patch);
      }
      return;
    }
    if (act === "run-cmd") {
      const input = mainEl && mainEl.querySelector('[data-dsh-role="cmd-input"]');
      if (!input) return;
      const v = input.value;
      input.value = "";
      runSlashCommand(v);
      return;
    }
    if (act === "send-msg") {
      const input = mainEl && mainEl.querySelector('[data-dsh-role="chat-input"]');
      if (!input) return;
      const v = input.value;
      if (!v.trim()) return;
      input.value = "";
      sendChatMessage(v);
      return;
    }
    if (act === "continue-main") { goContinueInMainChat(); return; }
    if (act === "reload-config") { loadConfig(false); return; }
  }

  function onChange(e) {
    const t = e.target;
    if (!t) return;
    if (newFormEl && newFormEl.contains(t)) newFormEl.dataset.touched = "1";
  }

  function onInput(e) {
    const t = e.target;
    if (!t || !t.getAttribute) return;
    if (t.getAttribute("data-dsh-input") === "search") {
      state.search = t.value;
      renderSessionList(false);
    }
    const apprText = t.getAttribute("data-dsh-appr-text");
    if (apprText) state.customAppr[apprText] = t.value;
  }

  function onSubmit(e) {
    if (e.target === newFormEl) {
      e.preventDefault();
      submitCreateForm(newFormEl);
    } else if (e.target === configEl) {
      e.preventDefault();
      saveConfigForm(configEl);
    }
  }

  // ───────────────────────── 轮询与生命周期 ─────────────────────────

  async function tick() {
    if (!state.open || (typeof document !== "undefined" && document.hidden)) return;
    await loadSessions(true);
    if (!state.open) return;
    if (state.tab === "chat" && state.selectedSid) {
      await Promise.all([
        loadTrace(state.selectedSid, true),
        loadApprovals(true),
      ]);
      if (!mainEl.querySelector('[data-dsh-role="detail-head"]')) {
        const cur = currentSession();
        if (cur) buildMainSkeleton(cur);
      }
    }
  }

  function startTimers() {
    stopTimers();
    state.timers.push(setInterval(tick, 2500));
  }

  function stopTimers() {
    for (const t of state.timers) {
      clearInterval(t);
      clearTimeout(t);
    }
    state.timers = [];
  }

  function openModal(opts) {
    ensureRoot();
    const o = opts && typeof opts === "object" ? opts : {};
    if (o.tab === "guide" || o.tab === "config" || o.tab === "chat") state.tab = o.tab;
    const sid = o.sessionId || o.session_id;
    if (sid) state.selectedSid = String(sid);

    state.open = true;
    rootEl.hidden = false;
    banner("");
    renderTabs();
    renderStatus();
    renderSessionList(true);
    const cur = currentSession();
    if (cur) buildMainSkeleton(cur);

    loadStatus();
    loadConfig(true);
    loadSessions(true).then(() => {
      if (!state.open) return;
      renderSessionList(true);
      const s = currentSession();
      if (s) {
        if (state.detailSid !== s.session_id) buildMainSkeleton(s);
        return loadTrace(s.session_id, true);
      }
      return null;
    });
    loadApprovals(true);
    startTimers();
  }

  function closeModal() {
    state.open = false;
    stopTimers();
    state.confirm = null;
    renderConfirm();
    if (rootEl) rootEl.hidden = true;
  }

  window.RSI_OpenDsh = function (opts) {
    try {
      openModal(opts || {});
    } catch (e) {
      toast("打开 DSH 面板失败：" + (e && e.message ? e.message : e), true);
    }
  };

  // composer 内 Ctrl+Enter 发送快捷键（事件委托挂在 document 冒泡阶段即可，不依赖全局变量）
  document.addEventListener("keydown", (e) => {
    if (!state.open || !rootEl || rootEl.hidden) return;
    if (!mainEl || !mainEl.contains(e.target)) return;
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      const ta = e.target.closest && e.target.closest('[data-dsh-role="chat-input"]');
      if (ta) {
        e.preventDefault();
        const v = ta.value;
        if (v.trim()) { ta.value = ""; sendChatMessage(v); }
      }
    }
  });
})();
