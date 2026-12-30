"use strict";
// ── 设置面板（LLM / 工具白名单 / 技能 CRUD）──
const drawer = $("drawer");
// F2：打开设置时按需加载记忆页（连带 loadSkills 一起——两者都是「系统现在怎样」，
// 用户打开设置往往想知道的是这个，而不是马上改配置）。
$("gear").onclick = () => { drawer.classList.add("open"); loadConfig(); loadSkills(); loadMemory(); };
$("dclose").onclick = () => drawer.classList.remove("open");
document.querySelectorAll("#drawer .tabs button").forEach((b) => b.onclick = () => {
  document.querySelectorAll("#drawer .tabs button").forEach((x) => x.classList.toggle("on", x === b));
  // 名单来自 manifest（vendor/app-settings-manifest.js 的 window.rsiSettingTabs），
  // 不再在这里手写：改造前这里硬编码 8 项，其中 "channels" 是个从未建过面板的幽灵项——
  // 名单与 DOM 漂移不报错，只是静默不一致（点 channels 什么都不发生）。
  // 元素不存在仍要跳过：$("tab-"+t) 为 null 时 `.hidden=` 抛的 TypeError
  // 会盖住真正的新错误，而「少一个面板」本身已由 shell 启动对账 + pytest 报出。
  // 兜底也从导航按钮上取，不再留一份手写数组：留了就是第二份名单，
  // 下次加页签又得记着同步两处——这正是改造前 channels 幽灵项的成因。
  const tabs = window.rsiSettingTabs
    ? window.rsiSettingTabs()
    : [...document.querySelectorAll("#drawer .tabs button")].map((x) => x.dataset.tab);
  for (const t of tabs) {
    const el = $("tab-" + t);
    if (el) el.hidden = t !== b.dataset.tab;
  }
  // 分发面板按需拉取就绪状态：每次都重新探（用户可能刚在终端装好 sau / 登录完）
  if (b.dataset.tab === "publish") loadPublish();
  // 群面板同理：名册是文件、成员在线态是探活结果，进面板就该是当前的
  // （页签隐藏时不去拉：没人看着的请求只会白占一个连接）
  if (b.dataset.tab === "groups") loadGroups();
});

function flash(id, ok, msg) {
  const e = $(id);
  e.textContent = msg; e.className = "flash " + (ok ? "ok" : "err");
  setTimeout(() => { if (e.textContent === msg) e.textContent = ""; }, 4000);
}
async function api(method, url, body) {
  const r = await fetch(url, {
    method,
    headers: body ? { "content-type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  const v = await r.json().catch(() => ({}));
  if (!r.ok || v.ok === false) {
    // 整个 error 对象要挂在异常上：有些失败的「原因」不在 message 里，而在
    // error.details——建群被拒时 details.offline 才是「哪几个成员离线、为什么」，
    // 只抛 message 等于把用户唯一能照着修的那半截丢掉。
    const e = new Error(v.error?.message ?? r.status);
    e.payload = v.error ?? null;
    e.status = r.status;
    throw e;
  }
  return v;
}

let cfgTools = [], cfgMcp = { servers: [], tools: [] };
// ── T-13：GitHub 登录态（读 gh 已有凭据，绝不显示 token）──────────────────
// 为什么不是「一键登录」：gh auth login 是阻塞式交互命令（要开浏览器、等授权），
// host 代跑它会一直挂到超时（历史实测 K502）。所以这里只做两件事——
// ① 显示当前登录态（含账号与 scopes，便于确认权限够不够）；
// ② 未登录时给一行**可复制**的命令，用户在自己终端跑完再点「重新检测」。
// 把命令交给用户复制，好过做一个点了没反应的按钮。
async function renderGitAuth() {
  const box = $("git-auth-box");
  if (!box) return;
  box.textContent = "检测中…";
  let v;
  try {
    v = await api("GET", "/api/git/auth");
  } catch (e) {
    box.textContent = "读取失败：" + e.message;
    return;
  }
  // 三种状态各自说清「下一步做什么」，不留悬空
  if (v.status === "logged_in") {
    box.innerHTML =
      `<span style="color:var(--ok)">${ICO.check} 已登录</span>　账号 <b>${esc(v.login || "?")}</b>` +
      `<br>凭据来源：${esc(v.token_source || "?")}　协议：${esc(v.git_protocol || "?")}` +
      (v.scopes ? `<br>权限：<span style="font-family:ui-monospace,monospace">${esc(v.scopes)}</span>` : "");
  } else if (v.status === "logged_out") {
    box.innerHTML =
      `未登录 <b>${esc(v.host || "github.com")}</b>。把下面这行粘到终端执行：` +
      `<br><code style="display:block;margin:6px 0;padding:6px 8px;background:var(--card-2);` +
      `border-radius:6px;font-family:ui-monospace,monospace;font-size:11.5px;user-select:all">` +
      `${esc(v.command || "")}</code>${esc(v.hint || "")}`;
  } else if (v.status === "gh_missing") {
    box.innerHTML =
      `${esc(v.hint || "未检测到 GitHub CLI")}<br>` +
      `安装：<code style="user-select:all">${esc(v.install || "")}</code>` +
      (v.fallback ? `<br><span style="color:var(--faint)">${esc(v.fallback)}</span>` : "");
  } else {
    box.textContent = v.hint || "状态未知";
  }
}

function initGitAuth() {
  const btn = $("git-auth-refresh");
  if (btn) {
    btn.onclick = async () => {
      await renderGitAuth();
      const f = $("git-auth-flash");
      if (f) { f.textContent = "已刷新"; setTimeout(() => { f.textContent = ""; }, 1600); }
    };
  }
  renderGitAuth();
}

async function loadConfig() {
  if (typeof initGitAuth === "function") initGitAuth(); // T-13：GitHub 登录态（独立请求，不拖慢主配置）
  try {
    await loadPresets(); // 站点清单就绪后再回显，base_url 反查预设
    const c = (await api("GET", "/api/config")).config;
    $("llm-provider").value = c.llm.provider;
    const model = c.llm.model ?? "";
    // P1：用户手动选过模型时，以面板当前值为准——自动同步不得把**未保存**的选择冲掉
    const keepPick = modelPicked ? curModelName() : "";
    const sel = $("llm-model");
    ensureCustomOption(sel); // P1：先备好「（自定义…）」选项——否则 sel.value 赋值静默失败，模型在面板上根本看不见
    if ([...sel.options].some((o) => o.value === model)) {
      sel.value = model; $("llm-model-custom").value = "";
    } else {
      sel.value = "__custom__"; $("llm-model-custom").value = model;
    }
    syncModelField();
    modelPicked = false; // 已按服务端已保存配置回显（后续自动同步以它为准）
    // P1：打开设置即按**服务端已保存**的 provider/base_url 同步模型目录
    // （网关 /v1/models 为单一事实源；此处不传 provider 覆盖，见 autoSyncModels 说明）
    lastSyncedModel = keepPick || model || "";
    autoSyncModels(lastSyncedModel);
    const isOllama = c.llm.provider === "ollama";
    $("llm-base").value = isOllama ? (c.llm.ollama_host ?? "localhost:11434") : (c.llm.base_url ?? "");
    $("llm-key").value = "";
    $("llm-key").placeholder = c.llm.key?.key_set ? `已设置（尾号 ${c.llm.key.key_tail}，留空不修改）` : "未设置";
    if (sitePresets.length && c.llm.provider === "openai") { $("llm-site").value = curSiteId(); updateSiteLink(curSiteId()); }
    // 宫格高亮 = 用 #llm-base 反查站点，而 base_url 到上面这行才回填；loadPresets 里那次
    // 早画是拿旧值画的（首屏会少一个 on 框），这里补一次。
    renderVendorGrid();
    // 媒体模型回显（tools PLAN §九 M3）：media 段 → 面板字段；key 只回掩码，留空 = 不修改
    const m = c.media ?? {};
    const mi = m.image ?? {}, mv = m.video ?? {};
    $("media-img-base").value = mi.base_url ?? "";
    $("media-img-model").value = mi.model ?? "";
    $("media-img-key").value = "";
    $("media-img-key").placeholder = mi.key?.key_set ? `已设置（尾号 ${mi.key.key_tail}，留空不修改）` : "未设置";
    $("media-vid-base").value = mv.base_url ?? "";
    $("media-vid-model").value = mv.model ?? "";
    $("media-vid-key").value = "";
    $("media-vid-key").placeholder = mv.key?.key_set ? `已设置（尾号 ${mv.key.key_tail}，留空不修改）` : "未设置";
    $("media-vid-submit").value = mv.submit_url ?? "";
    $("media-vid-query").value = mv.query_url ?? "";
    // W19 站点默认参数回显（对象 → JSON 串）
    $("media-vid-extra").value = mv.extra && typeof mv.extra === "object" ? JSON.stringify(mv.extra) : "";
    // M 轮：媒体站点下拉（vendor/media-site.js）。此处字段已回显，base_url 可反查站点；
    // 脚本缺失时 typeof 判定跳过，面板退回纯手填，不报错。
    // 语音陪练回显（voice 段 → 面板；cloud_api_key 只回掩码，留空 = 不修改）
    const vc = c.voice ?? {};
    $("voice-asr-engine").value = ["auto", "local", "cloud"].includes(vc.asr_engine) ? vc.asr_engine : "auto";
    $("voice-tts-engine").value = ["auto", "local", "cloud"].includes(vc.tts_engine) ? vc.tts_engine : "auto";
    $("voice-asr-model").value = vc.asr_model ?? "";
    $("voice-tts-voice").value = vc.tts_voice ?? "";
    $("voice-cloud-base").value = vc.cloud_base_url ?? "";
    $("voice-cloud-key").value = "";
    $("voice-cloud-key").placeholder = vc.cloud_api_key?.key_set ? `已设置（尾号 ${vc.cloud_api_key.key_tail}，留空不修改）` : "未设置";
    $("voice-cloud-asr-model").value = vc.cloud_asr_model ?? "";
    $("voice-cloud-tts-model").value = vc.cloud_tts_model ?? "";
    $("voice-cloud-voice").value = vc.cloud_voice ?? "";
    $("voice-cnt").textContent = vc.cloud_base_url ? "云端" : "本地";
    if (typeof initMediaSiteSelectors === "function") initMediaSiteSelectors();
    // 外部通道通用扩展点：整段回显为 JSON（敏感字段已是掩码），留空 = 未配置
    const chEl = $("channels-json");
    if (chEl) chEl.value = Object.keys(c.external_channels ?? {}).length ? JSON.stringify(c.external_channels, null, 2) : "";
    // 组头状态徽章（pcnt 位）：配置一眼可见
    $("llm-cnt").textContent = c.llm.model || c.llm.provider || "未配置";
    $("media-img-cnt").textContent = mi.base_url ? "已配置" : "未配置";
    $("media-vid-cnt").textContent = (mv.base_url && (mv.submit_url || mv.query_url)) ? "已配置" : "未配置";
    cfgTools = c.tools ?? [];
    cfgMcp = c.mcp ?? { servers: [], tools: [] };
    if (!$("tab-tools").hidden) renderTools(); // 工具 tab 可见时回填（覆盖 fetch 完成晚于 tab 切换的时序）
    // （MCP key 配置已移入「MCP 外接」各服务组内，随 renderTools 渲染）
    syncLlmFields();
    refreshUpstream(); // 回环 base_url 时亮出本地网关状态/积分（非回环自动隐藏）
    showInstBadge(c.instance_name ?? ""); // W17：子实例头部徽章（主实例为空不显示）
    // F3：缓存本轮 config 喂「能力总览」——总览是只读目录，不该为它多发一次 /api/config
    window.__cfgCache = c;
    renderOverview();
    const a = c.agent ?? {};
    for (const [id, v] of [
      ["agent-max-rounds", a.max_rounds], ["agent-output-dir", a.output_dir ?? "outputs"], ["agent-budget-secs", a.budget_secs], ["agent-token-budget", a.token_budget],
      ["agent-history-limit", a.history_limit], ["agent-compact-trigger", a.compact_trigger], ["agent-compact-keep", a.compact_keep],
      ["agent-ctx-budget-tokens", a.ctx_budget_tokens], ["agent-compact-summary-tokens", a.compact_summary_tokens],
      ["agent-tool-result-limit", a.tool_result_limit], ["agent-tool-offload-chars", a.tool_offload_chars], ["agent-text-attach-limit", a.text_attach_limit],
      ["agent-retry-attempts", a.retry_attempts], ["agent-retry-base-ms", a.retry_base_ms],
      ["agent-llm-context-tokens", a.llm_context_tokens],
      ["agent-read-only-nudge-after", a.read_only_nudge_after], ["agent-read-only-stop-after", a.read_only_stop_after],
      ["agent-turn-round-limit", a.turn_round_limit], ["agent-no-progress-repeat-limit", a.no_progress_repeat_limit],
      ["agent-max-call-depth", a.max_call_depth], ["agent-ctx-handoff-limit", a.ctx_handoff_limit],
      ["agent-max-inflight", a.max_inflight], ["agent-max-total-inflight", a.max_total_inflight],
    ]) $(id).value = v ?? "";
    $("agent-system-prompt").value = a.system_prompt ?? "";
    if ($("agent-role")) $("agent-role").value = a.role ?? "";
    if ($("agent-system-prompt-file")) $("agent-system-prompt-file").value = a.system_prompt_file ?? "";
    if ($("agent-appendix")) $("agent-appendix").value = a.appendix === "off" ? "off" : "";
    if ($("agent-mode")) $("agent-mode").value = a.mode || "dispatch";
    document.body.dataset.mode = a.mode || "dispatch";
    // IM 通道回显（external_channels.im）：凭据只回 key_set + key_tail，留空 = 不修改
    const im = c.external_channels?.im ?? {};
    for (const [el, v] of [
      ["im-enabled", im.enabled], ["im-enable-dingtalk", im.enable_dingtalk], ["im-enable-qq", im.enable_qq],
    ]) $(el).checked = !!v;
    for (const [el, v] of [
      ["im-host-base", im.host_base], ["im-dt-id", im.dingtalk_client_id], ["im-qq-appid", im.qq_appid],
      ["im-allow-users", im.allow_users], ["im-allow-chats", im.allow_chats],
      ["im-max-chars", im.max_reply_chars], ["im-timeout", im.chat_timeout_secs],
    ]) $(el).value = v ?? "";
    $("im-dt-secret").value = "";
    $("im-dt-secret").placeholder = im.dingtalk_client_secret?.key_set ? `已设置（尾号 ${im.dingtalk_client_secret.key_tail}，留空不修改）` : "未设置";
    $("im-qq-token").value = "";
    $("im-qq-token").placeholder = im.qq_token?.key_set ? `已设置（尾号 ${im.qq_token.key_tail}，留空不修改）` : "未设置";
  } catch (e) { flash("llm-flash", false, "加载失败: " + e.message); }
}

// ── W17 多窗口多实例：徽章 + 「新窗口」modal（免填实例名：自动取工作区文件夹名）──
function showInstBadge(name) {
  const b = $("inst-badge");
  if (name) { b.innerHTML = ICO.window + " " + esc(name); b.hidden = false; }
}
$("btn-newwin").onclick = () => {
  $("win-modal").hidden = false;
  $("win-flash").textContent = "";
  $("win-ws").value = "";
  renderInstList();
  $("win-browse").focus();
};
// ── W17 迭代十：按需复活——modal 内实例列表（在线打开 / 离线启动）──
// offline 实例「启动」= POST /api/instances 同工作区（create_instance 复活路径：
// 换新端口，memory/config/会话延续）；在线实例直接开 url 新标签。
async function renderInstList() {
  const box = $("inst-list");
  box.textContent = "加载中…";
  let list = [];
  try {
    const v = await api("GET", "/api/instances");
    list = v.instances || [];
  } catch (e) {
    box.textContent = "";
    return; // 清单不可用不阻断建窗主流程
  }
  box.textContent = "";
  if (!list.length) {
    box.innerHTML = '<span class="hint" style="margin:0">暂无注册实例（首次用下方创建）</span>';
    return;
  }
  for (const it of list) {
    const row = document.createElement("div");
    row.style.cssText = "display:flex; align-items:center; gap:8px; padding:6px 10px; border:1px solid var(--border,#ddd); border-radius:8px";
    const badge = it.online
      ? `<span style="color:var(--ok)">${ICO.dotOn} 在线</span>`
      : `<span style="color:${it.stopped ? "var(--faint)" : "var(--warn)"}">${ICO.dot} ${it.stopped ? "已手动停止" : "离线"}</span>`;
    row.innerHTML =
      '<div style="flex:1; min-width:0"><div style="font-weight:600">' + esc(it.name) + "</div>" +
      '<div class="hint" style="margin:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap">' + esc(it.workspace || "") + "</div></div>" + badge;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn ghost";
    btn.style.whiteSpace = "nowrap";
    btn.textContent = it.online ? "打开" : "启动";
    btn.onclick = async () => {
      btn.disabled = true;
      if (it.online) {
        window.open(it.url, "_blank");
        btn.disabled = false;
        return;
      }
      flash("win-flash", true, "启动 " + it.name + " 中（等待就绪，最多 ~15s）…");
      try {
        const v = await api("POST", "/api/instances", { workspace: it.workspace });
        flash("win-flash", true, "已启动 " + v.url + "（实例名 " + v.name + "）");
        window.open(v.url, "_blank");
        renderInstList();
      } catch (e) {
        flash("win-flash", false, e.message);
        btn.disabled = false;
      }
    };
    row.appendChild(btn);
    box.appendChild(row);
  }
}
$("win-browse").onclick = async () => {
  const btn = $("win-browse");
  btn.disabled = true;
  flash("win-flash", true, "请在弹出的文件夹选择框中选择…");
  try {
    const v = await api("POST", "/api/pick-folder");
    $("win-ws").value = v.path;
    flash("win-flash", true, "");
    $("win-create").focus();
  } catch (e) {
    flash("win-flash", false, e.message);
  } finally { btn.disabled = false; }
};
$("win-cancel").onclick = () => { $("win-modal").hidden = true; };
$("win-modal").onclick = (e) => { if (e.target === $("win-modal")) $("win-modal").hidden = true; };
$("win-create").onclick = async () => {
  const ws = $("win-ws").value.trim();
  if (!ws) { flash("win-flash", false, "请先选择工作区文件夹"); return; }
  // 同步先开空白标签占位（保住用户手势，避免 await 后被浏览器弹窗拦截）
  const winRef = window.open("about:blank", "_blank");
  const btn = $("win-create");
  btn.disabled = true;
  flash("win-flash", true, "创建中（实例名自动取文件夹名；等待新窗口就绪，最多 ~15s）…");
  try {
    const v = await api("POST", "/api/instances", { workspace: ws });
    flash("win-flash", true, (v.reused ? "已复用运行中窗口 " : "已创建 ") + v.url + "（实例名 " + v.name + "）");
    winRef.location.href = v.url;
    setTimeout(() => { $("win-modal").hidden = true; }, 800);
  } catch (e) {
    winRef.close();
    flash("win-flash", false, e.message);
  } finally { btn.disabled = false; }
};

$("llm-fetch-models").onclick = () => fetchModels(false);
// models_meta：/api/models 可选扩展（ollama 原生窗口探测），其他 provider 为空数组——零硬编码
let modelsMeta = [];
function fmtCtx(n) { return n >= 1024 ? Math.round(n / 1024) + "k" : String(n); }
function curModelName() {
  const msel = $("llm-model");
  return msel.value === "__custom__" ? $("llm-model-custom").value.trim() : msel.value;
}
// Agent 页 llm_context_tokens 提示 + 「填入原生值」（L7：按 provider 联动——仅本地窗口型生效）
function updateCtxHint() {
  const hit = modelsMeta.find((m) => m.name === curModelName() && m.ctx_limit);
  const hint = $("ctx-hint"), fill = $("ctx-fill");
  const p = $("llm-provider").value;
  if (p !== "ollama") {
    // 云端 API：窗口由服务端管理，token 闸与 num_ctx 均不生效（值保留，切回本地部署自动恢复）
    hint.textContent = p === "openai" || p === "anthropic"
      ? `当前 provider（${p}）为云端 API：窗口由服务端管理，此设置不生效（切回本地部署时自动恢复作用）`
      : "此设置仅本地窗口型 provider（ollama 等）生效";
    fill.hidden = true;
    return;
  }
  if (hit) {
    hint.textContent = `当前模型原生窗口 ${fmtCtx(hit.ctx_limit)} tokens（为速度可调小；原生值仅参考，非必填）`;
    fill.hidden = false;
  } else if (modelsMeta.length) {
    hint.textContent = "未探测到该模型的原生窗口（自定义模型或响应缺失）；为速度可调小";
    fill.hidden = true;
  } else {
    hint.textContent = "原生窗口：未拉取模型列表（LLM 页「保存并拉取」后可用）；为速度可调小";
    fill.hidden = true;
  }
}
$("ctx-fill").onclick = () => {
  const hit = modelsMeta.find((m) => m.name === curModelName() && m.ctx_limit);
  if (hit) $("agent-llm-context-tokens").value = hit.ctx_limit;
};
// ── P1 模型目录自动同步 ──────────────────────────────────────────────────────
// 单一事实源：网关 /v1/models（= /api/models 不带 provider 覆盖的转发结果）。
// 三个坑（均为实测，不是推测）：
//  ① 自动同步**不带** ?provider= 覆盖——llm-adapter 用的是它自己进程里的 env（config.json 热应用），
//     带覆盖等于把 UI 里**尚未保存**的值当真值（实测 ?provider=ollama 返回本机 ollama 清单，
//     与网关的 90 个模型毫无关系）。
//  ② 当前模型不在新目录里时**继续显示为自定义值**，不得改成第一个模型——
//     静默换模型 = 用户下一次发言用了别的模型却不知道（且原模型可能已下线）。
//  ③ 自动失败必须**看得见 + 能重试**：静默失败等于目录永远停在旧快照，用户无从判断。
let lastSyncedModel = "";  // 最近一次按服务端已保存配置同步到的模型（重试时沿用）
let modelPicked = false;   // 用户在面板上手动选过模型（自动同步不得冲掉未保存的选择）
let syncing = false;       // 同步在飞标记（并发请求会把下拉框刷成两个来源的结果）
let syncPending = "";      // 在飞期间又来一次同步请求 → 结束后补跑（用最新模型值）
let catalogGen = 0;        // 目录来源代次：自动同步 / 表单预览 / 手动拉取谁最后发起谁的结果生效
let previewTimer = null;   // 表单预览防抖（输入 api_key 时不逐键打上游）
function ensureCustomOption(sel) {
  if (![...sel.options].some((o) => o.value === "__custom__")) {
    const oc = document.createElement("option");
    oc.value = "__custom__"; oc.textContent = "（自定义…）";
    sel.appendChild(oc);
  }
}
// 目录状态行：kind = ""（隐藏）/ "ok" / "err"；err 附「重试」按钮（重跑自动同步）
function modelCatalogStatus(kind, text, retryFn) {
  const box = $("llm-model-sync");
  if (!box) return;
  if (!kind) { box.hidden = true; box.innerHTML = ""; return; }
  box.hidden = false;
  // kind：ok / err / hint（普通提示，无状态色，用于「填写 key 后自动拉取」「拉取中」）
  const cls = kind === "ok" ? "ok" : (kind === "err" ? "err" : "");
  box.innerHTML = `<span class="flash ${cls}">${esc(text)}</span>` +
    (kind === "err" ? ` <button type="button" class="btn ghost" id="llm-model-retry">重试</button>` : "");
  const rb = $("llm-model-retry");
  if (rb) rb.onclick = () => (retryFn || (() => autoSyncModels(lastSyncedModel)))();
}
// 用目录重建下拉：cur 命中 → 选中；未命中 → 继续显示为自定义值（**不改成第一个模型**）
function applyModelCatalog(models, meta, cur) {
  const sel = $("llm-model");
  modelsMeta = Array.isArray(meta) ? meta : [];
  const ctxByName = new Map(modelsMeta.filter((m) => m.ctx_limit).map((m) => [m.name, m.ctx_limit]));
  // 一次性换选项：逐次 appendChild 会让 childList MutationObserver 收到 N 次回调，
  // 152 项目录同步时 rgRenderMissing 被反复触发。DocumentFragment 只产生 1 次 childList 变更。
  const frag = document.createDocumentFragment();
  for (const m of models) {
    const o = document.createElement("option");
    o.value = m;
    o.textContent = ctxByName.has(m) ? `${m} · ${fmtCtx(ctxByName.get(m))}` : m;
    frag.appendChild(o);
  }
  sel.replaceChildren(frag, ...(!models.includes("__custom__") ? [new Option("（自定义…）", "__custom__")] : []));
  const keep = (cur ?? "").trim();
  if (keep && models.includes(keep)) {
    sel.value = keep; $("llm-model-custom").value = "";
  } else if (keep) {
    sel.value = "__custom__"; $("llm-model-custom").value = keep;
  } else {
    sel.value = models[0] || "__custom__";
  }
  syncModelField();
  mpickRender(models, modelsMeta, keep);  // P7：常驻 chips + 平台分组折叠 + 搜索
}
// ── P7 模型选择器：常驻 chips + 平台分组折叠 + 搜索 ─────────────────────────────
// 三条既有契约（改前必读，都是上一轮实测换来的）：
//  ① 唯一真值仍是原生 <select id="llm-model">（现由 style.css 隐藏）：curModelName / rgCatalogHas /
//     MutationObserver / keepCurrentAsCustom / 保存流程全都读它——换成自定义 DOM 会牵动六处。
//  ② 「选一个模型」只做一件事：写 select.value 后派发 change。modelPicked、syncModelField、
//     updateCtxHint、rgRenderMissing 全挂在 change 上，这里不重复实现（否则两处判定会漂）。
//  ③ 当前模型不在目录里时选中态必须落到 __custom__（不得静默换成第一个，见 applyModelCatalog）。
const MPICK_PIN_KEY = "rsi.llm.pinnedModels";   // 常用模型（用户自己挑的那一框，跨刷新/重启常驻）
const MPICK_OPEN_KEY = "rsi.llm.openGroups";    // 平台分组的折叠态
const MPICK_PIN_MAX = 24;
const MPICK_ROUTE_GROUP = "auto（路由组）";  // 网关路由组单列一栏：owned_by 只是它默认落到的平台
let mpickState = { models: [], meta: new Map(), open: null };

// ── 图标注册表：彩色品牌 logo（内联 SVG，零外链、零构建）──────────────────────
// 每条 = { v: viewBox, c: 品牌色, d: 内联几何（一串 <path/>）}。
// 为什么必须彩色：上一版是单色 path + CSS fill:currentColor，14 家供应商在宫格里
// 是同一种灰，用户记不住哪家是哪家——品牌 logo 的第一作用就是「一眼认出」，
// 颜色得来自品牌本身，不能来自主题色。
// 来源：simpleicons 官方品牌色（有彩色版就用它）+ 7 家没有彩色版的自绘近似主色
// （注释标 approx，改一个 hex 就能调）；平台侧（magpie 的 provider id）与本地网关
// 没有统一图源，画统一风格的抽象标记，不假装是官方 logo。
// 对比度：底色是浅米色 rgb(239,236,227)，图形元素按 WCAG 建议 >=3:1。
// Trae 品牌绿 #32F08C 只有 1.27、OpenRouter 灰 #94A3B8 只有 2.17——在宫格里
// 等于隐形。这两个色（以及 DeepSeek 差 0.15 的 #5786FE）保持色相与饱和度、
// 只压暗明度到刚过 3:1，肉眼仍是品牌色，但看得见。改 hex 前先算对比度。
// 上色方式：c 写进 SVG 的 style="--ico-c:…"，由 CSS fill:var(--ico-c) 取用。
// 为什么不用 fill 属性：.vcard .vico 上原有的 fill:currentColor 是 CSS 声明，
// 会压掉 SVG 的 fill 呈现属性（CSS 永远赢），图标还是灰的。
const ICONS = {
  modelscope: { v: "0 0 24 24", c: "#624AFF", d: '<path d="M2.667 5.333V8H0v5.333h2.667v-2.666H.5V8.5h2.166v2.166h2.666V8H8V5.333Zm0 8v5.334H8V16H5.333v-2.667Zm13.333-8V8h2.667v2.667h2.666V8.5H23.5v2.166h-2.166v2.666H24V8h-2.667V5.333Zm5.333 8h-2.666V16H16v2.667h5.333zM8 10.667v2.666h2.667v-2.666zm2.667 2.666V16h2.666v-2.667zm2.666 0H16v-2.666h-2.667z"/>' },
  siliconcloud: { v: "0 0 24 24", c: "#5B4BFF", d: '<path d="M22.956 6.521H12.522c-.577 0-1.044.468-1.044 1.044v3.13c0 .577-.466 1.044-1.043 1.044H1.044c-.577 0-1.044.467-1.044 1.044v4.174C0 17.533.467 18 1.044 18h10.434c.577 0 1.044-.467 1.044-1.043v-3.13c0-.578.466-1.044 1.043-1.044h9.391c.577 0 1.044-.467 1.044-1.044V7.565c0-.576-.467-1.044-1.044-1.044z"/>' },
  openrouter: { v: "0 0 24 24", c: "#7689A4", d: '<path d="M16.778 1.844v1.919q-.569-.026-1.138-.032-.708-.008-1.415.037c-1.93.126-4.023.728-6.149 2.237-2.911 2.066-2.731 1.95-4.14 2.75-.396.223-1.342.574-2.185.798-.841.225-1.753.333-1.751.333v4.229s.768.108 1.61.333c.842.224 1.789.575 2.185.799 1.41.798 1.228.683 4.14 2.75 2.126 1.509 4.22 2.11 6.148 2.236.88.058 1.716.041 2.555.005v1.918l7.222-4.168-7.222-4.17v2.176c-.86.038-1.611.065-2.278.021-1.364-.09-2.417-.357-3.979-1.465-2.244-1.593-2.866-2.027-3.68-2.508.889-.518 1.449-.906 3.822-2.59 1.56-1.109 2.614-1.377 3.978-1.466.667-.044 1.418-.017 2.278.02v2.176L24 6.014Z"/>' },
  deepseek: { v: "0 0 24 24", c: "#5181FE", d: '<path d="M23.748 4.651c-.254-.124-.364.113-.512.233-.051.04-.094.09-.137.137-.372.397-.806.657-1.373.626-.829-.046-1.537.214-2.163.848-.133-.782-.575-1.248-1.247-1.548-.352-.155-.708-.311-.955-.65-.172-.24-.219-.509-.305-.774-.055-.16-.11-.323-.293-.35-.2-.031-.278.136-.356.276-.313.572-.434 1.202-.422 1.84.027 1.436.633 2.58 1.838 3.393.137.094.172.187.129.323-.082.28-.18.553-.266.833-.055.179-.137.218-.328.14a5.5 5.5 0 0 1-1.737-1.179c-.857-.828-1.631-1.743-2.597-2.46a12 12 0 0 0-.689-.47c-.985-.957.13-1.743.387-1.836.27-.098.094-.433-.778-.428-.872.003-1.67.295-2.687.685a3 3 0 0 1-.465.136 9.6 9.6 0 0 0-2.883-.101c-1.885.21-3.39 1.1-4.497 2.622C.082 8.776-.231 10.854.152 13.02c.403 2.284 1.568 4.175 3.36 5.653 1.857 1.533 3.997 2.284 6.438 2.14 1.482-.085 3.132-.284 4.994-1.86.47.234.962.328 1.78.398.629.058 1.235-.031 1.705-.129.735-.155.684-.836.418-.961-2.155-1.004-1.682-.595-2.112-.926 1.095-1.295 2.768-3.598 3.284-6.733.05-.346.115-.834.108-1.114-.004-.171.035-.238.23-.257a4.2 4.2 0 0 0 1.545-.475c1.397-.763 1.96-2.016 2.093-3.517.02-.23-.004-.467-.247-.588M11.58 18.168c-2.088-1.642-3.101-2.183-3.52-2.16-.39.024-.32.472-.234.763.09.288.207.487.371.74.114.167.192.416-.113.603-.673.416-1.842-.14-1.897-.168-1.361-.801-2.5-1.86-3.301-3.306-.775-1.393-1.225-2.888-1.299-4.482-.02-.385.094-.522.477-.592a4.7 4.7 0 0 1 1.53-.038c2.131.311 3.946 1.264 5.467 2.774.868.86 1.525 1.887 2.202 2.89.72 1.066 1.494 2.082 2.48 2.915.348.291.626.513.892.677-.802.09-2.14.109-3.055-.615zm1.001-6.44a.306.306 0 0 1 .415-.287.3.3 0 0 1 .113.074.3.3 0 0 1 .086.214c0 .17-.136.307-.308.307a.303.303 0 0 1-.306-.307m3.11 1.596c-.2.081-.4.151-.591.16a1.25 1.25 0 0 1-.798-.254c-.274-.23-.47-.358-.551-.758a1.7 1.7 0 0 1 .015-.588c.07-.327-.007-.537-.238-.727-.188-.156-.426-.199-.689-.199a.6.6 0 0 1-.254-.078.253.253 0 0 1-.114-.358 1 1 0 0 1 .192-.21c.356-.202.767-.136 1.146.016.352.144.618.408 1.001.782.392.451.462.576.685.915.176.264.336.536.446.848.066.194-.02.353-.25.45"/>' },
  moonshot: { v: "0 0 24 24", c: "#000000", d: '<path d="m1.053 16.91 9.538 2.55a21 20.981 0 0 0 .06 2.031l5.956 1.592a12 11.99 0 0 1-15.554-6.172m-1.02-5.79 11.352 3.035a21 20.981 0 0 0-.469 2.01l10.817 2.89a12 11.99 0 0 1-1.845 2.004L.658 15.918a12 11.99 0 0 1-.625-4.796m1.593-5.146L13.573 9.17a21 20.981 0 0 0-1.01 1.874l11.297 3.02a21 20.981 0 0 1-.67 2.362l-11.55-3.087L.125 10.26a12 11.99 0 0 1 1.499-4.285ZM6.067 1.58l11.285 3.016a21 20.981 0 0 0-1.688 1.719l7.824 2.091a21 20.981 0 0 1 .513 2.664L2.107 5.218a12 11.99 0 0 1 3.96-3.638M21.68 4.866 7.222 1.003A12 11.99 0 0 1 21.68 4.866"/>' },
  qwen: { v: "0 0 24 24", c: "#6950EF", d: '<path d="M23.919 14.545 20.817 9.17l1.47-2.544a.56.56 0 0 0 0-.566l-1.633-2.83a.57.57 0 0 0-.49-.283h-6.207L12.487.402a.57.57 0 0 0-.49-.284H8.732a.56.56 0 0 0-.49.284L5.139 5.775h-2.94a.56.56 0 0 0-.49.284L.077 8.887a.56.56 0 0 0 0 .567L3.18 14.83l-1.47 2.545a.56.56 0 0 0 0 .566l1.634 2.83a.57.57 0 0 0 .49.283h6.205l1.47 2.545a.57.57 0 0 0 .49.284h3.266a.57.57 0 0 0 .49-.284l3.104-5.375h2.94a.57.57 0 0 0 .49-.283l1.634-2.828a.55.55 0 0 0-.004-.568M8.733.686l1.634 2.828-1.634 2.828H21.8L20.164 9.17H7.425L5.63 6.06Zm1.306 19.801-6.205-.002 1.634-2.83h3.265L2.201 6.344h3.267q3.182 5.517 6.367 11.032zm10.124-5.66L18.53 12l-6.532 11.315-1.634-2.83c2.129-3.673 4.25-7.351 6.373-11.028h3.592l3.102 5.374z"/>' },
  zhipu: { v: "0 0 24 24", c: "#3859FF", d: '<path d="M11.991 23.503a.24.24 0 00-.244.248.24.24 0 00.244.249.24.24 0 00.245-.249.24.24 0 00-.22-.247l-.025-.001zM9.671 5.365a1.697 1.697 0 011.099 2.132l-.071.172-.016.04-.018.054c-.07.16-.104.32-.104.498-.035.71.47 1.279 1.186 1.314h.366c1.309.053 2.338 1.173 2.286 2.523-.052 1.332-1.152 2.38-2.478 2.327h-.174c-.715.018-1.274.64-1.239 1.368 0 .124.018.23.053.337.209.373.54.658.96.8.75.23 1.517-.125 1.9-.782l.018-.035c.402-.64 1.17-.96 1.92-.711.854.284 1.378 1.226 1.099 2.167a1.661 1.661 0 01-2.077 1.102 1.711 1.711 0 01-.907-.711l-.017-.035c-.2-.323-.463-.58-.851-.711l-.056-.018a1.646 1.646 0 00-1.954.746 1.66 1.66 0 01-1.065.764 1.677 1.677 0 01-1.989-1.279c-.209-.906.332-1.83 1.257-2.043a1.51 1.51 0 01.296-.035h.018c.68-.071 1.151-.622 1.116-1.333a1.307 1.307 0 00-.227-.693 2.515 2.515 0 01-.366-1.403 2.39 2.39 0 01.366-1.208c.14-.195.21-.444.227-.693.018-.71-.506-1.261-1.186-1.332l-.07-.018a1.43 1.43 0 01-.299-.07l-.05-.019a1.7 1.7 0 01-1.047-2.114 1.68 1.68 0 012.094-1.101zm-5.575 10.11c.26-.264.639-.367.994-.27.355.096.633.379.728.74.095.362-.007.748-.267 1.013-.402.41-1.053.41-1.455 0a1.062 1.062 0 010-1.482zm14.845-.294c.359-.09.738.024.992.297.254.274.344.665.237 1.025-.107.36-.396.634-.756.718-.551.128-1.1-.22-1.23-.781a1.05 1.05 0 01.757-1.26zm-.064-4.39c.314.32.49.753.49 1.206 0 .452-.176.886-.49 1.206-.315.32-.74.5-1.185.5-.444 0-.87-.18-1.184-.5a1.727 1.727 0 010-2.412 1.654 1.654 0 012.369 0zm-11.243.163c.364.484.447 1.128.218 1.691a1.665 1.665 0 01-2.188.923c-.855-.36-1.26-1.358-.907-2.228a1.68 1.68 0 011.33-1.038c.593-.08 1.183.169 1.547.652zm11.545-4.221c.368 0 .708.2.892.524.184.324.184.724 0 1.048a1.026 1.026 0 01-.892.524c-.568 0-1.03-.47-1.03-1.048 0-.579.462-1.048 1.03-1.048zm-14.358 0c.368 0 .707.2.891.524.184.324.184.724 0 1.048a1.026 1.026 0 01-.891.524c-.569 0-1.03-.47-1.03-1.048 0-.579.461-1.048 1.03-1.048zm10.031-1.475c.925 0 1.675.764 1.675 1.706s-.75 1.705-1.675 1.705-1.674-.763-1.674-1.705c0-.942.75-1.706 1.674-1.706zm-2.626-.684c.362-.082.653-.356.761-.718a1.062 1.062 0 00-.238-1.028 1.017 1.017 0 00-.996-.294c-.547.14-.881.7-.752 1.257.13.558.675.907 1.225.783zm0 16.876c.359-.087.644-.36.75-.72a1.062 1.062 0 00-.237-1.019 1.018 1.018 0 00-.985-.301 1.037 1.037 0 00-.762.717c-.108.361-.017.754.239 1.028.245.263.606.377.953.305l.043-.01zM17.19 3.5a.631.631 0 00.628-.64c0-.355-.279-.64-.628-.64a.631.631 0 00-.628.64c0 .355.28.64.628.64zm-10.38 0a.631.631 0 00.628-.64c0-.355-.28-.64-.628-.64a.631.631 0 00-.628.64c0 .355.279.64.628.64zm-5.182 7.852a.631.631 0 00-.628.64c0 .354.28.639.628.639a.63.63 0 00.627-.606l.001-.034a.62.62 0 00-.628-.64zm5.182 9.13a.631.631 0 00-.628.64c0 .355.279.64.628.64a.631.631 0 00.628-.64c0-.355-.28-.64-.628-.64zm10.38.018a.631.631 0 00-.628.64c0 .355.28.64.628.64a.631.631 0 00.628-.64c0-.355-.279-.64-.628-.64zm5.182-9.148a.631.631 0 00-.628.64c0 .354.279.639.628.639a.631.631 0 00.628-.64c0-.355-.28-.64-.628-.64zm-.384-4.992a.24.24 0 00.244-.249.24.24 0 00-.244-.249.24.24 0 00-.244.249c0 .142.122.249.244.249zM11.991.497a.24.24 0 00.245-.248A.24.24 0 0011.99 0a.24.24 0 00-.244.249c0 .133.108.236.223.247l.021.001zM2.011 6.36a.24.24 0 00.245-.249.24.24 0 00-.244-.249.24.24 0 00-.244.249.24.24 0 00.244.249zm0 11.263a.24.24 0 00-.243.248.24.24 0 00.244.249.24.24 0 00.244-.249.252.252 0 00-.244-.248zm19.995-.018a.24.24 0 00-.245.248.24.24 0 00.245.25.24.24 0 00.244-.25.252.252 0 00-.244-.248z"/>' },
  volcengine: { v: "0 0 24 24", c: "#1664FF", d: '<path d="M7.29 5.36L3.148 21.737a.215.215 0 00.203.261h8.29a.214.214 0 00.215-.261L7.7 5.359a.214.214 0 00-.41 0zM4.553 16.18l-1.406 5.558a.214.214 0 00.203.261h2.42-4.551a.214.214 0 01-.214-.26l2.275-8.961a.214.214 0 01.409 0l.864 3.402zM14.44.15a.214.214 0 00-.41 0L8.366 21.739a.214.214 0 00.214.261H19.9a.214.214 0 00.215-.261L14.44.151zM16.694 22h3.207a.215.215 0 00.214-.262l-1.839-6.993 1.164-4.592a.214.214 0 01.411 0l2.951 11.586a.214.214 0 01-.214.261h-5.894zM10.278 7.741L6.685 21.736a.214.214 0 00.214.264h7.17a.216.216 0 00.214-.166.216.216 0 000-.098L10.687 7.742a.214.214 0 00-.409 0z"/>' },
  hunyuan: { v: "0 0 24 24", c: "#0052D9", d: '<path d="M12 0c6.627 0 12 5.373 12 12s-5.373 12-12 12S0 18.627 0 12 5.373 0 12 0zm1.652 1.123l-.01-.001c.533.097 1.023.233 1.41.404 6.084 2.683 7.396 9.214 1.601 14.338a3.781 3.781 0 01-5.337-.328 3.654 3.654 0 01-.884-3.044c-1.934.6-3.295 2.305-3.524 4.45-.204 1.912.324 4.044 2.056 5.634l.245.067C10.1 22.876 11.036 23 12 23c6.075 0 11-4.925 11-11 0-5.513-4.056-10.08-9.348-10.877zM2.748 6.21c-.178.269-.348.536-.51.803l-.235.394.078-.167A10.957 10.957 0 001 12c0 4.919 3.228 9.083 7.682 10.49l.214.065C3.523 18.528 2.84 14.149 6.47 8.68A2.234 2.234 0 102.748 6.21zm10.157-5.172c4.408 1.33 3.61 5.41 2.447 6.924-.86 1.117-2.922 1.46-3.708 2.238-.666.657-1.077 1.462-1.212 2.291A5.303 5.303 0 0112 12.258a5.672 5.672 0 001.404-11.169 10.51 10.51 0 00-.5-.052z"/>' },
  minimax: { v: "0 0 24 24", c: "#E73562", d: '<path d="M11.43 3.92a.86.86 0 1 0-1.718 0v14.236a1.999 1.999 0 0 1-3.997 0V9.022a.86.86 0 1 0-1.718 0v3.87a1.999 1.999 0 0 1-3.997 0V11.49a.57.57 0 0 1 1.139 0v1.404a.86.86 0 0 0 1.719 0V9.022a1.999 1.999 0 0 1 3.997 0v9.134a.86.86 0 0 0 1.719 0V3.92a1.998 1.998 0 1 1 3.996 0v11.788a.57.57 0 1 1-1.139 0zm10.572 3.105a2 2 0 0 0-1.999 1.997v7.63a.86.86 0 0 1-1.718 0V3.923a1.999 1.999 0 0 0-3.997 0v16.16a.86.86 0 0 1-1.719 0V18.08a.57.57 0 1 0-1.138 0v2a1.998 1.998 0 0 0 3.996 0V3.92a.86.86 0 0 1 1.719 0v12.73a1.999 1.999 0 0 0 3.996 0V9.023a.86.86 0 1 1 1.72 0v6.686a.57.57 0 0 0 1.138 0V9.022a2 2 0 0 0-1.998-1.997"/>' },
  baidu: { v: "0 0 24 24", c: "#2932E1", d: '<path d="M9.154 0C7.71 0 6.54 1.658 6.54 3.707c0 2.051 1.171 3.71 2.615 3.71 1.446 0 2.614-1.659 2.614-3.71C11.768 1.658 10.6 0 9.154 0zm7.025.594C14.86.58 13.347 2.589 13.2 3.927c-.187 1.745.25 3.487 2.179 3.735 1.933.25 3.175-1.806 3.422-3.364.252-1.555-.995-3.364-2.362-3.674a1.218 1.218 0 0 0-.261-.03zM3.582 5.535a2.811 2.811 0 0 0-.156.008c-2.118.19-2.428 3.24-2.428 3.24-.287 1.41.686 4.425 3.297 3.864 2.617-.561 2.262-3.68 2.183-4.362-.125-1.018-1.292-2.773-2.896-2.75zm16.534 1.753c-2.308 0-2.617 2.119-2.617 3.616 0 1.43.121 3.425 2.988 3.362 2.867-.063 2.553-3.238 2.553-3.988 0-.745-.62-2.99-2.924-2.99zm-8.264 2.478c-1.424.014-2.708.925-3.323 1.947-1.118 1.868-2.863 3.05-3.112 3.363-.25.309-3.61 2.116-2.864 5.42.746 3.301 3.365 3.237 3.365 3.237s1.93.19 4.171-.31c2.24-.495 4.17.123 4.17.123s5.233 1.748 6.665-1.616c1.43-3.364-.808-5.109-.808-5.109s-2.99-2.306-4.736-4.798c-1.072-1.665-2.348-2.268-3.528-2.257zm-2.234 3.84l1.542.024v8.197H7.758c-1.47-.291-2.055-1.292-2.13-1.462-.072-.173-.488-.976-.268-2.343.635-2.049 2.447-2.196 2.447-2.196h1.81zm3.964 2.39v3.881c.096.413.612.488.612.488h1.614v-4.343h1.689v5.782h-3.915c-1.517-.39-1.59-1.465-1.59-1.465v-4.317zm-5.458 1.147c-.66.197-.978.708-1.05.928-.076.22-.247.78-.1 1.269.294 1.095 1.248 1.144 1.248 1.144h1.37v-3.34z"/>' },
  baichuan: { v: "0 0 24 24", c: "#1D4ED8", d: '<path d="M7.333 2h-3.2l-2 4.333V17.8L0 22h5.2l2.028-4.2L7.333 2zm7.334 0h-5.2v20h5.2V2zM16.8 7.733H22V22h-5.2V7.733zM22 2h-5.2v4.133H22V2z"/>' },
  stepfun: { v: "0 0 24 24", c: "#1A73E8", d: '<path d="M12 0C5.372 0 0 5.372 0 12s5.372 12 12 12 12-5.372 12-12S18.628 0 12 0zM8.762 19.614H4.376v-4.386h4.386v4.386zm5.423 0H9.798v-4.386h4.387v4.386zm0-5.42H9.798V9.81h4.387v4.386zm0-5.418H9.798V4.39h4.387v4.386zm5.422-.004h-4.386V4.386h4.386v4.386z"/>' },
  local: { v: "0 0 24 24", c: "#C26A45", d: '<path d="M4 4h16a1 1 0 0 1 1 1v4H3V5a1 1 0 0 1 1-1zM3 11h18v8a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z" opacity=".38"/><circle cx="7" cy="7" r="1.1"/><circle cx="12" cy="15.5" r="2.6"/>' },
  trae: { v: "0 0 24 24", c: "#0B9C50", d: '<path d="M24 20.5H3.5V17H0V3.5h24ZM3.5 17h17V7h-17Zm8.5-5-2.5 2.5L7 12l2.5-2.5Zm7 0-2.5 2.5L14 12l2.5-2.5z"/>' },
  opencode: { v: "0 0 24 24", c: "#000000", d: '<path d="M22 24H2V0h20zM17 4.8H7v14.4h10z"/>' },
  qoder: { v: "0 0 24 24", c: "#7B61FF", d: '<path d="M10.5 2a8.5 8.5 0 1 0 8.5 8.5h-3.3a5.2 5.2 0 1 1-5.2-5.2z"/><circle cx="17.6" cy="17.6" r="2.7"/>' },
  buddy: { v: "0 0 24 24", c: "#0052D9", d: '<circle cx="12" cy="7.4" r="4.2"/><path d="M3.4 22c0-4.75 3.85-8.6 8.6-8.6s8.6 3.85 8.6 8.6z"/>' },
  kilo: { v: "0 0 24 24", c: "#6C4CF1", d: '<path d="M3.4 2.4h4.2v19.2H3.4z"/><path d="M9.3 12 16.6 2.4h5.1L14.4 12l7.3 9.6h-5.1z"/>' },
  kiro: { v: "0 0 24 24", c: "#7C3AED", d: '<path d="M12 1.8a10.2 10.2 0 1 0 0 20.4 10.2 10.2 0 0 0 0-20.4zm0 3.1a7.1 7.1 0 1 1 0 14.2 7.1 7.1 0 0 1 0-14.2z"/><circle cx="12" cy="12" r="3.2"/>' },
  // Claude Code / Codex 官方图标（path 自带品牌 fill，不受外层 CSS fill 覆盖）
  claudecode: { v: "0 0 24 24", c: "#D97757", d: '<path clip-rule="evenodd" d="M20.998 10.949H24v3.102h-3v3.028h-1.487V20H18v-2.921h-1.487V20H15v-2.921H9V20H7.488v-2.921H6V20H4.487v-2.921H3V14.05H0V10.95h3V5h17.998v5.949zM6 10.949h1.488V8.102H6v2.847zm10.51 0H18V8.102h-1.49v2.847z" fill="#D97757" fill-rule="evenodd"/>' },
  codex: { v: "0 0 24 24", c: "#5B6CFF", d: '<path d="M19.503 0H4.496A4.496 4.496 0 000 4.496v15.007A4.496 4.496 0 004.496 24h15.007A4.496 4.496 0 0024 19.503V4.496A4.496 4.496 0 0019.503 0z" fill="#fff"/><path d="M9.064 3.344a4.578 4.578 0 012.285-.312c1 .115 1.891.54 2.673 1.275.01.01.024.017.037.021a.09.09 0 00.043 0 4.55 4.55 0 013.046.275l.047.022.116.057a4.581 4.581 0 012.188 2.399c.209.51.313 1.041.315 1.595a4.24 4.24 0 01-.134 1.223.123.123 0 00.03.115c.594.607.988 1.33 1.183 2.17.289 1.425-.007 2.71-.887 3.854l-.136.166a4.548 4.548 0 01-2.201 1.388.123.123 0 00-.081.076c-.191.551-.383 1.023-.74 1.494-.9 1.187-2.222 1.846-3.711 1.838-1.187-.006-2.239-.44-3.157-1.302a.107.107 0 00-.105-.024c-.388.125-.78.143-1.204.138a4.441 4.441 0 01-1.945-.466 4.544 4.544 0 01-1.61-1.335c-.152-.202-.303-.392-.414-.617a5.81 5.81 0 01-.37-.961 4.582 4.582 0 01-.014-2.298.124.124 0 00.006-.056.085.085 0 00-.027-.048 4.467 4.467 0 01-1.034-1.651 3.896 3.896 0 01-.251-1.192 5.189 5.189 0 01.141-1.6c.337-1.112.982-1.985 1.933-2.618.212-.141.413-.251.601-.33.215-.089.43-.164.646-.227a.098.098 0 00.065-.066 4.51 4.51 0 01.829-1.615 4.535 4.535 0 011.837-1.388zm3.482 10.565a.637.637 0 000 1.272h3.636a.637.637 0 100-1.272h-3.636zM8.462 9.23a.637.637 0 00-1.106.631l1.272 2.224-1.266 2.136a.636.636 0 101.095.649l1.454-2.455a.636.636 0 00.005-.64L8.462 9.23z" fill="url(#rsi-codex-grad)"/><defs><linearGradient gradientUnits="userSpaceOnUse" id="rsi-codex-grad" x1="12" x2="12" y1="3" y2="21"><stop stop-color="#B1A7FF"/><stop offset=".5" stop-color="#7A9DFF"/><stop offset="1" stop-color="#3941FF"/></linearGradient></defs><rect x=".35" y=".35" width="23.3" height="23.3" rx="4.2" fill="none" stroke="#CFC9BA" stroke-width=".7"/>' },
  joyclaw: { v: "0 0 24 24", c: "#E1251B", d: '<rect x="1" y="1" width="22" height="22" rx="5" fill="#E1251B"/><text x="12" y="15.6" text-anchor="middle" font-family="Arial,sans-serif" font-size="8.5" font-weight="700" fill="#ffffff">JD</text>' },
  huawei: { v: "0 0 24 24", c: "#CF0A2C", d: '<g fill="#CF0A2C"><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(32 12 14)"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(64 12 14)"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(96 12 14)"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(-32 12 14)"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(-64 12 14)"/><ellipse cx="12" cy="5.5" rx="1.5" ry="4.2" transform="rotate(-96 12 14)"/><rect x="7.5" y="17.6" width="9" height="2" rx="1"/></g>' },
  zcode: { v: "0 0 24 24", c: "#3859FF", d: '<path d="M5 3h14.5a1 1 0 0 1 .8 1.6L10.2 17H20v4H4.5a1 1 0 0 1-.8-1.6L12.8 7H5z"/>' },
  dots: { v: "0 0 24 24", c: "#8C8678", d: '<circle cx="5" cy="12" r="2.1"/><circle cx="12" cy="12" r="2.1"/><circle cx="19" cy="12" r="2.1"/>' },
  route: { v: "0 0 24 24", c: "#C26A45", d: '<path d="M2 5h4v14H2z"/><path d="M8 11h5v2H8z"/><path d="M13 5.5h4.5v5H13z"/><path d="M13 13.5h4.5v5H13z"/>' },
  // 具体模型品牌（模型 id 推断用）：带 stroke 的几何统一写内联 style="fill:none"，
  // 防止外层 CSS fill: var(--ico-c) 把空心描边填成实心块（CSS 优先级高于 fill 属性）。
  openai: { v: "0 0 24 24", c: "#10A37F", d: '<g style="fill:none" stroke="var(--ico-c)" stroke-width="1.8"><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2"/><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2" transform="rotate(60 12 12)"/><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2" transform="rotate(120 12 12)"/><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2" transform="rotate(180 12 12)"/><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2" transform="rotate(240 12 12)"/><rect x="8.8" y="2.4" width="6.4" height="10.2" rx="3.2" transform="rotate(300 12 12)"/></g>' },
  claude: { v: "0 0 24 24", c: "#D97757", d: '<g style="fill:none" stroke="var(--ico-c)" stroke-width="2.1" stroke-linecap="round"><path d="M12 3v18M3 12h18M5.64 5.64l12.72 12.72M18.36 5.64L5.64 18.36"/></g><g style="fill:none" stroke="var(--ico-c)" stroke-width="1.7" stroke-linecap="round"><path d="M9.2 4.2l5.6 15.6M4.2 14.8l15.6-5.6M14.8 4.2L9.2 19.8M4.2 9.2l15.6 5.6"/></g>' },
  gemini: { v: "0 0 24 24", c: "#4285F4", d: '<path d="M12 1.4c.72 5.9 4.7 9.88 10.6 10.6-5.9.72-9.88 4.7-10.6 10.6C11.28 16.7 7.3 12.72 1.4 12 7.3 11.28 11.28 7.3 12 1.4z"/>' },
  llama: { v: "0 0 24 24", c: "#0082FB", d: '<path d="M6.5 21V11l2-6.5 2.4 3.1 3.3-1.2 2.4 2.3-2.1 2.2v2.6l3.5 1.2V21h-2.4v-3.2H10V21H6.5z"/>' },
  mistral: { v: "0 0 24 24", c: "#FF7000", d: '<path d="M3 4h4v4h2V4h6v4h2V4h4v16h-4v-4h-4v4h-2v-4H7v4H3V4z"/>' },
  grok: { v: "0 0 24 24", c: "#52525B", d: '<path d="M4 3.5h4.2L20 20.5h-4.2L4 3.5z"/><path d="M20 3.5v5.2l-7.4 7.4-2.7-2.7L20 3.5z"/><path d="M4 15.3l3.2-3.2 2.7 2.7L4 20.5v-5.2z"/>' },
  cohere: { v: "0 0 24 24", c: "#39594D", d: '<path fill-rule="evenodd" d="M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20zm-5 11h7a2 2 0 0 1 0 4H7v-4zm3-7a5 5 0 0 1 5 5H7a5 5 0 0 1 3-5z"/>' },
};

// 平台名 → 图标 key。分组本身是数据驱动的（不硬编码平台名），
// 这里只决定「组头画哪个图标」，查不到就退化成三点标记。
const PLATFORM_ICONS = {
  "qoder": "qoder",
  "qoder-cn": "qoder",
  "trae": "trae",
  "trae-cn": "trae",
  "opencode": "opencode",
  "opencode-zen": "opencode",
  "workbuddy": "buddy",
  "kilo": "kilo",
  "kiro": "kiro",
  "qwenwork": "qwen",
  "qwen": "qwen",
  "dashscope": "qwen",
  "deepseek": "deepseek",
  "moonshot": "moonshot",
  "kimi": "moonshot",
  "zhipu": "zhipu",
  "bigmodel": "zhipu",
  "volcengine": "volcengine",
  "ark": "volcengine",
  "doubao": "volcengine",
  "hunyuan": "hunyuan",
  "minimax": "minimax",
  "baidu": "baidu",
  "qianfan": "baidu",
  "baichuan": "baichuan",
  "stepfun": "stepfun",
  "modelscope": "modelscope",
  "siliconflow": "siliconcloud",
  "siliconcloud": "siliconcloud",
  "openrouter": "openrouter",
  "openai": "openai",
  "anthropic": "claude",
  "claude": "claude",
  "google": "gemini",
  "gemini": "gemini",
  "meta": "llama",
  "llama": "llama",
  "mistral": "mistral",
  "grok": "grok",
  "xai": "grok",
  "cohere": "cohere",
  "ollama": "local",
  "workbuddy-ai": "buddy",
  "qoder-team": "qoder",
  "trae-global": "trae",
  "claudecode": "claudecode",
  "claude-code": "claudecode",
  "codex": "codex",
  "codex-cli": "codex",
  "gemini-cli": "gemini",
  "joyclaw": "joyclaw",
  "jd": "joyclaw",
  "zcode": "zcode",
  "z-ai": "zhipu",
  "officeace": "huawei",
  "huawei": "huawei",
  "dumate": "baidu",
  "dumate-plus": "baidu",
};

// 预设卡片用哪个图标：icon 字段优先；本地网关在 presets.py 里 icon 为空，
// 且不该为了图标去改数据字段——base_url 指向回环就认作本地网关。
function presetIconKey(p) {
  if (!p) return "";
  if (p.icon) return p.icon;
  return /^https?:\/\/(127\.0\.0\.1|localhost|::1|\[::1\])(:\d+)?/i.test(p.base_url || "") ? "local" : "";
}
// 平台 id / magpie 图标名 → ICONS key：先精确查表，再去 `-color` 等后缀，最后按厂商词根模糊归一。
// 这样新装的渠道变体（如 qoder-pro、workbuddy-ai）也能自动带上正确的厂家 Logo。
function platformIconKey(p) {
  const raw = String(p || "").trim().toLowerCase();
  if (p === MPICK_ROUTE_GROUP) return "route";
  if (!raw) return "";
  if (PLATFORM_ICONS[raw]) return PLATFORM_ICONS[raw];
  if (ICONS[raw] && raw !== "dots") return raw;
  const clean = raw.replace(/-(color|brand|text|icon)$/, "");
  if (PLATFORM_ICONS[clean]) return PLATFORM_ICONS[clean];
  if (ICONS[clean] && clean !== "dots") return clean;
  const fam = [
    ["workbuddy", "buddy"], ["codebuddy", "buddy"], ["buddy", "buddy"],
    ["qoder", "qoder"], ["trae", "trae"], ["qwen", "qwen"], ["dashscope", "qwen"],
    ["deepseek", "deepseek"], ["moonshot", "moonshot"], ["kimi", "moonshot"],
    ["claudecode", "claudecode"], ["claude-code", "claudecode"], ["claude", "claude"],
    ["codex", "codex"], ["openai", "openai"], ["anthropic", "claude"],
    ["gemini", "gemini"], ["google", "gemini"], ["modelscope", "modelscope"],
    ["opencode", "opencode"], ["kiro", "kiro"], ["kilo", "kilo"],
    ["zhipu", "zhipu"], ["glm", "zhipu"], ["bigmodel", "zhipu"], ["zcode", "zcode"],
    ["volc", "volcengine"], ["doubao", "volcengine"], ["hunyuan", "hunyuan"],
    ["minimax", "minimax"], ["baidu", "baidu"], ["dumate", "baidu"],
    ["joyclaw", "joyclaw"], ["huawei", "huawei"], ["openrouter", "openrouter"],
    ["silicon", "siliconcloud"], ["mistral", "mistral"], ["llama", "llama"], ["grok", "grok"],
  ];
  for (const [kw, key] of fam) {
    if (clean.indexOf(kw) !== -1) return key;
  }
  return "";
}

// 统一渲染。key 查不到返回 ""（调用方退回首字母方块，不留空位）。
function iconSvg(key, cls) {
  const o = ICONS[key];
  if (!o) return "";
  return `<svg class="${cls || "vico"}" viewBox="${o.v}" style="--ico-c:${o.c || "currentColor"}" aria-hidden="true">${o.d}</svg>`;
}

// 渠道/插件 Logo 统一渲染：插件自带 data:image 图标优先（如 JoyClaw 官方红标），
// 其次按 provider id / magpie 图标名映射内联品牌 SVG，最后退回首字母色块（与模型 Logo 同风格）。
const PROVIDER_LOGO_COLORS = ["#5B6CFF", "#0E9F8A", "#C26A45", "#8B5CF6", "#D97757", "#2F855A", "#B7791F", "#3B6E8C"];
function providerLogoHtml(providerId, icon, name, cls) {
  const c = cls || "vico mico";
  const ic = String(icon || "").trim();
  if (ic.indexOf("data:image/") === 0 && ic.length < 250000) {
    return `<img class="${escAttr(c)} provider-img-logo" src="${escAttr(ic)}" alt="" aria-hidden="true" />`;
  }
  const key = platformIconKey(providerId) || platformIconKey(ic);
  const svg = iconSvg(key, c);
  if (svg) return svg;
  const label = String(name || providerId || ic || "?").trim();
  let h = 0;
  for (let i = 0; i < label.length; i++) h = (h * 31 + label.charCodeAt(i)) >>> 0;
  const ch = (label[0] || "?").toUpperCase();
  return `<span class="${escAttr(c)} mico-mono" style="background:${PROVIDER_LOGO_COLORS[h % PROVIDER_LOGO_COLORS.length]}" aria-hidden="true">${esc(ch)}</span>`;
}
window.RSI_ICON_SVG = iconSvg;
window.RSI_PLATFORM_ICON_KEY = platformIconKey;
window.RSI_PROVIDER_LOGO = providerLogoHtml;

// 具体模型 → 品牌图标 key。为什么必须看模型名本身：网关（如本地 magpie 的 112 个模型）
// 所有 /v1/models 项 owned_by 都是 system，platform 无法区分 deepseek/glm/minimax；
// 且 auto/<model> 路由组要剥掉 auto/ 看尾段（auto/deepseek-* → DeepSeek，而不是 route 图标）。
// 顺序即优先级：先具体模型族，再回退平台/供应商。
const MODEL_BRAND_RULES = [
  ["deepseek", /deepseek/i],
  ["zhipu", /(^|[\/_.-])(glm|chatglm|cogview)[-_0-9.]/i],
  ["moonshot", /(kimi|moonshot)/i],
  ["minimax", /(minimax|^abab|\/abab)/i],
  ["qwen", /(qwen|qwq-|qvq-)/i],
  ["volcengine", /(doubao|seedream|seedance|bytedance)/i],
  ["hunyuan", /hunyuan/i],
  ["baidu", /(ernie|wenxin)/i],
  ["baichuan", /baichuan/i],
  ["stepfun", /(^|[\/_.-])step[-_]?\d/i],
  ["claude", /(claude|anthropic)/i],
  ["gemini", /(gemini|gemma)/i],
  ["llama", /(llama|meta-llama)/i],
  ["mistral", /(mistral|mixtral|codestral|ministral|pixtral)/i],
  ["grok", /grok/i],
  ["cohere", /(command-r|cohere)/i],
  ["openai", /(gpt-|openai|chatgpt|codex|(^|[\/_.-])o[134](?:[-_.]|$)|gpt_oss)/i],
];

function modelBrandKey(model, platform) {
  const s = String(model || "").trim();
  if (s) {
    for (const [key, re] of MODEL_BRAND_RULES) {
      if (re.test(s)) return key;
    }
  }
  // auto/xxx 或 group/xxx 路由组没认出具体品牌 → 画路由图标；否则回退平台图标
  if (/^(auto|group)\//i.test(s)) return "route";
  return platformIconKey(platform) || (platform === "openai" ? "openai" : "");
}

const MLOGO_COLORS = ["#5B6CFF", "#0E9F8A", "#C26A45", "#8B5CF6", "#D97757", "#2F855A", "#B7791F", "#3B6E8C"];
function modelLogoHtml(model, platform, cls) {
  const key = modelBrandKey(model, platform);
  const svg = iconSvg(key, cls || "mico");
  if (svg) return svg;
  const s = String(model || "?").replace(/^(auto|group)\//i, "");
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0;
  const c = MLOGO_COLORS[h % MLOGO_COLORS.length];
  const ch = (s[0] || "?").toUpperCase();
  return `<span class="${cls || "mico"} mico-mono" style="background:${c}" aria-hidden="true">${esc(ch)}</span>`;
}
window.RSI_MODEL_ICON_KEY = modelBrandKey;
window.RSI_MODEL_LOGO = modelLogoHtml;
window.RSI_PICK_MODEL = function (m) { mpickSelect(m); };


function mpickStore(k) { try { return JSON.parse(localStorage.getItem(k) || "null"); } catch (e) { return null; } }
function mpickSave(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) { /* 隐私模式写不进：只留内存态，不报错 */ } }
function mpickPins() {
  const v = mpickStore(MPICK_PIN_KEY);
  return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
}
function mpickOpenState() {
  if (!mpickState.open) {
    const v = mpickStore(MPICK_OPEN_KEY);
    mpickState.open = v && typeof v === "object" ? v : {};
  }
  return mpickState.open;
}
function mpickPlatform(name) {
  const m = mpickState.meta.get(name) || {};
  // route 标记来自 adapter 的 models_meta；adapter 未重启（或站点无 meta）时按 id 前缀兜底，
  // 保证「路由组」栏位在降级态也不与平台栏混在一起。
  if (m.route === "auto" || (!m.platform && (name.indexOf("auto/") === 0 || name.indexOf("group/") === 0))) return MPICK_ROUTE_GROUP;
  return m.platform || (name.indexOf("/") > 0 ? name.split("/")[0] : "其他");
}
function mpickSelect(name) {
  const sel = $("llm-model");
  ensureCustomOption(sel);
  if ([...sel.options].some((o) => o.value === name)) { sel.value = name; $("llm-model-custom").value = ""; }
  else { sel.value = "__custom__"; $("llm-model-custom").value = name; }
  // 关键：把 lastSyncedModel 同步到用户选择。后台 autoSyncModels() 用它作 keep 回写
  // select.value；不同步就会在任意一次自动同步后把未保存的选择静默改回服务端旧模型。
  lastSyncedModel = curModelName();
  syncModelField();
  updateCtxHint();
  sel.dispatchEvent(new Event("change"));  // modelPicked / rgRenderMissing / 高亮重画都挂在这上面
}
function mpickPaintCur() {
  const el = $("llm-model-cur");
  if (!el) return;
  const n = curModelName();
  if (!n) { el.className = "mpick-cur"; el.textContent = "未选择"; return; }
  const m = mpickState.meta.get(n) || {};
  const miss = mpickState.models.length > 0 && !mpickState.models.includes(n);
  const tags = [m.platform || "", m.ctx_limit ? fmtCtx(m.ctx_limit) : "", m.route === "auto" ? "路由组" : ""]
    .filter(Boolean).join(" · ");
  el.className = "mpick-cur" + (miss ? " warn" : "");
  el.innerHTML = modelLogoHtml(n, m.platform, "mico")
    + `<b>${esc(n)}</b>`
    + (tags ? ` <span class="mpick-tag">${esc(tags)}</span>` : "")
    + (miss ? ` <span class="mpick-tag">不在当前目录</span>` : "");
}
function mpickPaintPins() {
  const box = $("mpick-pins");
  if (!box) return;
  const pins = mpickPins();
  const cur = curModelName();
  if (!pins.length) {
    box.innerHTML = `<span class="hint" style="margin:0">还没有常用模型——在下面「全部模型」里点星标加入（存在本机浏览器）</span>`;
    return;
  }
  box.innerHTML = pins.map((n) => {
    const miss = mpickState.models.length > 0 && !mpickState.models.includes(n);
    const title = (mpickState.meta.get(n) || {}).display_name || n;
    const pm = mpickState.meta.get(n) || {};
    return `<span class="chip${n === cur ? " on" : ""}${miss ? " miss" : ""}" data-pin-pick="${escAttr(n)}"`
      + ` title="${escAttr(title + (miss ? "（该模型已不在当前目录）" : ""))}">${modelLogoHtml(n, pm.platform, "mico")}${esc(n)}`
      + `<button type="button" class="chip-x" data-unpin="${escAttr(n)}" title="移出常用">${ICO.x}</button></span>`;
  }).join("");
}
function mpickPaintGroups() {
  const box = $("mpick-all");
  if (!box) return;
  const q = (($("mpick-q") || {}).value || "").trim().toLowerCase();
  const open = mpickOpenState();
  const cur = curModelName();
  const pins = mpickPins();
  const groups = new Map();
  for (const n of mpickState.models) {
    const p = mpickPlatform(n);
    if (!groups.has(p)) groups.set(p, []);
    groups.get(p).push(n);
  }
  // 平台顺序：路由组置顶（网关特有的选择面），其余按模型数量降序——常用平台先看到
  const keys = [...groups.keys()].sort((a, b) => {
    if (a === MPICK_ROUTE_GROUP || b === MPICK_ROUTE_GROUP) return a === MPICK_ROUTE_GROUP ? -1 : 1;
    return groups.get(b).length - groups.get(a).length || a.localeCompare(b);
  });
  const hit = (n) => {
    if (!q) return true;
    const m = mpickState.meta.get(n) || {};
    return n.toLowerCase().includes(q)
      || mpickPlatform(n).toLowerCase().includes(q)
      || String(m.display_name || "").toLowerCase().includes(q);
  };
  const parts = [];
  let shown = 0;
  for (const p of keys) {
    const names = groups.get(p).filter(hit);
    if (!names.length) continue;
    shown += names.length;
    // 折叠默认：有搜索词全展开（否则搜到了还得点开一层）；平台少（≤4）全展开；
    // 其余只展开路由组与「当前模型所在平台」——152 项一次摊开正是这轮要解决的乱
    const isOpen = q ? true
      : (p in open ? !!open[p] : (keys.length <= 4 || p === MPICK_ROUTE_GROUP || names.indexOf(cur) >= 0));
    parts.push(`<div class="mpick-group${isOpen ? "" : " shut"}" data-grp="${escAttr(p)}">`
      + `<div class="mpick-gh"><span class="chev"></span>`
      + iconSvg(platformIconKey(p), "mpick-gi")
      + `<span class="mpick-gn">${esc(p)}</span><span class="mpick-gc">${names.length}</span></div>`
      + `<div class="mpick-gb"${isOpen ? "" : " hidden"}>`
      + names.map((n) => {
          const m = mpickState.meta.get(n) || {};
          const pinned = pins.indexOf(n) >= 0;
          const extra = [m.ctx_limit ? fmtCtx(m.ctx_limit) : "", m.route === "auto" ? "auto" : ""].filter(Boolean).join(" · ");
          return `<div class="mpick-item${n === cur ? " on" : ""}" data-pick="${escAttr(n)}">`
            + modelLogoHtml(n, m.platform, "mico")
            + `<span class="mpick-nm">${esc(n)}</span>`
            + (m.display_name && m.display_name !== n ? `<span class="mpick-dn">${esc(m.display_name)}</span>` : "")
            + (extra ? `<span class="mpick-tag">${esc(extra)}</span>` : "")
            + `<button type="button" class="mpick-star${pinned ? " on" : ""}" data-pin="${escAttr(n)}"`
            + ` title="${pinned ? "移出常用" : "加入常用"}">${pinned ? ICO.starOn : ICO.star}</button></div>`;
        }).join("")
      + `</div></div>`);
  }
  box.innerHTML = parts.length
    ? (q ? `<p class="hint" style="margin:0 0 6px">匹配 ${shown} / ${mpickState.models.length} 个</p>` : "") + parts.join("")
    : `<p class="hint" style="margin:0">没有匹配的模型${q ? `（关键词「${esc(q)}」）` : "：目录为空，点上方「保存并拉取」"}</p>`;
}
function mpickRender(models, meta, cur) {
  mpickState.models = Array.isArray(models) ? models : [];
  mpickState.meta = new Map((Array.isArray(meta) ? meta : [])
    .filter((m) => m && typeof m.name === "string")
    .map((m) => [m.name, m]));
  mpickPaintCur();
  mpickPaintPins();
  mpickPaintGroups();
}
// 只切「当前选中」高亮，不碰 DOM 结构：change 事件高频（每次选模型/自动同步回显都触发），
// 全量重建 152 项目录树是设置页卡顿的主因。结构只在 mpickRender（目录真变了）时重建。
function mpickHighlight() {
  const cur = curModelName();
  const box = $("mpick-all");
  if (box) for (const it of box.querySelectorAll(".mpick-item")) {
    it.classList.toggle("on", it.dataset.pick === cur);
  }
  const pins = $("mpick-pins");
  if (pins) for (const c of pins.querySelectorAll(".chip")) {
    c.classList.toggle("on", c.dataset.pinPick === cur);
  }
}
(function bindMpick() {
  const all = $("mpick-all"), pins = $("mpick-pins");
  if (!all || !pins) return;  // 老页面（未带 P7 结构）直接跳过，不影响既有下拉
  const q = $("mpick-q");
  // 搜索输入防抖：连续敲键只在停手 120ms 后重绘一次分组，避免每个字符都重建目录树
  if (q) {
    let qTimer = 0;
    q.addEventListener("input", () => { clearTimeout(qTimer); qTimer = setTimeout(mpickPaintGroups, 120); });
  }
  pins.addEventListener("click", (e) => {
    const x = e.target.closest("[data-unpin]");
    if (x) {   // 移出：点 ✕ 不触发选中
      e.stopPropagation();
      mpickSave(MPICK_PIN_KEY, mpickPins().filter((n) => n !== x.dataset.unpin).slice(0, MPICK_PIN_MAX));
      mpickPaintPins(); mpickPaintGroups();
      return;
    }
    const c = e.target.closest("[data-pin-pick]");
    if (c) mpickSelect(c.dataset.pinPick);
  });
  all.addEventListener("click", (e) => {
    const st = e.target.closest("[data-pin]");
    if (st) {  // 星标开合：不能顺带把模型切了
      e.stopPropagation();
      const n = st.dataset.pin;
      const cur = mpickPins();
      const next = cur.indexOf(n) >= 0 ? cur.filter((x) => x !== n) : cur.concat([n]).slice(0, MPICK_PIN_MAX);
      mpickSave(MPICK_PIN_KEY, next);
      mpickPaintPins(); mpickPaintGroups();
      return;
    }
    const gh = e.target.closest(".mpick-gh");
    if (gh) {
      const g = gh.parentElement, body = g.querySelector(".mpick-gb");
      const nowOpen = body.hidden;
      body.hidden = !nowOpen;
      mpickOpenState()[g.dataset.grp] = nowOpen;
      mpickSave(MPICK_OPEN_KEY, mpickOpenState());
      gh.querySelector(".chev").textContent = "";
      g.classList.toggle("shut", !nowOpen);
      return;
    }
    const it = e.target.closest("[data-pick]");
    if (it) mpickSelect(it.dataset.pick);
  });
  // 模型从别处变化（自动同步、保存回显、自定义输入）→ 只切高亮，目录结构不动
  $("llm-model").addEventListener("change", () => { mpickPaintCur(); mpickHighlight(); });
  $("llm-model-custom").addEventListener("input", mpickPaintCur);
  mpickRender([], [], "");
})();
// ── 保存并拉取模型（③）：先热应用当前表单，再读**那个站点**的 /v1/models ──────
// 为什么必须先写配置：适配器的 models() 只读已生效的 env（LLM_BASE_URL / OPENAI_API_KEY），
// 完全不看请求里的 base_url/api_key（providers/openai_compat.py models() 直接
// httpx.get(f"{base_url}/models")，base_url 来自 resolve_openai() 的 env）。
// 所以「从上游站点拉模型」这件事在现有契约下只有一条路：PUT /api/config（configure op
// 热应用）→ GET /api/models。旧按钮只做了后半步，读到的永远是网关自己那份目录，
// 名字叫「拉取模型」却什么都没从站点拉——这就是名不符实。
// 按钮文案因此改成「保存并拉取」，它确实会落盘（与 #llm-save 同一份 body）。
async function fetchModels(silent) {
  const btn = $("llm-fetch-models");
  const prev = btn ? btn.textContent : "";
  if (!silent && btn) { btn.disabled = true; btn.textContent = "保存并拉取中…"; }
  const site = siteById($("llm-site").value);
  try {
    if (!silent) {
      await api("PUT", "/api/config", llmSaveBody());
      rememberSiteKey();
    }
    // 不带 ?provider=：读**服务端已保存**的那份配置，与自动同步同一口径，
    // 避免「保存的是 A、拉的是 UI 上的 B」两条源相冲。
    const gen = ++catalogGen;
    const v = await api("GET", "/api/models");
    if (gen !== catalogGen) return;
    if (v && v.ok && Array.isArray(v.models) && v.models.length) {
      // 当前模型不在新目录里时保留为自定义值——否则「拉取」会顺手把用户选的模型换成
      // 第一个，用户再点保存就悄悄换掉了模型。
      applyModelCatalog(v.models, v.models_meta, curModelName());
      if (!silent) {
        const who = site ? (site.short || site.name) : "当前站点";
        flash("llm-flash", true, `已从 ${who} 拉取 ${v.models.length} 个模型；auto 组的成员缺口见下方「路由组」`);
      }
      // 目录变了 → 组的成员可用性也变了：清掉 options 缓存逼 rgLoad 重读，再重算配对差异。
      rgState.options = null;
      if (rgState.loaded) rgLoad();
    } else if (!silent) {
      flash("llm-flash", false, "未返回模型列表：" + (v?.error?.message || "空"));
    }
  } catch (e) {
    if (!silent) flash("llm-flash", false, "保存并拉取失败：" + e.message);
  } finally {
    if (!silent && btn) { btn.disabled = false; btn.textContent = prev; }
    updateCtxHint();
  }
}
// 自动同步：按**服务端已保存**的 provider/base_url 拉目录（不带 provider 覆盖）
async function autoSyncModels(savedModel) {
  const cur = (savedModel ?? lastSyncedModel ?? "").trim();
  if (cur) lastSyncedModel = cur;
  if (syncing) { syncPending = lastSyncedModel; return false; }  // 别并发发第二次（两源相冲）
  syncing = true;
  const gen = ++catalogGen;
  modelCatalogStatus("", "");
  try {
    const v = await api("GET", "/api/models");
    if (gen !== catalogGen) return false; // 期间有更新的预览/拉取，丢弃旧结果
    if (v && v.ok && Array.isArray(v.models) && v.models.length) {
      applyModelCatalog(v.models, v.models_meta, lastSyncedModel);
      modelCatalogStatus("ok", `已按已保存配置同步 ${v.models.length} 个模型`);
      return true;
    }
    modelCatalogStatus("err", "模型目录为空：" + (v?.error?.message || "网关未返回 /v1/models 清单"));
    keepCurrentAsCustom(lastSyncedModel);
    return false;
  } catch (e) {
    if (gen !== catalogGen) return false;
    modelCatalogStatus("err", "自动同步模型目录失败：" + e.message);
    keepCurrentAsCustom(lastSyncedModel);
    return false;
  } finally {
    syncing = false;
    updateCtxHint();
    if (syncPending) { const p = syncPending; syncPending = ""; autoSyncModels(p); }
  }
}
// ── 表单预览拉取模型（不保存配置）──────────────────────────────────────────
// 与 autoSyncModels 分工：
//  - autoSyncModels 读服务端**已保存**配置（打开设置 / 保存后回显），决定实际生效目录；
//  - previewModels 按当前**未保存表单** post 到 /api/models（provider/base_url/api_key
//    请求级覆盖，llm-adapter 不写 env/config），用户选完平台、填完 key 就能看到该平台模型备选。
// 覆盖只进本次 models.list 请求，正在运行的对话仍用已保存配置，UI 预览不会改实际模型。
function isLoopbackBase(base) {
  return /^https?:\/\/(127\.0\.0\.1|localhost|::1|\[::1\])(:\d+)?/i.test(String(base || "").trim());
}
function schedulePreviewModels(delay) {
  if (previewTimer) clearTimeout(previewTimer);
  previewTimer = setTimeout(() => { previewTimer = null; previewModels(); }, delay == null ? 700 : delay);
}
async function previewModels() {
  if ($("llm-provider").value !== "openai") return false;
  const base = $("llm-base").value.trim();
  if (!base) {
    modelCatalogStatus("hint", "填写 base_url 与 api_key 后自动拉取该平台模型备选");
    return false;
  }
  const key = $("llm-key").value.trim();
  // 非本机回环的云平台必须有 key 才能列模型；先给提示，不空请求上游刷 401
  if (!isLoopbackBase(base) && !key) {
    modelCatalogStatus("hint", "填写 api_key 后自动拉取该平台模型备选");
    return false;
  }
  const gen = ++catalogGen;
  const body = { provider: "openai", base_url: base };
  if (key) body.api_key = key;
  modelCatalogStatus("hint", "正在拉取该平台模型目录…");
  try {
    const v = await api("POST", "/api/models", body);
    if (gen !== catalogGen) return false; // 已被更新的请求取代
    if (v && v.ok && Array.isArray(v.models) && v.models.length) {
      applyModelCatalog(v.models, v.models_meta, curModelName());
      const site = siteById($("llm-site").value);
      const who = site ? (site.short || site.name) : base;
      modelCatalogStatus("ok", `已从 ${who} 拉取 ${v.models.length} 个模型（保存后生效）`);
      rgState.options = null;
      if (rgState.loaded && isLoopbackBase(base)) rgLoad();
      return true;
    }
    modelCatalogStatus("err", "该站点未返回模型列表：" + (v?.error?.message || "空"), () => previewModels());
    return false;
  } catch (e) {
    if (gen !== catalogGen) return false;
    modelCatalogStatus("err", "拉取该平台模型失败：" + e.message, () => previewModels());
    return false;
  } finally {
    if (gen === catalogGen) updateCtxHint();
  }
}
// 失败兜底：当前模型继续以自定义值显示（不丢、不静默换成第一个）
function keepCurrentAsCustom(cur) {
  const keep = (cur ?? "").trim();
  if (!keep) return;
  const sel = $("llm-model");
  ensureCustomOption(sel);
  if (![...sel.options].some((o) => o.value === keep)) {
    sel.value = "__custom__"; $("llm-model-custom").value = keep;
    syncModelField();
  }
}
// 手动改动模型 → 记为「用户选过」，自动同步据此保留未保存的选择
$("llm-model").addEventListener("change", () => { modelPicked = true; });
$("llm-model-custom").addEventListener("input", () => { modelPicked = true; lastSyncedModel = curModelName(); });
function syncModelField() {
  const isCustom = $("llm-model").value === "__custom__";
  $("llm-model").style.display = isCustom ? "none" : "";
  const ci = $("llm-model-custom");
  ci.style.display = isCustom ? "" : "none";
  if (isCustom && !ci.value) ci.focus();
}
$("llm-model").addEventListener("change", () => { syncModelField(); updateCtxHint(); });
$("llm-model-custom").addEventListener("input", updateCtxHint);
$("llm-provider").addEventListener("change", () => {
    syncLlmFields();
    if ($("llm-provider").value !== "openai") return;
    // 切到 OpenAI 兼容族：按当前 base_url 反查站点（宫格高亮跟着走），并预览当前表单模型
    const sid = curSiteId();
    if (sid) { $("llm-site").value = sid; updateSiteLink(sid); renderVendorGrid(); }
    schedulePreviewModels(0);
  });
// L6 站点预设：一键切换 OpenAI 兼容站点（数据源 /api/presets → presets.py；保存 = configure 热应用，零重启）
let sitePresets = [];
window.RSI_SITE_PRESETS = () => sitePresets;
window.RSI_PRESET_ICON_KEY = presetIconKey;
async function loadPresets() {
  if (sitePresets.length) return;
  try {
    const v = await api("GET", "/api/presets");
    if (v && v.ok && Array.isArray(v.presets) && v.presets.length) {
      sitePresets = v.presets;
      const sel = $("llm-site");
      sel.innerHTML = "";
      for (const p of sitePresets) {
        const o = document.createElement("option");
        o.value = p.id; o.textContent = p.base_url ? p.name : `${p.name}（手填 base_url）`;
        sel.appendChild(o);
      }
      renderVendorGrid(); // 预设到位后铺宫格（同一份数据，不额外请求）
    }
  } catch (e) { /* 软依赖：拉不到则站点栏留空不阻塞 */ }
}
// 媒体站点图标钩子：media-site.js（后加载）只该「用」图标，不该「抄」一份 ICONS 表。
// 预设 id 与供应商 id 大多同名（modelscope / siliconflow / zhipu…），查不到再按平台名兜底。
window.RSI_ICON_KEY = function (id) {
  const k = String(id || "").toLowerCase();
  if (!k) return "";
  if (ICONS[k]) return k;
  return platformIconKey(k);
};
window.RSI_ICON_SVG = function (key, cls) {
  return iconSvg(key, cls || "vico");
};

// 能力总览行的图标填充钩子：壳（app-settings-shell.js）只铺 data-ico 空位，
// 它没有 ICONS 表也不该有——图形与配色只有本文件知道。壳每次重铺概览都会调一次，
// 所以顺序无关；已有子节点就跳过，重复调用不会叠图标。
window.RSI_FILL_ICONS = function (root) {
  if (!root || !root.querySelectorAll) return;
  root.querySelectorAll("[data-ico]").forEach((el) => {
    if (el.firstChild) return;
    const svg = iconSvg(el.getAttribute("data-ico"), "vico");
    if (svg) el.innerHTML = svg;
  });
};

// ── 供应商小程序网格：把站点预设渲染成一屏可点的卡片（对标 Cherry Studio 的供应商宫格）──
// 只做「呈现 + 切换」：点卡片 = 选中站点 + 填 base_url/key + 刷新上游状态，保存仍走既有
// #llm-save（PUT /api/config 热应用）。因此这里没有新增任何后端契约。
function renderVendorGrid() {
  const box = $("llm-vgrid");
  if (!box) return;
  const cur = curSiteId();
  // 除 custom（手填，base_url 为空）外全部进宫格——本地网关也在里面：它是这台机器
  // 唯一的零配置入口，藏在 13 个要登录的品牌之外只会让用户找不到它。
  // 图标不再要求 presets.py 的 icon 字段非空（本地网关那条 icon 就是空串），
  // 由 presetIconKey 按 base_url 推断；推断不出的才退回首字母方块。
  const cards = sitePresets.filter((p) => p.id !== "custom").map((p) => {
    // 卡片上写字用 short（presets.py 里的短名）：112px 的格子里全名会被省略号吃掉，
    // 「阿里百炼（兼容模式）」缩成「阿里百炼（兼…」正是要避免的那种丑。全名留在 title。
    const label = p.short ?? p.name ?? p.id;
    const glyph = iconSvg(presetIconKey(p), "vico")
      || `<span class="vico vico-none">${esc(label.slice(0, 1))}</span>`;
    const keyed = !!localStorage.getItem("react-agent:llmkey:" + p.id);
    const cls = "vcard" + (p.id === cur ? " on" : "") + (keyed ? " keyed" : "");
    const tip = (p.name ?? p.id) + (p.base_url ? "\n" + p.base_url : "\n需手填 base_url") + (keyed ? "\n已存 key" : "");
    return `<button type="button" class="${cls}" data-site="${escAttr(p.id)}" title="${escAttr(tip)}">${glyph}<span class="vname">${esc(label)}</span></button>`;
  });
  box.innerHTML = cards.join("");
}
function bindVendorGrid() {
  const box = $("llm-vgrid");
  if (!box) return;
  box.addEventListener("click", (e) => {
    const b = e.target.closest ? e.target.closest("[data-site]") : null;
    if (!b) return;
    const id = b.dataset.site;
    // ⑥b：卡片必须同时切 provider。原来只写站点下拉——provider 还停在 mock/ollama 时，
    // base_url 与 key 填好了却根本不走 OpenAI 兼容通道，保存后模型名对不上站点，
    // 用户看到的是「点了没反应」。所有预设都是 OpenAI 兼容协议，故统一切到 openai。
    const pv = $("llm-provider");
    if (pv && pv.value !== "openai") { pv.value = "openai"; syncLlmFields(); }
    const sel = $("llm-site");
    if (sel) sel.value = id;
    applySite(id);
    renderVendorGrid();
    refreshUpstream();
    // 选完平台立刻按当前表单（base_url + 记忆/预填 key）预览该平台模型备选
    schedulePreviewModels(0);
  });
}
bindVendorGrid();
function siteById(id) { return sitePresets.find((p) => p.id === id); }
function curSiteId() {
  const base = $("llm-base").value.trim().replace(/\/+$/, "");
  const hit = sitePresets.find((p) => p.base_url && p.base_url.replace(/\/+$/, "") === base);
  return hit ? hit.id : (sitePresets.length ? "custom" : "");
}
function applySite(id) {
  const p = siteById(id);
  if (!p) { $("llm-site-key-url").hidden = true; return; }
  if (p.base_url) {
    $("llm-base").value = p.base_url;
    const savedRaw = localStorage.getItem("react-agent:llmkey:" + p.id) || "";
    const saved = /^[\x21-\x7e]+$/.test(savedRaw) ? savedRaw : ""; // 非 ASCII（旧版中文 key_hint 误存）不回填
    if (saved) {
      $("llm-key").value = saved;
      $("llm-key").placeholder = `已记忆该站点 key（尾号 ${saved.slice(-4)}，可覆盖）`;
    } else if (p.key_hint) {
      $("llm-key").value = p.key_hint; // 免 key 站点：直接预填提示值（如 magpie 本地网关任意令牌）
      $("llm-key").placeholder = p.key_hint;
    } else {
      $("llm-key").value = "";
      $("llm-key").placeholder = "未保存过该站点 key";
    }
  } else {
    $("llm-base").value = ""; $("llm-key").value = "";
    $("llm-key").placeholder = "输入该站点 api_key";
  }
  updateSiteLink(id);
}
function updateSiteLink(id) {
  const p = siteById(id), link = $("llm-site-key-url");
  if (p && p.key_url) { link.href = p.key_url; link.hidden = false; } else link.hidden = true;
}
$("llm-site").addEventListener("change", () => {
  applySite($("llm-site").value);
  renderVendorGrid();
  refreshUpstream();
  schedulePreviewModels(0);
});
// api_key 填写后自动拉取该平台模型备选：失焦/回车立即拉，输入停顿 800ms 也拉（覆盖粘贴后不离开输入框）
$("llm-key").addEventListener("input", () => schedulePreviewModels(800));
$("llm-key").addEventListener("change", () => schedulePreviewModels(0));
$("llm-base").addEventListener("change", () => {
  const sid = curSiteId();
  if (sid) { $("llm-site").value = sid; updateSiteLink(sid); renderVendorGrid(); }
  refreshUpstream();
  schedulePreviewModels(0);
});
// ── 上游本地网关（magpie）：状态灯 + 一键启动 + 积分行 ──
// base_url 为本机回环时显示网关块；GET /api/upstream/status（探活 + /magpie/quotas），
// POST /api/upstream/start 幂等 spawn magpie serve。非 magpie 站点无 quotas 端点 → 积分行自然隐藏。
// 路由组（auto/*）归属：它们是**本地网关内部**的组，不是 host 的 provider 配置，
// 所以整块只在 base_url 指向回环网关时出现（与 #upstream-field 同一判据）。
// 切到 DeepSeek 直连时自动收起，避免「文本模型」栏里挂着一块与当前站点无关的网关内容。
function setRouteGroupVisible(on) {
  const head = $("rg-head"), body = $("sec-routegroups");
  if (head) head.hidden = !on;
  if (body) body.hidden = !on;
}
async function refreshUpstream() {
  const base = $("llm-base").value.trim();
  const local = /^https?:\/\/(127\.0\.0\.1|localhost|::1|\[::1\])(:\d+)?/i.test(base);
  const field = $("upstream-field"), quotas = $("upstream-quotas");
  if (!local) {
    field.hidden = true; quotas.hidden = true;
    const ck = $("upstream-checkin-field"); if (ck) ck.hidden = true;
    setRouteGroupVisible(false);
    return;
  }
  field.hidden = false;
  const ckf = $("upstream-checkin-field"); if (ckf) ckf.hidden = false;
  setRouteGroupVisible(true);
  refreshCheckinAccounts();
  const st = $("upstream-state");
  try {
    renderUpstream(await api("GET", "/api/upstream/status"));
  } catch (e) {
    st.textContent = "状态获取失败"; st.className = "up-state down";
    $("upstream-start").hidden = false; quotas.hidden = true;
  }
}
let lastUpstream = null;
function renderUpstream(v) {
  lastUpstream = v;
  const st = $("upstream-state"), q = $("upstream-quotas");
  st.textContent = v.up ? `运行中 · ${v.models ?? "?"} 个模型` : (v.note ? `未运行 · ${v.note}` : "未运行");
  st.className = "up-state " + (v.up ? "up" : "down");
  $("upstream-start").hidden = !!v.up;
  // 积分行：每账户一张卡（provider 名 + user + 各窗口剩余百分比/额度/重置日）
  // 分组而不是全平铺：23 个账号一次铺开会把「账号签到」「保存」全推到两屏之外，
  // 而用户来这一栏通常只想知道「有没有掉线的」。所以失效的永远露在最上面，
  // 正常的收进一张可展开的折叠里（展开状态记在 dataset，重渲染不丢）。
  const bad = [], good = [];
  for (const acc of (v.quotas?.data ?? [])) {
    const wins = (acc.windows ?? []).map((w) => {
      const reset = w.resetsAt ? `，${w.resetsAt.slice(5, 10)} 重置` : "";
      const pct = (w.limit > 0 && typeof w.amount === "number") ? Math.round(((w.limit - w.amount) / w.limit) * 100)
        : ((w.remaining ?? 0) + (w.used ?? 0) > 0 ? Math.round(((w.remaining ?? 0) / ((w.remaining ?? 0) + (w.used ?? 0))) * 100) : null);
      return pct == null ? `${w.name} ${w.display ?? ""}` : `${w.name} 剩 ${pct}%（${w.display ?? ""}${reset}）`;
    }).join("；");
    const name = esc(acc.name ?? acc.provider ?? "");
    const user = esc(acc.user ?? "");
    if (wins) { good.push(`<div class="upq"><b>${name}</b>（${user}）：${esc(wins)}</div>`); continue; }
    // 无窗口 ≠ 没数据：供应商吊销了 refresh token 时 accounts 返回 windows:[] + error。
    // 旧版 `if (wins)` 把这些账号整行丢掉，界面上 5 个 WorkBuddy 只剩 1 个有积分的那条，
    // 看起来像「只抓了一个账号」，实际是「另外 4 个抓取被拒」——必须显式说出来。
    const err = String(acc.error ?? "").trim();
    if (!err) continue;
    const pid = acc.provider ?? "";
    const btn = pid
      ? `<button type="button" class="btn ghost" data-relogin="${escAttr(pid)}" data-label="${escAttr(acc.name ?? pid)}">重新登录</button>`
      : "";
    bad.push(`<div class="upq bad"><b>${name}</b>（${user}）：登录已失效${btn}<div class="upq-err">${esc(err)}</div></div>`);
  }
  const parts = [];
  if (bad.length) parts.push(bad.join(""));
  if (good.length) {
    const open = q.dataset.restOpen === "1";
    parts.push(`<div class="upq-sum"><span>${good.length} 个账号额度正常</span>` +
      `<button type="button" class="btn ghost upq-toggle">${open ? "收起" : "展开全部"}</button></div>`);
    parts.push(`<div class="upq-rest"${open ? "" : " hidden"}>${good.join("")}</div>`);
  }
  if (parts.length) { q.innerHTML = parts.join(""); q.hidden = false; } else q.hidden = true;
}
// 失效账号那一行自带的「重新登录」按钮：复用登录渠道流程（loginProvider 末尾会自刷新账号与积分）
$("upstream-quotas").addEventListener("click", (e) => {
  if (!e.target.closest) return;
  // 展开/收起正常账号：只切 dataset 再重渲染，不另存状态——积分是随时会变的快照，
  // 把「用户上次展开了」持久化反而会让下次打开多一段不该出现的旧数据。
  const t = e.target.closest(".upq-toggle");
  if (t) {
    const q = $("upstream-quotas");
    q.dataset.restOpen = q.dataset.restOpen === "1" ? "0" : "1";
    if (lastUpstream) renderUpstream(lastUpstream);
    return;
  }
  const b = e.target.closest("[data-relogin]");
  if (!b) return;
  loginProvider(b.dataset.relogin, b.dataset.label, b);
});
// ── 账号签到（magpie 内置渠道）：登录弹窗 / 一键领取 / 状态行 ──
// 登录渠道**动态**渲染：GET /api/upstream/providers（Host 侧来自 `magpie plugin list --json`）。
// 为什么不在前端写死渠道表：渠道是插件能力，装了什么就有什么；写死必然与用户机器漂移
// （曾出现「MiniMax 登录入口」在插件里根本不存在），也会漏掉新装插件。
let checkinProvidersLoaded = false;
// 设置页「本地网关 → 登录渠道」与扩展「模型与积分」共用同一份后端摘要、同一套交互式登录面板。
// 卡片里的登录框 DOM 缓存在 upLoginBoxes，重绘渠道列表时把已有登录框原样挂回卡片，不丢正在填的密钥。
const upLoginBoxes = new Map();
let checkinProvidersTs = 0;

function defaultMethodLabel(methods) {
  const ui = window.RSI_MagpieUI;
  const m = ui ? ui.defaultMethod(methods) : (Array.isArray(methods) && methods[0]);
  return m ? m.label : "";
}

function ensureUpLoginBox(pid, label) {
  if (upLoginBoxes.has(pid)) return upLoginBoxes.get(pid);
  if (!window.RSI_MagpieUI) return null;
  const box = window.RSI_MagpieUI.createLoginBox({
    provider: pid,
    label,
    onSettled: (st) => {
      if (st.status === "done") {
        flash("llm-flash", true, `${label} 登录成功，正在刷新模型目录与账号…`);
        api("POST", "/api/magpie-plugins/action", { action: "refresh_models" }).catch(() => {});
        autoSyncModels(lastSyncedModel);
      } else if (st.message) {
        flash("llm-flash", st.status === "cancelled", `${label}：${st.message}`);
      }
      refreshCheckinAccounts();
      refreshUpstream();
      window.dispatchEvent(new CustomEvent("rsi:magpie-changed", { detail: { provider: pid, source: "settings" } }));
    },
  });
  upLoginBoxes.set(pid, box);
  return box;
}

async function refreshCheckinProviders(force) {
  const box = $("upstream-login-btns");
  if (!box) return;
  // 原来一次性 latch（checkinProvidersLoaded 一旦 true 永不重拉）导致扩展装新插件后设置页不同步。
  // 改为 force 立即拉、非 force 有 15 秒 TTL（与后端缓存同节拍），且打开设置抽屉强制拉一次。
  if (!force && checkinProvidersLoaded && Date.now() - checkinProvidersTs < 15000) return;
  try {
    const v = await api("GET", "/api/upstream/providers");
    const list = Array.isArray(v.providers) ? v.providers : [];
    box.textContent = "";
    for (const p of list) {
      const label = p.name || p.id;
      const card = document.createElement("div");
      card.className = "up-ch-card";
      card.setAttribute("data-up-prov", p.id);

      const head = document.createElement("div");
      head.className = "up-ch-head";
      const logoHtml = window.RSI_PROVIDER_LOGO
        ? window.RSI_PROVIDER_LOGO(p.id, p.icon || "", label, "vico mico up-ch-logo")
        : "";
      head.innerHTML = `${logoHtml}<b class="up-ch-name">${esc(label)}</b><span class="up-ch-id">${esc(p.id)}</span>`
        + `<span class="up-ch-badge ${p.signedIn ? "ok" : ""}">${p.signedIn ? "已登录" : "未登录"}</span>`
        + (p.modelCount ? `<span class="up-ch-mcnt">${p.modelCount} 模型</span>` : "");
      card.appendChild(head);

      const methods = Array.isArray(p.methods) ? p.methods : [];
      if (methods.length && window.RSI_MagpieUI) {
        const defIdx = window.RSI_MagpieUI.defaultMethodIndex(methods);
        const sel = document.createElement("select");
        sel.className = "up-ch-sel";
        sel.setAttribute("data-up-method", "");
        methods.forEach((m, i) => {
          const o = document.createElement("option");
          o.value = m.label;
          o.textContent = window.RSI_MagpieUI.methodOptionLabel(m);
          o.title = m.label + "\n" + window.RSI_MagpieUI.methodTip(m);
          if (i === defIdx) o.selected = true;
          sel.appendChild(o);
        });
        card.appendChild(sel);

        const tip = document.createElement("div");
        tip.className = "up-ch-tip";
        tip.textContent = window.RSI_MagpieUI.methodTip(methods[defIdx] || methods[0]);
        card.appendChild(tip);
        sel.onchange = () => {
          const m = methods.find((x) => x.label === sel.value) || methods[0];
          tip.textContent = window.RSI_MagpieUI.methodTip(m);
        };
      }

      const row = document.createElement("div");
      row.className = "up-ch-btns";
      const b = document.createElement("button");
      b.type = "button";
      b.className = "btn ghost up-ch-login";
      b.setAttribute("data-up-login", p.id);
      if (p.usable) {
        b.textContent = `登录 ${label} 账号`;
        b.onclick = () => loginProvider(p.id, label, b, card, () => (card.querySelector("[data-up-method]") || {}).value || "");
      } else {
        b.textContent = `登录 ${label} 账号（需终端）`;
        b.disabled = true;
        b.title = `该 provider 未声明可登录方式，可在终端尝试：magpie plugin login ${p.id}`;
      }
      row.appendChild(b);

      if (p.signedIn) {
        const lb = document.createElement("button");
        lb.type = "button";
        lb.className = "btn ghost tiny up-ch-logout";
        lb.textContent = "退出登录";
        lb.onclick = async () => {
          if (!confirm(`确定退出 ${label} 的登录态？（不会删除插件）`)) return;
          lb.disabled = true;
          try {
            await api("POST", "/api/magpie-plugins/action", { action: "logout", provider: p.id });
            await refreshCheckinProviders(true);
            refreshCheckinAccounts();
            window.dispatchEvent(new CustomEvent("rsi:magpie-changed", { detail: { provider: p.id, source: "settings" } }));
          } catch (e) {
            flash("llm-flash", false, `退出登录失败：${e.message}`);
          } finally { lb.disabled = false; }
        };
        row.appendChild(lb);
      }
      card.appendChild(row);

      const slot = document.createElement("div");
      slot.className = "up-ch-login-slot";
      const existingBox = upLoginBoxes.get(p.id);
      if (existingBox && !existingBox.el.hidden) slot.appendChild(existingBox.el);
      card.appendChild(slot);

      box.appendChild(card);
    }
    if (!list.length) box.textContent = "未发现可登录渠道（检查 magpie 插件是否安装）";
    checkinProvidersLoaded = true;
    checkinProvidersTs = Date.now();
  } catch { checkinProvidersLoaded = false; }
}

async function loginProvider(pid, label, btn, card, getMethod) {
  const lbox = ensureUpLoginBox(pid, label);
  if (!lbox) return;
  const chosen = (getMethod && getMethod()) || defaultMethodLabel([]);
  // 必须把登录框挂进当前卡片的 slot，否则 lbox.el 不在 DOM 里用户看不到输入面板
  const slot = (card && card.querySelector(".up-ch-login-slot")) || $("upstream-login-btns");
  if (slot && lbox.el.parentNode !== slot) slot.appendChild(lbox.el);
  lbox.el.hidden = false;
  btn.disabled = true;
  const prevText = btn.textContent;
  btn.textContent = `${label} 登录启动中…`;
  flash("llm-flash", true, `${label} 登录已启动：请在当前渠道卡片内完成授权或输入密钥。`);
  try {
    await lbox.start(chosen || undefined);
  } catch (e) {
    const mEl = lbox.el.querySelector("[data-mbu-lmsg]");
    if (mEl) mEl.textContent = `${label} 登录启动失败：${e.message}`;
    flash("llm-flash", false, `${label} 登录启动失败：${e.message}`);
  } finally {
    btn.disabled = false;
    btn.textContent = prevText || `登录 ${label} 账号`;
  }
}

window.addEventListener("rsi:magpie-changed", (e) => {
  if (e && e.detail && e.detail.source === "settings") return;
  // 扩展里装卸/开关插件或登录完成时，设置侧渠道清单与账号列表同步刷新
  refreshCheckinProviders(true);
  refreshCheckinAccounts();
});
function renderCheckinState(text, cls) {
  const st = $("checkin-state");
  st.textContent = text;
  st.className = "up-state " + (cls ?? "");
}
async function refreshCheckinAccounts() {
  const field = $("upstream-checkin-field");
  if (field.hidden) return;
  refreshCheckinProviders();
  try {
    const v = await api("GET", "/api/upstream/accounts");
    const list = Array.isArray(v.accounts) ? v.accounts : (v.accounts?.accounts ?? []);
      const f = x => (typeof x === "number" ? Math.round(x * 10) / 10 : x);
      // 账号列表走结构化 DOM：纯文本里 provider 只剩名字，workbuddy/trae/qoder/kiro
      // 在同一列上长得一模一样，认站点的成本全落在读字上。图标与供应商宫格同源
      // （iconSvg + platformIconKey），查不到才退回首字母方块。
      // 失效账号（lapsed）不再算作「已登录」：默认只列有效账号，过期的收进折叠区备查。
      const box = $("upstream-checkin-accounts");
      const rowHtml = a => {
        const ico = window.RSI_PROVIDER_LOGO
          ? window.RSI_PROVIDER_LOGO(a.agent, "", a.agent, "vico up-acc-i")
          : iconSvg(platformIconKey(a.agent), "vico up-acc-i");
        const off = a.lapsed ? `<span class="up-acc-off">已失效</span>` : (a.active ? "" : `<span class="up-acc-off">未激活</span>`);
        const qs = (a.windows ?? []).map(w => `${w.name ?? "积分"} 剩 ${f(w.remaining) ?? "?"}`).join("，");
        return `<div class="up-acc-r" title="${escAttr(a.agent || "")}">${ico}`
          + `<span class="up-acc-n">${esc(a.user || "（未命名）")}${off}</span>`
          + `<span class="up-acc-q">${esc(qs || "暂无积分数据")}</span></div>`;
      };
      const live = list.filter(a => !a.lapsed);
      const lapsed = list.filter(a => !!a.lapsed);
      box.innerHTML = live.map(rowHtml).join("")
        + (lapsed.length ? `<details class="up-acc-lapsed"><summary>已失效账号 ${lapsed.length} 个（可展开查看）</summary>${lapsed.map(rowHtml).join("")}</details>` : "");
      box.hidden = list.length === 0;
    const withQuota = live.filter(a => (a.windows?.length ?? 0) > 0);
    renderCheckinState(`已登录 ${live.length} 个账号${withQuota.length ? `（${withQuota.length} 个有积分）` : ""}${lapsed.length ? `，另有 ${lapsed.length} 个已失效` : ""}`, "up");
  } catch { renderCheckinState("账号状态获取失败", "down"); }
}
$("upstream-checkin").onclick = async () => {
  const btn = $("upstream-checkin");
  btn.disabled = true; btn.textContent = "领取中…";
  renderCheckinState("正在为全部账号签到…", "up");
  try {
    const v = await api("POST", "/api/upstream/checkin");
    const log = $("upstream-checkin-log");
    log.textContent = (v.lines ?? []).join("\n") || "（无输出）";
    log.hidden = false;
    flash("llm-flash", true, v.ok ? "签到完成（幂等：当天重复点只显示 already）" : "签到命令退出非 0，详情见结果行");
  } catch (e) { flash("llm-flash", false, `签到失败：${e.message}`); renderCheckinState("签到失败", "down"); }
  btn.disabled = false; btn.textContent = "一键领取积分";
  refreshCheckinAccounts(); refreshUpstream();
};
$("upstream-start").onclick = async () => {
  const btn = $("upstream-start");
  btn.disabled = true; btn.textContent = "启动中…";
  try {
    // 后端 upstream_hostport() 读的是【已保存】的 config.json：用户刚在下拉里选了网关
    // 预设却没点「保存」时，直接 POST 只会得到 400 K400，而面板上显示的是别的站点
    // 地址，报错指不到真原因。这里先按当前字段落一次盘（幂等），再启动。
    const msel = $("llm-model");
    const model = msel.value === "__custom__" ? $("llm-model-custom").value.trim() : msel.value.trim();
    const body = { llm: { provider: $("llm-provider").value, model, base_url: $("llm-base").value.trim() } };
    const key = $("llm-key").value.trim();
    if (key) body.llm.api_key = key;
    try { await api("PUT", "/api/config", body); } catch (e) { /* 落盘失败就让 start 报自己的错 */ }
    const v = await api("POST", "/api/upstream/start");
    if (!v.up) flash("llm-flash", false, "magpie serve 已拉起但未在 10s 内就绪（详情见 config 同目录 .magpie-serve.log）");
    else flash("llm-flash", true, "本地网关已就绪");
  } catch (e) { flash("llm-flash", false, e.message); }
  btn.disabled = false; btn.textContent = "一键启动";
  refreshUpstream();
};
function syncLlmFields() {
  const p = $("llm-provider").value;
  const baseWrap = $("llm-base").closest(".field");
  const baseLabel = baseWrap.querySelector("label");
  const keyWrap = $("llm-key").closest(".field");
  const vendorWrap = $("llm-vendor-field"); // 站点选择已并入宫格：只剩这一个跟随 provider 显隐的容器
  if (p === "ollama") {
    baseLabel.textContent = "ollama 地址";
    $("llm-base").placeholder = "localhost:11434";
    const bv = $("llm-base").value.trim();
    if (!bv || /api\.(openai|anthropic|deepseek)\.com/.test(bv)) $("llm-base").value = "localhost:11434";
    keyWrap.style.display = "none";
    baseWrap.style.display = "";
    if (vendorWrap) vendorWrap.style.display = "none";
  } else if (p === "mock") {
    baseWrap.style.display = "none";
    keyWrap.style.display = "none";
    if (vendorWrap) vendorWrap.style.display = "none";
  } else {
    baseLabel.textContent = "base_url";
    $("llm-base").placeholder = p === "anthropic" ? "https://api.anthropic.com" : "https://api.deepseek.com/v1";
    baseWrap.style.display = "";
    keyWrap.style.display = "";
    if (vendorWrap) vendorWrap.style.display = p === "openai" ? "" : "none"; // 供应商宫格仅 OpenAI 兼容族
  }
}
// 保存与「保存并拉取」共用同一份 body：两处各拼一次，字段迟早不同步
// （这轮反馈里「保存」与「拉取」语义打架，根子就在这里）。
function llmSaveBody() {
  const msel = $("llm-model");
  const model = msel.value === "__custom__" ? $("llm-model-custom").value.trim() : msel.value.trim();
  const body = { llm: { provider: $("llm-provider").value, model, base_url: $("llm-base").value.trim() } };
  const key = $("llm-key").value.trim();
  if (key) body.llm.api_key = key;
  return body;
}
// per-site key 记忆：按站点 id 存 localStorage（custom 不记，base_url 不定）；config.json 只落当前生效站
function rememberSiteKey() {
  const key = $("llm-key").value.trim();
  if (!key || $("llm-provider").value !== "openai") return;
  const sid = $("llm-site").value;
  if (sid && sid !== "custom") localStorage.setItem("react-agent:llmkey:" + sid, key);
}
$("llm-save").onclick = async () => {
  try {
    await api("PUT", "/api/config", llmSaveBody());
    rememberSiteKey();
    flash("llm-flash", true, "已保存并热生效");
    // 保存后由 loadConfig 内的自动同步刷新目录（走**已保存**配置）。
    // 原来这里另发一次带 provider 覆盖的 fetchModels()——两条路径并发会把下拉框
    // 刷成两个不同来源的结果，且覆盖路径用的是 UI 值而非服务端已保存值。
    await loadConfig();
  } catch (e) { flash("llm-flash", false, e.message); }
};
// ── 媒体模型独立保存（tools PLAN §九 M3）：生图/生视频各自 PUT media 段（逐字段 merge，
// key 留空不提交 = 不修改；后端 merge 对 null/空串不覆盖，故想清空某字段须整段重填）──
function mediaBody(kind) {
  const sec = kind === "image"
    ? { base_url: "media-img-base", model: "media-img-model" }
    : { base_url: "media-vid-base", model: "media-vid-model", submit_url: "media-vid-submit", query_url: "media-vid-query" };
  const out = {};
  for (const [field, id] of Object.entries(sec)) {
    const v = $(id).value.trim();
    if (v) out[field] = v;
  }
  const key = $(kind === "image" ? "media-img-key" : "media-vid-key").value.trim();
  if (key) out.key = key; // media 段字段名与 llm 段不同：是 key 不是 api_key
  // W19 站点默认参数：JSON 输入（非法即报错不提交；填 {} = 清空全部默认参数）
  if (kind === "video") {
    const raw = $("media-vid-extra").value.trim();
    if (raw) {
      try { out.extra = JSON.parse(raw); }
      catch { throw new Error("站点默认参数 extra 不是合法 JSON"); }
    }
  }
  return out;
}
async function saveMedia(kind, flashId) {
  let fields;
  try {
    fields = mediaBody(kind);
  } catch (e) { flash(flashId, false, e.message); return; }
  if (!Object.keys(fields).length) { flash(flashId, false, "未填写任何字段"); return; }
  try {
    await api("PUT", "/api/config", { media: { [kind]: fields } });
    flash(flashId, true, "已保存，立即生效（无需重启）");
    loadConfig();
  } catch (e) { flash(flashId, false, e.message); }
}
$("media-img-save").onclick = () => saveMedia("image", "media-img-flash");
$("media-vid-save").onclick = () => saveMedia("video", "media-vid-flash");
// ── 语音快速预设：一个下拉把云端两路（base_url / ASR 模型 / TTS 模型 / 音色）
//    连同引擎枚举一起填好；选「本机离线」时给出一次性的安装命令（带复制按钮）。
//    填完仍需点「保存」（PUT /api/config 的 voice 段）并重启 host 才生效。
//    预设只是「帮你填表」，不是绑定：改任何一个字段都会让下拉退回「自定义」。──
var VOICE_PRESETS = {
  local: {
    asr_engine: "local", tts_engine: "local",
    hint: "本机离线：听写用 faster-whisper（需在终端执行一次下面的安装命令，要 Python 3.9+），朗读用 Windows 自带语音（无需安装）。模型名留空即默认 small。",
    cmd: "pip install faster-whisper",
  },
  siliconflow: {
    asr_engine: "cloud", tts_engine: "cloud",
    cloud_base_url: "https://api.siliconflow.cn/v1",
    cloud_asr_model: "FunAudioLLM/SenseVoiceSmall",
    cloud_tts_model: "FunAudioLLM/CosyVoice2-0.5B",
    // 硅基流动的 voice 不是短名，必须带模型前缀（: 后是音色），只写 alex 会被站点拒
    cloud_voice: "FunAudioLLM/CosyVoice2-0.5B:alex",
    hint: "硅基流动：中文识别（SenseVoiceSmall = POST /audio/transcriptions）与中文音色（CosyVoice2 = POST /audio/speech）都按量计费；音色已填成带前缀的 FunAudioLLM/CosyVoice2-0.5B:alex（可换成 :anna / :bella / :benjamin）。还差一个 api_key（cloud.siliconflow.cn → API 密钥）粘贴到下面的「云端 api_key」。",
    key_url: "https://cloud.siliconflow.cn/account/ak",
  },
  openai: {
    asr_engine: "cloud", tts_engine: "cloud",
    cloud_base_url: "https://api.openai.com/v1",
    cloud_asr_model: "whisper-1",
    cloud_tts_model: "tts-1",
    cloud_voice: "alloy",
    hint: "OpenAI 官方：whisper-1 识别 + tts-1 朗读，音色可选 alloy/echo/fable/nova/onyx/shimmer；需粘贴 api_key。",
    key_url: "https://platform.openai.com/api-keys",
  },
};
var VOICE_FIELD_MAP = {
  asr_engine: "voice-asr-engine", tts_engine: "voice-tts-engine",
  cloud_base_url: "voice-cloud-base", cloud_asr_model: "voice-cloud-asr-model",
  cloud_tts_model: "voice-cloud-tts-model", cloud_voice: "voice-cloud-voice",
};
(function initVoicePreset() {
  const sel = $("voice-preset"), hint = $("voice-preset-hint");
  if (!sel) return;
  const applyHint = (p) => {
    if (!hint) return;
    hint.innerHTML = "";
    if (!p) return;
    const t = document.createElement("span");
    t.textContent = p.hint;
    hint.appendChild(t);
    if (p.key_url) {
      const a = document.createElement("a");
      a.className = "site-link"; a.href = p.key_url; a.target = "_blank"; a.rel = "noopener";
      a.textContent = " 申请 key ↗";
      hint.appendChild(a);
    }
    if (p.cmd) {
      const wrap = document.createElement("span");
      wrap.style.cssText = "display:flex;gap:6px;align-items:center;margin-top:4px";
      const code = document.createElement("code");
      code.textContent = p.cmd;
      const btn = document.createElement("button");
      btn.type = "button"; btn.className = "btn ghost"; btn.textContent = "复制命令";
      btn.onclick = () => {
        const done = () => { btn.textContent = "已复制"; setTimeout(() => { btn.textContent = "复制命令"; }, 1200); };
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(p.cmd).then(done, () => {});
        }
      };
      wrap.append(code, btn);
      hint.appendChild(wrap);
    }
  };
  sel.onchange = () => {
    const p = VOICE_PRESETS[sel.value];
    if (!p) { applyHint(null); return; }
    for (const k of Object.keys(VOICE_FIELD_MAP)) {
      if (p[k] !== undefined) $(VOICE_FIELD_MAP[k]).value = p[k];
    }
    applyHint(p);
    flash("voice-preset-flash", true, "已填入下方字段，点「保存」再重启 host");
  };
  // 手改了下面任一字段 → 下拉退回「自定义」，避免界面显示的是旧预设名
  for (const id of Object.values(VOICE_FIELD_MAP)) {
    const el = $(id);
    if (el) el.addEventListener("input", () => { if (sel.value) { sel.value = ""; applyHint(null); } });
  }
})();
// ── 语音陪练保存：PUT voice 段（引擎枚举 + 云端端点；key 留空不提交 = 不修改）。
// 持久通道：voice 插件在 spawn 时拿 env，故改后需重启 host。 ──
$("voice-save").onclick = async () => {
  const v = {};
  for (const [key, id] of Object.entries({
    asr_engine: "voice-asr-engine", tts_engine: "voice-tts-engine",
    asr_model: "voice-asr-model", tts_voice: "voice-tts-voice",
    cloud_base_url: "voice-cloud-base", cloud_asr_model: "voice-cloud-asr-model",
    cloud_tts_model: "voice-cloud-tts-model", cloud_voice: "voice-cloud-voice",
  })) { const val = $(id).value.trim(); if (val) v[key] = val; }
  const vk = $("voice-cloud-key").value.trim();
  if (vk) v.cloud_api_key = vk;
  try {
    await api("PUT", "/api/config", { voice: v });
    flash("voice-flash", true, "已保存，重启 host 后生效");
    loadConfig();
  } catch (e) { flash("voice-flash", false, e.message); }
};
// ── IM 通道配置保存： PUT external_channels.im，密码留空不提交（后端空串不改）──
$("im-save").onclick = async () => {
  const im = {};
  for (const [key, el] of Object.entries({
    enabled: "im-enabled", enable_dingtalk: "im-enable-dingtalk", enable_qq: "im-enable-qq",
  })) im[key] = $(el).checked;
  for (const [key, el] of Object.entries({
    host_base: "im-host-base", dingtalk_client_id: "im-dt-id", qq_appid: "im-qq-appid",
    allow_users: "im-allow-users", allow_chats: "im-allow-chats",
  })) { const v = $(el).value.trim(); if (v) im[key] = v; }
  for (const [key, el] of Object.entries({
    max_reply_chars: "im-max-chars", chat_timeout_secs: "im-timeout",
  })) { const v = $(el).value.trim(); if (v) im[key] = Number(v); }
  const secret = $("im-dt-secret").value.trim();
  if (secret) im.dingtalk_client_secret = secret;   // 留空 = 不修改
  const token = $("im-qq-token").value.trim();
  if (token) im.qq_token = token;                    // 留空 = 不修改
  try {
    await api("PUT", "/api/config", { external_channels: { im } });
    await loadConfig(); // 与 JSON 入口同写 external_channels：先重拉再提示，表单/JSON 框同步到最新
    flash("im-flash", true, "已保存落盘（启动 im-gateway 后生效）");
  } catch (e) { flash("im-flash", false, e.message); }
};
// LLM tab 三区折叠（与工具池 poolhead 同款交互；静态 HTML，加载时绑定一次）
document.querySelectorAll("#tab-llm .poolhead.collapsible").forEach((head) => {
  const body = head.nextElementSibling;
  head.onclick = () => {
    body.hidden = !body.hidden;
    head.querySelector(".chev").textContent = "";
    head.classList.toggle("closed", body.hidden);
  };
});
// ── P2-D 路由组（auto 组）管理 ───────────────────────────────────────────────
// 为什么前端不自己拼 CLI：组名与模型 id 里带空格/引号/冒号（`kilo/recursive/flint-v1.0:free`），
// 直接拼 shell 就是命令注入面。这里只调 Host 的 /api/routegroups*，Host 用
// Command::args 传参（无 shell 解析）。
//
// 三个界面事实（均为实测，不是推测）：
//  ① 组有两套 id：内部 id（`auto-minimax-m3-1-flash`，规范化）与 public id
//     （`auto/minimax-m3.1-flash`，保留原始大小写/下划线/点号）。public 尾段**不能**
//     由内部 id 无损反推（`Doubao_1_6` 保留下划线，`Doubao-Seed-2.1-Turbo` 被小写），
//     所以列表把两者都显示出来，删除/恢复一律按内部 id 精确指向——裸 id 可能命中
//     内置 found 组并把它藏掉。
//  ② 用户组删除是真删除（不可恢复）；内置 found 组删除后留 hidden 记录，可 restore，
//     权威 restore id 由 `group show` 后缀给出（Host 已解析进 `restore_id`）。
//  ③ 模型目录里的 `auto/<model>` 只有在组**真实存在且可见**时才调得通。用户选了不存在
//     的 auto 模型时，界面必须当场说清「组不存在 + 能建什么 + 一键创建」，而不是等到
//     对话时才报网关错误。
let rgState = { groups: [], options: null, loaded: false, loading: false, pending: false, editing: "" };

function rgFlash(ok, msg) { flash("rg-flash", ok, msg); }

async function rgLoad() {
  ensureRgBuilder();
  const box = $("rg-list");
  // 在飞期间的第二次 rgLoad 不能直接丢：建/改/删/恢复组之后紧跟的那次刷新，正是「把新
  // 状态读回来」的那一次；丢掉它界面就停在旧列表（实测：flash 说建组成功，列表里却没有
  // 新组，用户以为没建成）。改成排队，由 finally 补跑一次。
  if (!box) return;
  if (rgState.loading) { rgState.pending = true; return; }
  rgState.loading = true;
  try {
    const [list, opts] = await Promise.all([
      api("GET", "/api/routegroups"),
      rgState.options ? Promise.resolve(rgState.options) : api("GET", "/api/routegroups/options"),
    ]);
    rgState.options = opts;
    rgState.groups = Array.isArray(list.groups) ? list.groups : [];
    rgState.loaded = true;
    rgFillOptions();
    rgRender();
    rgRenderPair();
    const c = list.counts || {};
    $("rg-cnt").textContent = `${c.visible ?? 0} 组${c.removed ? `（${c.removed} 个已移除）` : ""}`;
  } catch (e) {
    box.innerHTML = `<p class="flash err">读取路由组失败：${esc(e.message)}</p>`;
  } finally {
    rgState.loading = false;
    // 排队的那次补跑：放在 finally 里，成功/失败都补——失败时用户点「重试」也一样能生效。
    if (rgState.pending) { rgState.pending = false; rgLoad(); }
  }
}

// 下拉只在首次填充（用户可能已经点选过，重填会丢选择）。
function rgFillOptions() {
  // 成员多选下拉已升级为共享的「搜索 + 勾选」Auto 组构建器（vendor/magpie-ui.js），
  // 这里保留空函数以兼容旧调用点，不再去写已移除的 #rg-members。
}

// 一组一行。27 个可见组各占一个 .ov 高块正是「很乱」的来源：用户来这一栏通常只问
// 「某个组里到底有谁」，不需要把所有成员一次摊开。所以：
//   行内只留 组名 / 内置自建 / 成员数 / 策略；两个 id 收进 title（要复制时点开行）；
//   成员默认折叠，点行展开且**只开一个**（rgOpenId），避免又摊回 27 块；
//   编辑/删除 hover 才出（CSS），不常显抢视线。
let rgOpenId = "";   // 当前展开成员的组（内部 id），空 = 全折叠
function rgRender() {
  const box = $("rg-list");
  const all = rgState.groups;
  // 27 个组全是 smart/auto、没有 modality 字段可分文本/图片/视频——能帮上忙的不是分类，
  // 是筛选：按组名 / public id / 成员模型名过滤，找「哪个组里有 glm」一眼即得。
  const q = (($("rg-q") || {}).value || "").trim().toLowerCase();
  const gs = q ? all.filter((g) => (g.name || "").toLowerCase().includes(q)
      || String(g.public_id || "").toLowerCase().includes(q)
      || (g.members || []).some((m) => String(m.id || "").toLowerCase().includes(q))) : all;
  if (!all.length) {
    box.innerHTML = `<p class="hint">Magpie 里还没有任何路由组。下面填组名与成员即可新建。</p>`;
  } else if (!gs.length) {
    box.innerHTML = `<p class="hint">没有匹配的组（关键词「${esc(q)}」）：共 ${all.length} 组</p>`;
  } else {
    box.innerHTML = (q ? `<p class="hint" style="margin:0 0 4px">匹配 ${gs.length} / ${all.length} 组</p>` : "")
      + gs.map((g) => {
      const open = !!rgOpenId && rgOpenId === g.internal_id;
      const badges = [
        g.found ? `<span class="badge">内置</span>` : `<span class="badge">自建</span>`,
        g.visible ? "" : `<span class="badge">已移除</span>`,
      ].join(" ");
      const members = (g.members || [])
        .map((m) => {
          // 成员 chip 带供应商图标：一组里常挂多家（deepseek/qwen/kimi），只有文本 id 时
          // 得逐字读才知道是谁。key 查不到退回首字母方块，不留空位。
          const ico = window.RSI_PROVIDER_LOGO
            ? window.RSI_PROVIDER_LOGO(m.provider, "", m.provider, "vico rg-mem-i")
            : iconSvg(platformIconKey(m.provider), "vico rg-mem-i");
          return `<span class="rg-mem" title="${escAttr(m.provider || "")}">${ico}${esc(m.id)}${m.selected ? ICO.check : ""}</span>`;
        })
        .join(" ");
      const acts = [];
      if (g.visible) {
        acts.push(`<button type="button" class="btn ghost rg-act" data-rg-act="edit" data-rg-id="${escAttr(g.internal_id)}">编辑</button>`);
        acts.push(`<button type="button" class="btn ghost rg-act" data-rg-act="rm" data-rg-id="${escAttr(g.internal_id)}">删除</button>`);
      } else if (g.restorable) {
        acts.push(`<button type="button" class="btn ghost rg-act" data-rg-act="restore" data-rg-id="${escAttr(g.restore_id || g.internal_id)}">恢复</button>`);
      }
      const note = g.routing_note ? `<div class="hint rg-note">${esc(g.routing_note)}</div>` : "";
      const tip = `public ${g.public_id}\n内部 ${g.internal_id}\n${g.routing}${g.stays ? " / " + g.stays : ""}`;
      return `<div class="rgrow${open ? " open" : ""}${g.visible ? "" : " off"}" data-rg-row="${escAttr(g.internal_id)}" title="${escAttr(tip)}">`
        + `<span class="chev"></span><span class="rg-nm">${esc(g.name)}</span>${badges}`
        + `<span class="rg-meta">${(g.members || []).length} 个成员 · ${esc(g.routing)}${g.stays ? " / " + esc(g.stays) : ""}</span>`
        + `<span class="rg-acts">${acts.join("")}</span>`
        + `<div class="rg-body"${open ? "" : " hidden"}>`
        + `<div class="hint">成员：${members || "（无）"}</div>${note}`
        + `<div class="hint rg-ids">public <code>${esc(g.public_id)}</code> · 内部 <code>${esc(g.internal_id)}</code></div>`
        + `</div></div>`;
    }).join("");
  }
  rgRenderMissing();
}
// 筛选输入防抖：连续敲键只在停手 120ms 后重绘一次（与 mpick 搜索同款）
(function bindRgFilter() {
  const q = $("rg-q");
  if (!q) return;
  let t = 0;
  q.addEventListener("input", () => { clearTimeout(t); t = setTimeout(rgRender, 120); });
})();
// 行点击 = 展开/收起该组成员（只开一个）。行内按钮不触发。
$("rg-list").addEventListener("click", (e) => {
  if (!e.target.closest || e.target.closest("[data-rg-act]")) return;
  const row = e.target.closest("[data-rg-row]");
  if (!row) return;
  const id = row.dataset.rgRow;
  rgOpenId = rgOpenId === id ? "" : id;
  rgRender();
});

// ── auto 组自动配对（④）：目录里新到的真实模型，补进已有的 auto 组 ────────────
// 为什么只列差异、点一下才写：组是网关 providers.json 里的配置，静默改成员等于替用户
// 改路由策略——他只是点了一次「保存并拉取」。所以这里只把「这个组缺谁」算出来摊开，
// 写不写由他决定。
// 归并口径复用 rgMembersForTarget（display_name 优先、尾段兜底），与「按 X 建组」同源，
// 不会出现「一键建组按别名并了 3 个、自动配对只认出 1 个」这种两套逻辑。
function rgPairSuggest() {
  const o = rgState.options || {};
  if (!(o.models || []).length) return [];
  const rows = [];
  for (const g of rgState.groups) {
    if (!g.visible || String(g.public_id || "").indexOf("auto/") !== 0) continue;
    const tail = String(g.auto_model || g.public_id.slice(5));
    const have = new Set((g.members || []).map((m) => m.id));
    const add = rgMembersForTarget(tail).filter((m) => !have.has(m));
    if (add.length) rows.push({ internal: g.internal_id, public_id: g.public_id, add, have: have.size });
  }
  return rows;
}
function rgRenderPair() {
  const box = $("rg-pair");
  if (!box) return;
  const rows = rgPairSuggest();
  if (!rows.length) { box.hidden = true; box.innerHTML = ""; return; }
  box.hidden = false;
  box.innerHTML = `<div class="ov-title">目录里有 ${rows.length} 个 auto 组缺成员</div>
    <p class="hint" style="margin:0 0 6px">按 <code>display_name</code> / 模型尾段比对网关目录：这些真实模型已经能调到，但还没进组，组在它们所在的平台上不会故障转移。点「补进」才写入网关。</p>
    <div class="rgpair">${rows.map((r) => `<div class="rgpair-row">
      <code>${esc(r.public_id)}</code>
      <span class="rgpair-add">+${r.add.length}</span>
      <span class="hint" style="margin:0">${esc(r.add.join("、"))}</span>
      <button type="button" class="btn ghost" data-rg-pair="${escAttr(r.internal)}" style="margin-left:auto">补进</button>
    </div>`).join("")}</div>`;
}
async function rgPairApply(internal) {
  const g = rgState.groups.find((x) => x.internal_id === internal);
  if (!g) return;
  const tail = String(g.auto_model || g.public_id.slice(5));
  const have = (g.members || []).map((m) => m.id);
  const add = rgMembersForTarget(tail).filter((m) => have.indexOf(m) < 0);
  if (!add.length) { rgFlash(false, "没有可补的成员（目录可能又变了，点「刷新」）"); return; }
  try {
    await api("PUT", "/api/routegroups/" + encodeURIComponent(internal), {
      name: g.name || tail,
      members: have.concat(add),
      routing: g.routing || "smart",
      stays: g.stays || "auto",
    });
    rgFlash(true, `已给 ${g.public_id} 补 ${add.length} 个成员`);
    await rgLoad();
    autoSyncModels(lastSyncedModel);
  } catch (e) { rgFlash(false, "补成员失败：" + e.message); }
}

// 当前模型是否在最近一次同步到的目录里（下拉 option 就是那份目录）。
function rgCatalogHas(m) {
  return [...$("llm-model").options].some((o) => o.value === m);
}

// 模型下拉里选了 auto/<model> 但网关没这个组 → 当场提示 + 一键创建。
// 判定口径与 Host 一致：public id **精确等于**所选模型名（不做 slug 宽松匹配）。
function rgRenderMissing() {
  const box = $("rg-missing");
  if (!box) return;
  const hide = () => { box.hidden = true; box.innerHTML = ""; };
  const cur = curModelName();
  if (!cur.startsWith("auto/")) return hide();  const tail = cur.slice(5);
  if (rgState.groups.some((g) => g.visible && g.public_id === cur)) return hide();
  // 还没读过组列表：目录里有它 = 上次同步时组还在，先不喊；目录里没有（自定义输入）
  // = 必须读一次才能判断，否则会在没证据的情况下报「组不存在」。
  if (!rgState.loaded) {
    if (!rgCatalogHas(cur)) rgLoad();
    return hide();
  }
  const others = rgState.groups.filter((g) => g.visible && g.public_id.startsWith("auto/")).map((g) => g.public_id);
  box.hidden = false;
  box.innerHTML = `<div class="ov-title">这个 auto 组不存在</div>
    <p class="hint" style="margin:0 0 6px">网关里没有 <code>${esc(cur)}</code>，直接发消息会失败。可以一键按模型尾段 <code>${esc(tail)}</code> 建组（成员取目录里尾段同名的真实模型）。</p>
    <div class="row" style="flex-wrap:wrap">
      <button type="button" class="btn" id="rg-missing-create">按 ${esc(tail)} 建组</button>
      ${others.length ? `<span class="hint" style="margin:0">现有 auto 组：${others.map((p) => `<code>${esc(p)}</code>`).join("、")}</span>` : ""}
    </div>`;
  $("rg-missing-create").onclick = () => rgQuickCreate(tail);
}

// 成员归并：同一真实模型在各平台常是不同 id（glm-5.3-flash / gfmodel / gmodel…），
// 但网关 /v1/models 的 display_name 相同。优先按 display_name 把别名一起纳入组，
// 组才能覆盖全部平台并自动故障转移；meta 缺失时回退到尾段匹配（老行为）。
//
// 例：target=glm-5.3-flash → 尾段命中 workbuddy/glm-5.3-flash，其 display_name=GLM-5.3-Flash；
// 再把所有 display_name=GLM-5.3-Flash 的模型（含 qoder/gfmodel）并入。
function rgMembersForTarget(tail) {
  const o = rgState.options || {};
  const models = o.models || [];
  const meta = Array.isArray(o.models_meta) ? o.models_meta : [];
  const tailOf = (s) => String(s || "").replace(/:[a-z+]+$/, "").split("/").pop();
  if (meta.length) {
    const nameOf = new Map(meta.map((m) => [m.name, (m.display_name || "").trim()]));
    // 1) target 尾段命中的模型 → 它们的 display_name 就是本组要归并的真实模型名
    const targets = new Set();
    for (const m of models) {
      if (tailOf(m) === tail && nameOf.get(m)) targets.add(nameOf.get(m));
    }
    // 2) 所有 display_name 命中的真实模型（含别名）都是成员
    if (targets.size) {
      const picked = models.filter((m) => targets.has(nameOf.get(m)));
      if (picked.length) return picked;
    }
  }
  // 回退：尾段匹配（含 effort 后缀归一）
  return models.filter((m) => tailOf(m) === tail);
}

async function rgQuickCreate(tail) {
  const members = rgMembersForTarget(tail);
  if (!members.length) {
    rgFlash(false, `网关目录里没有尾段为 ${tail} 的模型，无法自动建组——请先在 Magpie 侧暴露该模型`);
    return;
  }
  try {
    const v = await api("POST", "/api/routegroups", { name: tail, members, routing: "smart", stays: "auto", auto_model: tail });
    rgFlash(true, `已建组 ${(v.group && v.group.public_id) || tail}（成员 ${members.length} 个）`);
    await rgLoad();
    autoSyncModels(lastSyncedModel);  // 组变了 → auto/* 条目跟着变
  } catch (e) { rgFlash(false, "建组失败：" + e.message); }
}

// 编辑：载入共享的 Auto 组构建器（自动展开路由组面板并滚到编辑器）。
let rgBuilder = null;
function ensureRgBuilder() {
  if (rgBuilder || !$("rg-builder") || !window.RSI_MagpieUI) return rgBuilder;
  rgBuilder = window.RSI_MagpieUI.createAutoGroupBuilder($("rg-builder"), {
    showGroupList: false,
    onCreated: async (publicId) => {
      await rgLoad();
      if (publicId) {
        await autoSyncModels(publicId);
        if (window.RSI_PICK_MODEL) window.RSI_PICK_MODEL(publicId);
      }
    },
    onPick: (id) => {
      if (window.RSI_PICK_MODEL) window.RSI_PICK_MODEL(id);
      rgFlash(true, `已把当前模型设为 ${id}（点底部「保存」后随新对话生效）`);
    },
  });
  return rgBuilder;
}

function rgEdit(internal) {
  const g = rgState.groups.find((x) => x.internal_id === internal);
  if (!g) return;
  rgState.editing = internal;
  const body = $("sec-routegroups");
  const head = $("rg-head");
  if (body) body.hidden = false;
  if (head) head.classList.remove("closed");
  const b = ensureRgBuilder();
  if (b) b.loadGroup(internal);
  const holder = $("rg-builder");
  if (holder && holder.scrollIntoView) holder.scrollIntoView({ behavior: "smooth", block: "nearest" });
}

async function rgRemove(internal) {
  const g = rgState.groups.find((x) => x.internal_id === internal);
  if (!g) return;
  const warn = g.found
    ? `删除内置组 ${g.public_id}？\n\n它会变成「已移除」但可以恢复（restore id: ${g.restore_id || internal}）。`
    : `删除自建组 ${g.public_id}？\n\n自建组是真删除，删掉无法恢复（只能用同样的成员重建）。`;
  if (!window.confirm(warn)) return;
  try {
    const v = await api("DELETE", "/api/routegroups/" + encodeURIComponent(internal));
    rgFlash(true, v.hidden ? `已移除 ${g.public_id}（可恢复）` : `已删除 ${g.public_id}`);
    await rgLoad();
    autoSyncModels(lastSyncedModel);
  } catch (e) { rgFlash(false, "删除失败：" + e.message); }
}

async function rgRestore(restoreId) {
  try {
    await api("POST", "/api/routegroups/" + encodeURIComponent(restoreId) + "/restore");
    rgFlash(true, `已恢复 ${restoreId}`);
    await rgLoad();
    autoSyncModels(lastSyncedModel);
  } catch (e) { rgFlash(false, "恢复失败：" + e.message); }
}

document.addEventListener("click", (e) => {
  const pair = e.target.closest && e.target.closest("[data-rg-pair]");
  if (pair) { rgPairApply(pair.dataset.rgPair); return; }
  const btn = e.target.closest && e.target.closest("[data-rg-act]");
  if (!btn) return;
  const act = btn.dataset.rgAct, id = btn.dataset.rgId;
  if (act === "edit") rgEdit(id);
  else if (act === "rm") rgRemove(id);
  else if (act === "restore") rgRestore(id);
});

(function bindRouteGroupPanel() {
  if (!$("rg-head")) return;
  // 组列表要跑 `magpie groups` + 逐组 `group show` 子进程（实测 1~2 秒），
  // 所以只在打开设置或切到 LLM 页签时读，不在脚本加载时就打。
  $("gear").addEventListener("click", () => { if (!rgState.loaded) rgLoad(); refreshCheckinProviders(true); });
  document.querySelectorAll('#drawer .tabs button[data-tab="llm"]')
    .forEach((b) => b.addEventListener("click", () => { rgLoad(); refreshCheckinProviders(true); }));
  ensureRgBuilder();
  $("rg-reload").onclick = () => { rgLoad(); if (rgBuilder) rgBuilder.refresh(true); };
  // 模型下拉被自动同步重建（option 全换）时重新判定 auto 组是否存在：
  // 自动同步是改 DOM 而不是派发 change 事件，所以监听 DOM 变化才收得到。
  new MutationObserver(() => rgRenderMissing()).observe($("llm-model"), { childList: true });
  $("llm-model").addEventListener("change", rgRenderMissing);
  $("llm-model-custom").addEventListener("input", rgRenderMissing);
})();

// 工具三池分组元数据（pool → 组标题/说明）；条目点击折叠展开配置详情
const POOL_META = {
  builtin: { label: "内置工具", hint: "" },
  skill: { label: "技能工具", hint: "随技能装载（tools.json 声明）——装载 ≠ 启用" },
  mcp: { label: "MCP 外接", hint: "展开各服务组：勾选启用工具、填写 API Key（保存落盘，重启 host 生效）" },
};
function paramSummary(p) {
  if (!p || typeof p !== "object") return "";
  const props = p.properties;
  if (!props || typeof props !== "object") return "";
  const lines = Object.entries(props).map(([k, v]) => {
    const t = v && v.type ? v.type : "?";
    const d = v && v.description ? ` — ${v.description}` : "";
    return `${k} (${t})${d}`;
  });
  return lines.length ? lines.join("\n") : "（无参数）";
}
function renderTools() {
  const box = $("tools-list"); box.innerHTML = "";
  if (!cfgTools.length) { box.innerHTML = '<div class="empty">（工具池为空或 tools 不可用）</div>'; return; }
  const groups = { builtin: [], skill: [], mcp: [] };
  for (const t of cfgTools) (groups[t.pool] ?? groups.builtin).push(t);
  for (const pool of ["builtin", "skill", "mcp"]) {
    const items = groups[pool];
    if (!items.length && !(pool === "mcp" && (cfgMcp.servers ?? []).length)) continue; // MCP 池：声明了 server（即使装载失败 0 工具）也要可见
    const meta = POOL_META[pool];
    // 池级折叠：poolhead 本身可点击收起/展开整池（默认展开）
    const phead = el(`<div class="poolhead collapsible"><span class="chev"></span><span class="plabel">${meta.label}</span><span class="pcnt">${items.length}</span></div>`);
    const pbody = el(`<div class="poolbody"></div>`);
    phead.onclick = () => {
      pbody.hidden = !pbody.hidden;
      phead.querySelector(".chev").textContent = "";
      phead.classList.toggle("closed", pbody.hidden);
    };
    box.appendChild(phead);
    box.appendChild(pbody);
    if (meta.hint) pbody.appendChild(el(`<div class="poolhint">${meta.hint}</div>`));
    if (pool === "builtin") {
      // 内置 9 件：少而稳定，平铺
      for (const t of items) appendToolRow(pbody, t, "");
      continue;
    }
    // 技能/MCP 池：按来源折叠分组（默认收起），组头 = 来源名 + 计数 +（MCP）状态灯 + 总开关
    const key = pool === "skill" ? "skill" : "mcp_server";
    const order = new Map();
    if (pool === "mcp") {
      // server 排序：ready 在前、其余按名稳定排；failed 垫底（故障一眼可见）
      const rank = { ready: 0, starting: 1, stopped: 1, failed: 2 };
      (cfgMcp.servers ?? []).forEach((s) => order.set(s.name, s));
      items.sort((a, b) => ((rank[order.get(a[key])?.status] ?? 1) - (rank[order.get(b[key])?.status] ?? 1)) || a[key].localeCompare(b[key]));
    } else {
      items.sort((a, b) => (a[key] ?? "").localeCompare(b[key] ?? ""));
    }
    const bySrc = new Map();
    for (const t of items) { const k = t[key] ?? "?"; (bySrc.get(k) ?? bySrc.set(k, []).get(k)).push(t); }
    if (pool === "mcp") {
      // 装载失败/0 工具的声明 server 也要可见（否则用户无从发现该去填 key）
      for (const s of cfgMcp.servers ?? []) if (!bySrc.has(s.name)) bySrc.set(s.name, []);
    }
    for (const [src, list] of bySrc) {
      const st = order.get(src);
      const stHtml = pool === "mcp" && st
        ? `<span class="mcp-status st-${esc(st.status)}" ${st.status === "failed" && st.error ? `title="${esc(st.error)}"` : ""}>${esc(st.status)}</span>`
        : "";
      const head = el(`<div class="tghead"><input type="checkbox" title="全启/全停该组工具"><span class="tname">${esc(src)}</span><span class="pcnt">${list.length}</span>${stHtml}<span class="chev"></span></div>`);
      const body = el(`<div class="tgbody" hidden></div>`);
      for (const t of list) appendToolRow(body, t, pool === "skill" ? "" : `<span class="badge b-skill" title="MCP server：${esc(src)}">mcp</span>`);
      if (pool === "mcp" && !list.length) body.appendChild(el(`<div class="empty">0 工具装载——${esc(st?.error || st?.status || "未连接")}；下方填好 Key 保存后重启 host 重试</div>`));
      // MCP 服务配置区（组内）：env key 输入 + 独立保存（仅落盘，重启 host 生效）
      if (pool === "mcp") {
        const decl = (cfgMcp.declared ?? []).find((d) => d.name === src);
        if (decl && (decl.env ?? []).length) {
          const cfgBox = el(`<div class="tgcfg"><div class="tgcfg-title">服务配置（Key 保存仅落盘，需重启 host 生效）</div></div>`);
          for (const e of decl.env) {
            cfgBox.appendChild(el(`<div class="field"><label>${esc(e.key)}</label><input type="password" autocomplete="off" data-k="${esc(e.key)}" placeholder="${e.key_set ? `已设置（尾号 ${esc(e.key_tail ?? "")}，留空不修改）` : "未设置"}"></div>`));
          }
          const srow = el(`<div class="row"><button class="btn">保存 Key</button><span class="flash"></span></div>`);
          const sflash = srow.querySelector(".flash");
          srow.querySelector("button").onclick = async (e) => {
            e.stopPropagation();
            const env = {};
            for (const inp of cfgBox.querySelectorAll("input[data-k]")) {
              const v = inp.value.trim();
              if (v) { env[inp.dataset.k] = v; inp.value = ""; }
            }
            if (!Object.keys(env).length) { sflash.textContent = "无修改（留空 = 不覆盖）"; sflash.className = "flash err"; return; }
            try {
              await api("PUT", "/api/config", { mcp_servers: { [src]: { env } } });
              sflash.textContent = "已保存，重启 host 生效"; sflash.className = "flash ok";
            } catch (err) { sflash.textContent = err.message; sflash.className = "flash err"; }
          };
          cfgBox.appendChild(srow);
          body.appendChild(cfgBox);
        }
      }
      // 总开关三态：all / none / partial(indeterminate)；组内勾选变化实时回写
      const syncHead = () => {
        const boxes = [...body.querySelectorAll(".toolitem input")];
        const on = boxes.filter((b) => b.checked).length;
        head.querySelector("input").checked = on > 0 && on === boxes.length;
        head.querySelector("input").indeterminate = on > 0 && on < boxes.length;
      };
      head.querySelector("input").onclick = (e) => {
        e.stopPropagation();
        const on = head.querySelector("input").checked;
        body.querySelectorAll(".toolitem input").forEach((b) => { b.checked = on; });
        syncHead();
      };
      body.addEventListener("change", syncHead);
      head.onclick = (e) => {
        e.stopPropagation(); // 组头点击不冒泡到池级折叠
        if (e.target.tagName === "INPUT") return;
        body.hidden = !body.hidden;
        head.querySelector(".chev").textContent = "";
        head.classList.toggle("open", !body.hidden);
      };
      syncHead();
      pbody.appendChild(head);
      pbody.appendChild(body);
    }
  }
}
function appendToolRow(box, t, src) {
  const params = paramSummary(t.parameters);
  const row = el(`<div class="toolitem"><input type="checkbox" ${t.enabled ? "checked" : ""}><span class="name">${esc(t.name)}</span>${src}<span class="chev"></span></div>`);
  const detail = (t.description || params)
    ? el(`<div class="tooldetail" hidden><div class="tdesc">${esc(t.description ?? "")}</div>${params ? `<pre class="tparams">${esc(params)}</pre>` : ""}</div>`)
    : null;
  row.onclick = (e) => {
    if (e.target.tagName === "INPUT") return; // 勾选不触发折叠
    if (!detail) return;
    const open = detail.hidden;
    detail.hidden = !open;
    row.querySelector(".chev").textContent = "";
    row.classList.toggle("open", open);
  };
  box.appendChild(row);
  if (detail) box.appendChild(detail);
}
const toolsTabObserver = new MutationObserver(() => { if (!$("tab-tools").hidden) renderTools(); });
toolsTabObserver.observe($("tab-tools"), { attributes: true, attributeFilter: ["hidden"] });
$("tools-save").onclick = async () => {
  // 整体替换白名单：三池条目已统一渲染于 #tools-list，勾选合并提交
  // 注意选择器限定 .toolitem——折叠组头也有 checkbox（总开关），不能混入
  // MCP key 保存已移入各服务组内独立按钮（tools-save 只管白名单）
  const enabled = [...document.querySelectorAll("#tools-list .toolitem input:checked")].map((i) => i.closest(".toolitem").querySelector(".name").textContent);
  const body = { tools: { enabled } };
  try {
    await api("PUT", "/api/config", body);
    flash("tools-flash", true, "已保存，白名单热生效");
    await loadConfig();
  } catch (e) { flash("tools-flash", false, e.message); }
};

// Agent 推荐默认值（与后端代码默认对齐；只填表，不自动保存）
const AGENT_RECOMMENDED_DEFAULTS = {
  "agent-max-rounds": 2000, "agent-output-dir": "outputs", "agent-budget-secs": 0, "agent-token-budget": 0,
  "agent-history-limit": 0, "agent-compact-trigger": 0, "agent-compact-keep": 10,
  "agent-ctx-budget-tokens": 98304, "agent-compact-summary-tokens": 1500,
  "agent-tool-result-limit": 8000, "agent-tool-offload-chars": 8000, "agent-text-attach-limit": 24000,
  "agent-retry-attempts": 1, "agent-retry-base-ms": 500, "agent-llm-context-tokens": 0,
  "agent-read-only-nudge-after": 30, "agent-read-only-stop-after": 120, "agent-turn-round-limit": 150,
  "agent-no-progress-repeat-limit": 4, "agent-max-call-depth": 2, "agent-ctx-handoff-limit": 3,
  "agent-max-inflight": 8, "agent-max-total-inflight": 32,
};
if ($("agent-defaults")) $("agent-defaults").onclick = () => {
  for (const [id, v] of Object.entries(AGENT_RECOMMENDED_DEFAULTS)) {
    if ($(id)) $(id).value = v;
  }
  flash("agent-flash", true, "已填入推荐默认值，点「保存」生效");
};

// P5/E1 Agent 参数：空字段 = 不修改；system_prompt 总是提交（允许清空回内置链）
$("agent-save").onclick = async () => {
  const agent = {};
  if ($("agent-mode")) agent.mode = $("agent-mode").value;
  for (const [k, id] of [
    ["max_rounds", "agent-max-rounds"], ["output_dir", "agent-output-dir"], ["budget_secs", "agent-budget-secs"], ["token_budget", "agent-token-budget"],
    ["history_limit", "agent-history-limit"], ["compact_trigger", "agent-compact-trigger"], ["compact_keep", "agent-compact-keep"],
    ["ctx_budget_tokens", "agent-ctx-budget-tokens"], ["compact_summary_tokens", "agent-compact-summary-tokens"],
    ["tool_result_limit", "agent-tool-result-limit"], ["tool_offload_chars", "agent-tool-offload-chars"], ["text_attach_limit", "agent-text-attach-limit"],
    ["retry_attempts", "agent-retry-attempts"], ["retry_base_ms", "agent-retry-base-ms"],
    ["llm_context_tokens", "agent-llm-context-tokens"],
    ["read_only_nudge_after", "agent-read-only-nudge-after"], ["read_only_stop_after", "agent-read-only-stop-after"],
    ["turn_round_limit", "agent-turn-round-limit"], ["no_progress_repeat_limit", "agent-no-progress-repeat-limit"],
    ["max_call_depth", "agent-max-call-depth"], ["ctx_handoff_limit", "agent-ctx-handoff-limit"],
    ["max_inflight", "agent-max-inflight"], ["max_total_inflight", "agent-max-total-inflight"],
  ]) {
    const raw = $(id).value.trim();
    if (raw !== "") agent[k] = Number(raw);
  }
  agent.system_prompt = $("agent-system-prompt").value;
  if ($("agent-role")) agent.role = $("agent-role").value.trim();
  if ($("agent-system-prompt-file")) agent.system_prompt_file = $("agent-system-prompt-file").value.trim();
  if ($("agent-appendix")) agent.appendix = $("agent-appendix").value;
  try {
    await api("PUT", "/api/config", { agent });
    flash("agent-flash", true, "已保存，下轮对话生效");
    if (typeof composerSetMode === "function") composerSetMode(agent.mode);
    loadConfig();
  } catch (e) { flash("agent-flash", false, e.message); }
};

let skillsCache = [], curSkill = null;
async function loadSkills() {
  try {
    skillsCache = (await api("GET", "/api/skills")).skills ?? [];
    renderSkills();
  } catch (e) { flash("skill-flash", false, "加载失败: " + e.message); }
}
function renderSkills() {
  const box = $("skills-list"); box.innerHTML = "";
  if (!skillsCache.length) box.innerHTML = '<div class="empty">（暂无技能）</div>';
  for (const s of skillsCache) {
    // 来源徽章：origin=preset 出厂（删除保护）/ 缺省 user 用户；老数据缺 origin 按 user 显示
    const isUser = s.origin !== "preset";
    const badge = `<span class="badge ${isUser ? "b-user" : "b-preset"}" title="${isUser ? "用户技能（可删除）" : "出厂技能（删除保护）"}">${isUser ? "用户" : "内置"}</span>`;
    const item = el(`<div class="skillitem"><span class="name">${esc(s.name)}</span>${badge}<span class="desc">${esc(s.description ?? "")}</span><span class="rev" title="在文件管理器中打开技能目录">${ICO.folder}</span></div>`);
    item.onclick = () => openSkill(s.name);
    item.querySelector(".rev").onclick = (e) => { e.stopPropagation(); reveal("skill", s.name, "skill-flash"); };
    box.appendChild(item);
    // R9/W6：配套工具区（tools_detail 由 host 从 tools.skill_tools 合入，含未启用项 + enabled 标记）。
    // 启停就地完成：永远走配置闸（现有启用集 ± 该工具 → PUT /api/config）；失败回滚 UI。
    const td = s.tools_detail ?? [];
    if (!td.length) continue;
    const zone = el(`<div class="skilltools"></div>`);
    for (const t of td) {
      const row = el(`<label class="skilltool"><input type="checkbox" ${t.enabled ? "checked" : ""}><span class="sname">${esc(t.name)}</span><span class="sdesc">${esc(t.description ?? "")}</span></label>`);
      row.querySelector("input").onchange = async (e) => {
        const on = e.target.checked;
        try {
          const c = (await api("GET", "/api/config")).config;
          const set = new Set((c.tools ?? []).filter((x) => x.enabled).map((x) => x.name));
          if (on) set.add(t.name); else set.delete(t.name);
          await api("PUT", "/api/config", { tools: { enabled: [...set] } });
          flash("skill-flash", true, on ? `已启用 ${t.name}（会话中 load_skill 后生效）` : `已禁用 ${t.name}`);
          loadConfig();
        } catch (err) {
          e.target.checked = !on; // 启用失败回滚勾选态
          flash("skill-flash", false, err.message);
        }
      };
      zone.appendChild(row);
    }
    box.appendChild(zone);
  }
}
// ── 0.2.0 技能总仓库（zh2673-git/skills）：两态卡片 + 一键安装 ────────────────
// 为什么是「另一个清单」而不是把已装列表改成市场：
//   已装列表回答「我现在有什么」，仓库清单回答「我还能装什么」。混成一张表就要在
//   同一个列表里混进几十个没装的条目，日常视图立刻变成噪声。
// 状态语义（host 侧 GET /api/skills/catalog → scripts/skill_install.py --list --json）：
//   same    本地与仓库树哈希一致
//   differs 本地已装但内容已漂移（本地改过，或仓库更新过）
//   missing 未安装
// 「已装」= same 或 differs。安装按钮对三者都给：differs 是「用仓库版本覆盖本地」
// ——这是用户自己的技能，覆盖前由浏览器 confirm 挡一道。
let catalogRows = [];
let catalogOpen = false;

const CATALOG_STATE = {
  same: { label: "已装", cls: "b-user", hint: "与仓库一致" },
  differs: { label: "已改", cls: "b-skill", hint: "本地内容与仓库不同（安装会用仓库版本覆盖）" },
  missing: { label: "未装", cls: "", hint: "仓库里有，本地没有" },
};

function catalogCard(r) {
  const st = CATALOG_STATE[r.state] ?? { label: r.state ?? "?", cls: "", hint: "" };
  const name = esc(r.name);
  const desc = esc(r.description ?? "");
  const origin = r.origin === "preset" ? "内置" : "用户";
  const row = el(
    `<div class="skillitem" data-name="${name}">` +
      `<span class="name">${name}</span>` +
      `<span class="badge ${st.cls}" title="${esc(st.hint)}">${st.label}</span>` +
      `<span class="badge" title="总仓库里的来源标记">${origin}</span>` +
      `<span class="desc">${desc}</span>` +
      `<button class="btn ghost" data-act="install" style="padding:4px 10px;white-space:nowrap">` +
      `${r.state === "missing" ? "安装" : "重装"}</button>` +
    `</div>`
  );
  row.querySelector('[data-act="install"]').onclick = (e) => {
    e.stopPropagation();
    installSkill(r);
  };
  return row;
}

function renderCatalog() {
  const box = $("skills-catalog-list");
  if (!box) return;
  const q = ($("skills-catalog-q")?.value ?? "").trim().toLowerCase();
  const rows = catalogRows.filter(
    (r) => !q || r.name.toLowerCase().includes(q) || (r.description ?? "").toLowerCase().includes(q)
  );
  box.innerHTML = "";
  if (!rows.length) {
    box.innerHTML = `<div class="empty">${catalogRows.length ? "（没有匹配的技能）" : "（清单为空）"}</div>`;
    return;
  }
  // 未装的排前面：进来是为了找「还能装什么」，已装的不该占头部
  const order = { missing: 0, differs: 1, same: 2 };
  rows.sort((a, b) => (order[a.state] ?? 9) - (order[b.state] ?? 9) || a.name.localeCompare(b.name));
  for (const r of rows) box.appendChild(catalogCard(r));
}

async function loadCatalog(force) {
  const box = $("skills-catalog-list");
  if (!box) return;
  if (catalogRows.length && !force) {
    renderCatalog();
    return;
  }
  box.innerHTML = '<div class="empty">读取技能总仓库…（首次约 5 秒）</div>';
  try {
    const v = await api("GET", "/api/skills/catalog");
    catalogRows = v.skills ?? [];
    renderCatalog();
    const n = { same: 0, differs: 0, missing: 0 };
    for (const r of catalogRows) n[r.state] = (n[r.state] ?? 0) + 1;
    flash("skills-catalog-flash", true,
      `共 ${catalogRows.length} 个 · 已装 ${n.same} · 已改 ${n.differs} · 未装 ${n.missing}` +
      (v.commit ? ` · 提交 ${String(v.commit).slice(0, 8)}` : ""));
  } catch (e) {
    box.innerHTML = `<div class="empty">读取失败：${esc(e.message)}</div>`;
    flash("skills-catalog-flash", false, e.message);
  }
}

async function installSkill(r) {
  const what = r.state === "missing" ? "安装" : "用仓库版本覆盖";
  if (r.state !== "missing" && !confirm(`${what}技能「${r.name}」？\n本地内容会被替换（哈希一致才算成功）。`)) return;
  flash("skills-catalog-flash", true, `正在${what} ${r.name}…`);
  try {
    const v = await api("POST", "/api/skills/install", { name: r.name });
    const one = (v.results ?? [])[0] ?? {};
    const size = one.bytes ? `，${one.bytes} 字节` : "";
    flash("skills-catalog-flash", true, `${r.name} 已${what}${size}（下一轮对话可见）`);
    // 局部刷新：重拉清单（状态可能从 missing → same），再刷已装列表
    await loadCatalog(true);
    await loadSkills();
  } catch (e) {
    flash("skills-catalog-flash", false, e.message);
  }
}

const catalogToggle = $("skill-catalog-toggle");
if (catalogToggle) {
  catalogToggle.onclick = () => {
    catalogOpen = !catalogOpen;
    const box = $("skills-catalog");
    if (box) box.hidden = !catalogOpen;
    if (catalogOpen) loadCatalog(false);
  };
}
const catalogReload = $("skills-catalog-reload");
if (catalogReload) catalogReload.onclick = () => loadCatalog(true);
const catalogQ = $("skills-catalog-q");
if (catalogQ) catalogQ.oninput = () => renderCatalog();

// ── 设置面板「📂 源文件」：host 代为在文件管理器中打开配置源文件位置（浏览器禁 file:// 跳转）──
async function reveal(target, name, flashId) {
  try {
    await api("POST", "/api/reveal?target=" + target + (name ? "&name=" + encodeURIComponent(name) : ""));
    flash(flashId, true, "已在文件管理器中打开");
  } catch (e) { flash(flashId, false, e.message); }
}
$("llm-reveal").onclick = () => reveal("config", null, "llm-flash");
// ── F2：记忆页（画像可见化）──────────────────────────────────────────────────
// 设计取舍（对齐 I-20261108-02「设置把『我做的决定』和『系统现在的状态』混成一件」）：
// 1. **能看**：此前画像只在 prompt 里生效，用户完全看不见——写错了也不知道，
//    而它每轮都影响回答。可见化本身就是修 bug。
// 2. **只能删**：新增/编辑走对话（`profile.py`），因为画像是**观察的结论**，
//    用户手写一条「我喜欢简洁」不是观察而是一条命令；命令说在对话里，由模型落成画像。
//    但删除必须是用户的权力：写错的结论会让模型每轮带着它犯同一个错。
// 3. **分层展示**：全局 → 各域 → 观察。域按「作用范围」而非角色分（见 04 文档），
//    UI 直接把这条判据写进每组标题，用户看到结构就学会判据。
const MEM_KIND_LABEL = { user: "关于你", model: "模型脾气", workflow: "工作方式", env: "环境" };
let memData = null;

async function loadMemory() {
  const box = $("mem-body"), stat = $("mem-stat");
  if (!box) return;
  box.innerHTML = '<div class="empty">读取中…</div>';
  try {
    const v = await api("GET", "/api/profile");
    memData = v.profile ?? {};
    renderMemory();
  } catch (e) {
    stat.textContent = "读取失败";
    box.innerHTML = `<div class="empty">画像读取失败: ${esc(e.message)}</div>`;
  }
}

function memCount(p) {
  const secs = (p.sections ?? []).length, notes = (p.notes ?? []).length;
  const doms = Object.keys(p.domains ?? {}).length;
  return `全局 ${secs} 章节 · ${notes} 条观察 · ${doms} 个域`;
}

function renderMemory() {
  const box = $("mem-body"), stat = $("mem-stat");
  if (!box) return;
  const p = memData ?? {};
  box.innerHTML = "";
  const secs = p.sections ?? [], notes = p.notes ?? [], doms = p.domains ?? {};

  if (p.corrupt) {
    box.appendChild(el(`<div class="mem-warn">profile.json 解析失败——已按空画像展示，<b>原文件未改动</b>。请点「源文件」人工核对。</div>`));
  }
  const empty = !secs.length && !notes.length && !Object.keys(doms).length;
  if (!p.exists || (empty && !p.corrupt)) {
    stat.textContent = p.exists ? "画像是空的" : "还没有画像";
    box.appendChild(el(`<div class="empty">还没有记下任何结论。<br>聊天时我若发现稳定的规律（你怎么偏好、这个域怎么做事），会记到这里——不用你手动填。</div>`));
    return;
  }
  stat.textContent = memCount(p) + (p.current_domain ? ` · 当前域 ${p.current_domain}` : " · 未选域（只用全局）");

  // ① 全局：换到哪都对的事实
  box.appendChild(memGroupHead("全局（换到哪都对）", `每轮注入 · 上限内合并`, false));
  const gbody = el(`<div class="mem-g"></div>`);
  if (!secs.length && !notes.length) gbody.appendChild(el(`<div class="empty">全局层为空——所有结论都在域里，或尚未记录</div>`));
  for (const s of secs) gbody.appendChild(memSection(s, ""));
  box.appendChild(gbody);

  // ② 域：同一件事在不同场合的不同版本
  const names = Object.keys(doms);
  if (names.length) {
    box.appendChild(memGroupHead("域（换到别处就错）", `${names.length} 个 · 上限 ${p.max_domains ?? 8}`, false));
    for (const name of names) {
      const d = doms[name] ?? {};
      const cur = name === p.current_domain;
      const head = el(`<div class="mem-domain-head${cur ? " cur" : ""}"></div>`);
      head.innerHTML = `<span class="mem-dname">${esc(name)}</span>` +
        (cur ? `<span class="mem-cur">当前</span>` : "") +
        `<span class="mem-dcnt">${(d.sections ?? []).length} 章节 · ${(d.notes ?? []).length} 观察</span>` +
        `<button class="mem-del" title="删除整个域（只删这个域，不动全局）">${ICO.trash}</button>`;
      head.querySelector(".mem-del").onclick = () => memDelete("domain-rm", name, "", `域「${name}」`);
      box.appendChild(head);
      const body = el(`<div class="mem-g domain"></div>`);
      for (const s of d.sections ?? []) body.appendChild(memSection(s, name));
      for (const n of d.notes ?? []) body.appendChild(memNote(n, name));
      if (!(d.sections ?? []).length && !(d.notes ?? []).length) {
        body.appendChild(el(`<div class="empty">（空域）</div>`));
      }
      box.appendChild(body);
    }
  }

  // ③ 观察：原始记录（进 prompt 只取最近几条，这里全列——「我记过什么」要能查全）
  if (notes.length) {
    box.appendChild(memGroupHead("观察（原始记录，不是结论）", `${notes.length} 条 · 进上下文只取最近 10 条`, false));
    const nb = el(`<div class="mem-g"></div>`);
    for (const n of notes) nb.appendChild(memNote(n, ""));
    box.appendChild(nb);
  }

  const foot = el(`<p class="hint" style="margin-top:10px"></p>`);
  foot.textContent = "域按「作用范围」分，不按角色分：换到别处会错 → 域；换到哪都对 → 全局。" +
    "系统不会自己猜域（猜错比不猜更坏），切域请让我在对话里做。";
  box.appendChild(foot);
}

function memGroupHead(title, meta) {
  const h = el(`<div class="mem-head"></div>`);
  h.innerHTML = `<span class="mem-t">${esc(title)}</span><span class="mem-m">${esc(meta)}</span>`;
  return h;
}

function memSection(s, domain) {
  const row = el(`<div class="mem-sec"></div>`);
  const kind = MEM_KIND_LABEL[s.kind] ?? s.kind ?? "";
  row.innerHTML =
    `<div class="mem-sh"><span class="mem-kind k-${esc(s.kind ?? "")}">${esc(kind)}</span>` +
    `<span class="mem-sid">${esc(s.id ?? "")}</span>` +
    `<span class="mem-stitle">${esc(s.title ?? "")}</span>` +
    `<button class="mem-del" title="删除这个章节（删了就真不记得了）">${ICO.trash}</button></div>` +
    `<div class="mem-sbody">${esc(s.body ?? "")}</div>`;
  row.querySelector(".mem-del").onclick = () => memDelete("section-rm", s.id, domain, `章节「${s.title || s.id}」`);
  return row;
}

function memNote(n, domain) {
  const row = el(`<div class="mem-note"></div>`);
  const tags = (n.tags ?? []).map((t) => `<span class="itag">${esc(t)}</span>`).join("");
  row.innerHTML =
    `<span class="mem-kind k-${esc(n.kind ?? "")}">${esc(MEM_KIND_LABEL[n.kind] ?? n.kind ?? "")}</span>` +
    `<span class="mem-ntext">${esc(n.text ?? "")}</span>` +
    (tags ? `<span class="mem-ntags">${tags}</span>` : "") +
    `<span class="mem-nid">${esc(n.id ?? "")}</span>` +
    `<button class="mem-del" title="删掉这条观察">${ICO.trash}</button>`;
  row.querySelector(".mem-del").onclick = () => memDelete("note-rm", n.id, domain, "这条观察");
  return row;
}

// 删除：两步确认放在**按钮原位**（不用 window.confirm——它会遮住列表，
// 用户看不见自己在删哪一条；与灵感删除同一裁决线）。
async function memDelete(op, id, domain, label) {
  const msg = `删掉${label}？这会真的从 profile.json 里移除。`;
  if (!window.confirm(msg)) return;
  try {
    await api("POST", "/api/profile", { op, id, domain });
    flash("skill-flash", true, `已删除：${label}`);
    await loadMemory();
  } catch (e) {
    flash("skill-flash", false, "删除失败: " + e.message);
  }
}

$("mem-refresh").onclick = () => loadMemory();
$("mem-reveal").onclick = () => reveal("config", null, "skill-flash");

// ── F3：能力总览（设置抽屉的目录页）──────────────────────────────────────────
// 三列 = 三类决定来源（见 index.html 注释）。每列的值都从**已有数据**推出来，
// 不新增任何后端接口：
//   · 你决定的 → loadConfig 已拉到的 llm / agent / tools
//   · 它带的牌 → tools 的 pool 分类 + skillsCache
//   · 它记得的事 → loadMemory 已拉到的 profile
// 点行跳页签，不展开不弹窗——目录的价值是「一眼看清 + 一步到位」。
function ovSet(id, text) {
  const node = $(id);
  if (node) node.textContent = text;
}

function renderOverview() {
  if (!$("cap-overview")) return;
  const c = window.__cfgCache;
  if (c) {
    const m = c.llm ?? {};
    ovSet("ov-llm", m.model ? `${m.provider ?? "?"} · ${m.model}` : (m.provider ?? "未配置"));
    const tools = c.tools ?? [];
    const on = tools.filter((t) => t.enabled).length;
    ovSet("ov-tools", on ? `${on} / ${tools.length} 启用` : "未启用任何工具");
    const a = c.agent ?? {};
    const bits = [];
    if (a.max_rounds) bits.push(`≤${a.max_rounds} 轮`);
    if (a.budget_secs > 0) bits.push(`${a.budget_secs}s`);
    if (a.token_budget > 0) bits.push(`${a.token_budget} tok`);
    ovSet("ov-agent", bits.length ? bits.join(" · ") : "全部用缺省");
    // 通道（external_channels.im）：只报开关状态，不回显任何凭据。
    const im = (c.external_channels ?? {}).im ?? {};
    const imBits = [];
    if (im.enabled) imBits.push("总开关开");
    if (im.enable_dingtalk) imBits.push("钉钉");
    if (im.enable_qq) imBits.push("QQ");
    ovSet("ov-im", imBits.length ? imBits.join(" · ") : "未启用");
    // 分发（publish）：走 /api/publish/config，不在 /api/config 里。
    // 没打开过分发页时 pubState.platforms 为空——显示「未加载」而不是「0/0 就绪」，
    // 后者会让人以为一个平台都没有。
    const plats = pubState.platforms || [];
    if (!plats.length) ovSet("ov-pub", "未加载");
    else {
      const rdy = plats.filter((x) => x.ready).length;
      ovSet("ov-pub", `${rdy} / ${plats.length} 就绪`);
    }
    const st = tools.filter((t) => t.pool === "skill").length;
    const mc = tools.filter((t) => t.pool === "mcp").length;
    const mcOn = tools.filter((t) => t.pool === "mcp" && t.enabled).length;
    ovSet("ov-pool", `技能 ${st} · MCP ${mcOn}/${mc}`);
  }
  // 群名册：取 loadGroups 留下的缓存，**这里不发请求**——总览是只读目录，
  // 不该为它多打一次 /api/groups（何况每条 groups 响应背后是一轮成员探活）。
  // 没进过群面板时显示「未加载」，不显示「0 个」：后者读起来像「查过了，确实没有」。
  if (groupsLoaded) {
    const gs = groupsCache;
    const orch = gs.map((g) => g.orchestrator).filter(Boolean).length;
    ovSet("ov-groups", gs.length ? `${gs.length} 个 · ${orch} 个编排者` : "还没有群");
  } else {
    ovSet("ov-groups", "未加载");
  }
  if (skillsCache.length || c) {
    const preset = skillsCache.filter((s) => s.origin === "preset").length;
    ovSet("ov-skills", skillsCache.length
      ? `${skillsCache.length} 个（内置 ${preset} · 用户 ${skillsCache.length - preset}）`
      : "暂无技能");
  }
  const p = memData;
  if (p) {
    const ns = (p.sections ?? []).length, nn = (p.notes ?? []).length;
    const nd = Object.keys(p.domains ?? {}).length;
    ovSet("ov-mem", p.exists ? `${ns} 章节 · ${nn} 观察 · ${nd} 域` : "还没有画像");
    ovSet("ov-dom", p.current_domain ? p.current_domain : "未选域（只用全局）");
  }
}

// 点行跳页签：交给 app-settings-shell.js 的 window.rsiOpenSetting——
// 它做的是同一件事（点按钮复用既有切换逻辑），但顺带写深链、滚到落点、闪一下高亮。
// 三条跳转路径（总览行 / 搜索结果 / #/settings/... 深链）共用它，
// 否则每加一条入口就要各自维护一份「切换 + 滚动 + 状态」的实现。
// shell 没加载时退回裸点击：总览不该因为一个可选脚本缺失变成死链。
function ovGoto(tab) {
  if (typeof window.rsiOpenSetting === "function") { window.rsiOpenSetting(tab); return; }
  const btn = [...document.querySelectorAll("#drawer .tabs button")].find((b) => b.dataset.tab === tab);
  if (btn) btn.click();
}

// 点行跳转已搬到 app-settings-shell.js：总览行现在带 data-tab + data-anchor，
// 要落到具体字段（而不是只切页签），那条路径与搜索结果、深链共用 shellOpen 一处实现。
// 这里保留 ovGoto 作为无 shell 时的兜底入口。

// ── 群面板（P5）──────────────────────────────────────────────────────────────
// 后端契约（host/src/web/api/groups.rs）：
//   GET    /api/groups             → { groups: [{id,name,members,orchestrator,session_id,created_at}] }
//   GET    /api/groups/<gid>       → { group: {…, members_online: [{name,online,reason}] } }
//   POST   /api/groups             → { group } ；失败 400 + error.field + details.offline[]
//   DELETE /api/groups/<gid>       → { deleted }
//
// 三条不在前端做的事（都是刻意的，不是还没做）：
//  ① 不自己拼 id：`groups::slug` 只留 [a-z0-9-]，中文名折不出 id。前端只**提前拦**并提示
//     「请显式填 id」，真正的判定仍在 Host（前端判据与 Host 判据不一致时以 Host 为准）。
//  ② 不在前端做「选任务 → 派给谁」：群是名册，派活是编排者 agent 在会话里 @ 谁。
//  ③ 不缓存成员的在线结论：探活是**当时**的事实（对方随时会被 taskkill），
//     所以进面板、点刷新、建群前都重新探；列表里的徽章只代表上一次探活的结果，
//     文案写「上次探活」而不是「在线」，免得用户把它当实时状态。
let groupsCache = [];
let groupsLoaded = false; // 没加载过时概览显示「—」，而不是「0 个」——后者像「查过了，确实没有」

async function loadGroups() {
  const box = $("groups-list");
  if (!box) return;
  box.innerHTML = `<p class="hint" style="margin:0">读取群名册…</p>`;
  try {
    const v = await api("GET", "/api/groups");
    groupsCache = v.groups || [];
    groupsLoaded = true;
    renderGroups(groupsCache);
    renderOverview(); // 概览的「群名册」取这份缓存，不发新请求
  } catch (e) {
    box.innerHTML = `<p class="flash err">读取群名册失败：${esc(e.message)}</p>`;
  }
}

function renderGroups(list) {
  const box = $("groups-list");
  if (!box) return;
  const cnt = $("grp-cnt");
  if (cnt) cnt.textContent = list.length ? `${list.length} 个` : "";
  box.innerHTML = "";
  if (!list.length) {
    box.innerHTML = '<p class="hint" style="margin:0">还没有群。用上面的「新建群」建一个：' +
      "名册里的实例必须都在线，否则群建出来也派不到活。</p>";
    return;
  }
  const chipsOf = new Map(); // gid → 成员徽章容器（探活回来后原地重画，不重铺整行）
  for (const g of list) {
    const row = document.createElement("div");
    row.style.cssText = "display:flex; align-items:flex-start; gap:10px; padding:8px 10px; " +
      "border:1px solid var(--border-soft,#e5e5e5); border-radius:10px; margin-bottom:8px";
    const head = document.createElement("div");
    head.style.cssText = "flex:1; min-width:0";
    const created = g.created_at ? new Date(g.created_at * 1000).toLocaleString() : "";
    head.innerHTML =
      `<div style="font-weight:600">${esc(g.name)}` +
      (g.name !== g.id ? ` <span class="hint" style="font-weight:400">${esc(g.id)}</span>` : "") + `</div>` +
      `<div class="hint" style="margin:2px 0 0">编排 <b>${esc(g.orchestrator)}</b> · 会话 ` +
      `<code>${esc(g.session_id || "grp-" + g.id)}</code>` +
      (created ? ` · 建于 ${esc(created)}` : "") + `</div>`;
    const chips = document.createElement("div");
    chips.style.cssText = "display:flex; flex-wrap:wrap; gap:6px; margin-top:6px";
    chips.innerHTML = (g.members || []).map((n) =>
      `<span data-mem="${escAttr(n)}" style="display:inline-flex; align-items:center; gap:4px; ` +
      `font-size:12px; padding:2px 8px; border-radius:999px; border:1px solid var(--border-soft,#e5e5e5); ` +
      `color:var(--faint)">${ICO.dot} ${esc(n)}${n === g.orchestrator ? " · 编排" : ""}</span>`).join("");
    chipsOf.set(g.id, chips);
    head.appendChild(chips);
    row.appendChild(head);

    const del = document.createElement("button");
    del.type = "button";
    del.className = "btn ghost";
    del.style.whiteSpace = "nowrap";
    del.title = "只删名册，不删会话历史";
    del.innerHTML = ICO.trash + " 删除";
    del.onclick = () => deleteGroup(g);
    row.appendChild(del);

    box.appendChild(row);
  }
  // 逐个群探活（不并发）：离线实例每次 connect 要退 ~1.5s，八个群一起探就是八条
  // 同时挂住的连接，而后端每条请求内部本来就已经并行探过成员了。
  (async () => {
    for (const g of list) {
      const tab = $("tab-groups");
      if (tab && tab.hidden) return; // 用户已切走：别在后台替他探活
      const rows = await probeGroup(g.id);
      if (rows) paintGroupMembers(chipsOf.get(g.id), rows);
    }
  })();
}

async function probeGroup(gid) {
  try {
    const v = await api("GET", "/api/groups/" + encodeURIComponent(gid));
    return v.group?.members_online ?? null;
  } catch (e) {
    return null; // 单个群探活失败不该毁掉整张列表（可能刚被别处删掉）
  }
}

function paintGroupMembers(chips, rows) {
  if (!chips || !rows) return;
  chips.innerHTML = rows.map((m) => {
    const on = m.online !== false;
    const color = on ? "var(--ok)" : "var(--warn)";
    const title = on ? "上次探活：在线" : "上次探活离线：" + (m.reason || "原因未给");
    return `<span data-mem="${escAttr(m.name)}" title="${escAttr(title)}" style="display:inline-flex; ` +
      `align-items:center; gap:4px; font-size:12px; padding:2px 8px; border-radius:999px; ` +
      `border:1px solid var(--border-soft,#e5e5e5); color:${color}">` +
      `${on ? ICO.dotOn : ICO.dot} ${esc(m.name)}</span>`;
  }).join("");
}

async function deleteGroup(g) {
  const msg = `删掉群「${g.name}」（${g.id}）？\n只删名册，不删会话 ${g.session_id || "grp-" + g.id} 的历史。`;
  if (!window.confirm(msg)) return;
  try {
    await api("DELETE", "/api/groups/" + encodeURIComponent(g.id));
    flash("grp-flash", true, `已删除群 ${g.id}`);
    await loadGroups();
  } catch (e) {
    flash("grp-flash", false, "删除失败：" + e.message);
  }
}

if ($("grp-create")) $("grp-create").onclick = async () => {
  const btn = $("grp-create");
  const name = $("grp-name").value.trim();
  const id = $("grp-id").value.trim();
  // 前端只拦最容易被后端拒的那一种：中文名 + 空 id。`groups::slug` 只留 [a-z0-9-]，
  // 这里放过就等于让用户先等一轮探活再收到「id 缺失」。
  if (!id && name && !/[a-z0-9]/i.test(name)) {
    flash("grp-flash", false, "中文名折不出 id，请显式填群 id（小写字母/数字/连字符）");
    $("grp-id").focus();
    return;
  }
  const members = $("grp-members").value.split(/[,，]/).map((s) => s.trim()).filter(Boolean);
  if (!members.length) {
    flash("grp-flash", false, "成员名册不能为空（1-8 个在线实例名，逗号分隔）");
    $("grp-members").focus();
    return;
  }
  const orchestrator = $("grp-orchestrator").value.trim();
  btn.disabled = true;
  flash("grp-flash", true, "探活成员并建群中…");
  try {
    const body = { name, members };
    if (id) body.id = id;
    if (orchestrator) body.orchestrator = orchestrator;
    const v = await api("POST", "/api/groups", body);
    flash("grp-flash", true, `已建群 ${v.group?.id ?? ""}（会话 ${v.group?.session_id ?? ""}）`);
    for (const k of ["grp-name", "grp-id", "grp-members", "grp-orchestrator"]) $(k).value = "";
    await loadGroups();
  } catch (e) {
    // details.offline 是这条错误的全部价值：哪个成员、为什么离线，用户照着这句就能修
    const off = e.payload?.details?.offline;
    const why = Array.isArray(off) && off.length
      ? "（" + off.map((x) => `${x.name}：${x.reason}`).join("；") + "）"
      : "";
    flash("grp-flash", false, e.message + why);
  } finally { btn.disabled = false; }
};

if ($("grp-refresh")) $("grp-refresh").onclick = () => loadGroups();

// 折叠：与 LLM 页同款交互（那两个 poolhead 是静态 HTML，加载时绑一次即可）。
document.querySelectorAll("#tab-groups .poolhead.collapsible").forEach((head) => {
  const body = head.nextElementSibling;
  if (!body) return;
  head.onclick = () => {
    body.hidden = !body.hidden;
    head.classList.toggle("closed", body.hidden);
  };
});

// ── 内容分发面板（I-20261108-07）────────────────────────────────────────────
// 设计取舍：面板只做两件事——「显示每个平台能不能用、缺什么」和「开关 + 填凭证」。
// 不在面板里造「选稿件/点发布」的流程：稿件是文件，发布是 `scripts/publish.py send`，
// agent 一条命令就能干，把发布流程搬进 UI 只会多一套要维护的状态机。
// 面板的价值在第 1 件——`sau` 没装、某个平台没登录、AppSecret 没填，这些只能在这里看见。
let pubState = { platforms: [] };

async function loadPublish() {
  const list = $("pub-list");
  if (!list) return;
  try {
    const r = await api("GET", "/api/publish/config");
    pubState = r;
    $("pub-account").value = (r.defaults && r.defaults.account) || "creator";
    renderPublish(r.platforms || []);
  } catch (e) {
    list.innerHTML = `<p class="flash err">读取分发配置失败：${esc(e.message)}</p>`;
  }
}

function renderPublish(rows) {
  const box = $("pub-list");
  if (!rows.length) { box.innerHTML = `<p class="hint">没有可选平台。</p>`; return; }
  box.innerHTML = rows.map((p) => {
    const pcfg = (pubState.platforms || []).find((x) => x.platform === p.platform) || {};
    const ready = p.ready
      ? `<span class="flash ok">就绪</span>`
      : `<span class="flash err">不可用</span>`;
    // 不可用原因要完整露出：用户照着这句话就能去修（装 sau / 登录 / 填 secret）
    const why = p.ready ? "" : `<div class="hint" style="white-space:pre-wrap;color:#c66">${esc(p.reason)}</div>`;
    const kinds = (p.kinds || []).join(" / ");
    const wx = p.platform === "wechat" ? `
      <div class="field"><label>AppID</label><input data-pub="wechat.appid" value="${escAttr(p.appid || "")}" placeholder="wx..."></div>
      <div class="field"><label>AppSecret（保存后只显示掩码）</label><input data-pub="wechat.app_secret" type="password" value="" placeholder="${p.secret_set ? "已设置，留空不修改" : "未设置"}"></div>
      <div class="field"><label>作者名（≤16 字，可空）</label><input data-pub="wechat.author" value="${escAttr(p.author || "")}"></div>
      <label style="display:flex;gap:6px;align-items:center;margin:6px 0">
        <input type="checkbox" data-pub="wechat.auto_publish" ${p.auto_publish ? "checked" : ""}>
        <span>直接发布（不勾=只进草稿箱，更安全）</span>
      </label>` : "";
    return `<div class="ov" style="margin-bottom:10px">
      <label style="display:flex;gap:8px;align-items:center;font-weight:600">
        <input type="checkbox" data-pub="${p.platform}.enabled" ${p.enabled ? "checked" : ""}>
        <span>${esc(p.label)}</span>
        <span class="hint" style="font-weight:400">（可发：${esc(kinds)}）</span>
        ${ready}
      </label>
      ${why}
      ${wx}
    </div>`;
  }).join("");
}

function esc(s) { return String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c])); }
function escAttr(s) { return esc(s); }

document.addEventListener("click", async (e) => {
  if (!e.target.closest || !e.target.closest("#pub-save")) return;
  const platforms = {};
  document.querySelectorAll("[data-pub]").forEach((el) => {
    const [plat, key] = el.dataset.pub.split(".");
    platforms[plat] = platforms[plat] || {};
    if (el.type === "checkbox") platforms[plat][key] = el.checked;
    else if (el.type === "password") { if (el.value) platforms[plat][key] = el.value; }  // 空 = 不修改
    else platforms[plat][key] = el.value;
  });
  try {
    await api("POST", "/api/publish/config", { platforms, defaults: { account: $("pub-account").value || "creator" } });
    flash("pub-flash", true, "已保存，下一轮生效");
    await loadPublish();
  } catch (err) {
    flash("pub-flash", false, "保存失败：" + err.message);
  }
});

// ── 外部通道通用扩展点：整段 JSON → PUT external_channels（后端只接受 string/bool/number，敏感字段留空/掩码对象不改）──
$("channels-save").onclick = async () => {
  const raw = $("channels-json").value.trim();
  if (!raw) { flash("channels-flash", false, "内容为空，未保存"); return; }
  let ext;
  try { ext = JSON.parse(raw); } catch (e) { flash("channels-flash", false, "JSON 解析失败: " + e.message); return; }
  if (!ext || typeof ext !== "object" || Array.isArray(ext)) { flash("channels-flash", false, "必须是 JSON 对象"); return; }
  // 敏感字段回显为 {key_set,key_tail} 掩码对象：这类值表示"未改动"，从提交中剔除（留空=不修改）
  const isMask = (v) => v && typeof v === "object" && !Array.isArray(v) && Object.prototype.hasOwnProperty.call(v, "key_set");
  for (const sec of Object.values(ext)) {
    if (!sec || typeof sec !== "object" || Array.isArray(sec)) continue;
    for (const k of Object.keys(sec)) if (isMask(sec[k])) delete sec[k];
  }
  if (!Object.keys(ext).length) { flash("channels-flash", true, "无改动，已跳过保存"); loadConfig(); return; }
  try {
    await api("PUT", "/api/config", { external_channels: ext });
    await loadConfig();
    flash("channels-flash", true, "已保存（消费方下次读取生效）");
  } catch (e) { flash("channels-flash", false, e.message); }
};
