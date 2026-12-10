/* M 轮：媒体站点预设（选站点即填端点；登录式来源只差一次登录）
 *
 * 数据源：vendor/media-presets.json —— 由 skills/media-gen/tools/media_presets.py
 * 同源生成（.scratch/gen_media_presets_web.py），静态文件落在 vendor/ 下
 * （web-dist 的 vendor 白名单放行 .json），故不新增 Rust 路由、不重编译 host。
 *
 * 两类来源，面板上是两种形态：
 *   ① 要 key 的 HTTP 站点（modelscope/zhipu/siliconflow/dashscope/…）：
 *      选站点 → 申请 key ↗ → 粘贴 → 保存。
 *   ② 要登录的 CLI 来源（可灵 kling-cn / 即梦 jimeng）：预设里带 login 块 →
 *      面板渲染出「装一次 / 登录 / 自查」三行可复制命令，**api_key 那一行自动隐藏**
 *      （它根本不读 key，留着只会让人以为还要再填一个）。
 *
 * 为什么登录命令只给文本、不放「一键登录」：
 *   `kling login` 是浏览器 OAuth，5 分钟窗口内要人点，代跑必然挂到工具超时；
 *   更糟的是它**会先清掉本机原有登录态**——这种事只能用户自己在终端做。
 *   `jimeng token add` 同理，sessionid 要用户自己从浏览器 F12 取。
 *   先例：index.html 里 GitHub 登录块同一个取舍（gh auth login 阻塞，实测 K502）。
 *
 * 为什么没有「重新检测」按钮：
 *   登录态只有 CLI 侧知道（kling who_am_i / jimeng token pool），而浏览器没有执行通道，
 *   宿主也没有通用执行端点（web/mod.rs 是手写 match 路由表，加一条要重编译 Rust，
 *   本轮明确不改 Rust）。放一个点了没反应的按钮，比没有按钮更坏——它给出假状态。
 *   所以检测留在对话里：登录完说一句「检测登录态」，我用
 *   `media_gen.py --op sites` 读真状态并把可用模型名列出来。
 *
 * 为什么要隐藏 api_key：`requires_key:false` 原本只影响一行文案（旧版第 91 行），
 *   不会收起输入框。用户在「可灵（登录）」下看到一个空的 api_key 框，会以为配置没做完
 *   ——这正是「点平台 → 登录 → 直接用」这条路上最后一个假动作。
 *
 * 触发点：app-settings.js 的 loadConfig() 在回显完 media 段字段后调用
 * initMediaSiteSelectors()——那时 base_url 才是「服务端已保存的值」，可反查站点。
 * 本文件必须晚于 app-settings.js 加载（index.html 里排在 app-wordmark.js 之后），
 * 否则调用点上 typeof 判定为 undefined，下拉不出现（但字段仍可手填，不报错）。
 */

var mediaPresetsData = null;

function mediaKeyMemId(kind, id) { return "react-agent:mediakey:" + kind + ":" + id; }

function mediaPreset(id, kind) {
  if (!mediaPresetsData || !id) return null;
  const p = (mediaPresetsData.presets || []).find((x) => x.id === id);
  if (!p) return null;
  const arm = p[kind];
  if (!arm || typeof arm !== "object") return null;
  return Object.assign({
    id: p.id, name: p.name, key_url: p.key_url || "",
    requires_key: !!p.requires_key, free_note: p.free_note || "",
    // v2：login 块必须显式带出来。旧版 Object.assign 只从 arm 取，p.login 被丢掉，
    // 于是「登录式来源」在前端和普通站点长得一模一样——这就是它渲染不出登录行的原因。
    login: p.login && typeof p.login === "object" ? p.login : null,
  }, arm);
}

function mediaEl(kind, suffix) {
  return $(kind === "image" ? "media-img-" + suffix : "media-vid-" + suffix);
}

function mediaCurSite(kind) {
  if (!mediaPresetsData) return "";
  const baseEl = mediaEl(kind, "base");
  const base = ((baseEl && baseEl.value) || "").trim().replace(/\/+$/, "");
  if (!base) return "";
  for (const id of (mediaPresetsData.media || {})[kind] || []) {
    const arm = mediaPreset(id, kind);
    if (arm && (arm.base_url || "").replace(/\/+$/, "") === base) return id;
  }
  return "";
}

// ── 登录行 ──────────────────────────────────────────────────────────────────
// 内容全部来自预设的 login 块，前端不硬编码任何命令：换 CLI / 换命令只改
// media_presets.py 一处，再跑 .scratch/gen_media_presets_web.py。

function mediaCopy(text, btn) {
  const done = () => {
    const old = btn.textContent;
    btn.textContent = "已复制";
    setTimeout(() => { btn.textContent = old; }, 1200);
  };
  const fallback = () => {
    // file:// 或非安全上下文里 navigator.clipboard 不存在，退回 execCommand
    const t = document.createElement("textarea");
    t.value = text;
    t.style.position = "fixed";
    t.style.opacity = "0";
    document.body.appendChild(t);
    t.select();
    try { document.execCommand("copy"); done(); } catch (e) { /* 复制失败就不装成功 */ }
    t.remove();
  };
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(done, fallback);
  } else fallback();
}

function mediaBuildLoginRow(kind) {
  if (mediaEl(kind, "login-field")) return;
  const anchor = mediaEl(kind, "note");
  if (!anchor || !anchor.parentNode) return;
  const box = document.createElement("div");
  box.className = "field media-login-field";
  box.id = "media-" + (kind === "image" ? "img" : "vid") + "-login-field";
  box.hidden = true;

  const label = document.createElement("label");
  label.textContent = "登录（这个来源不用 api_key）";
  const lines = document.createElement("div");
  lines.className = "media-cmd-list";
  lines.id = box.id.replace("-login-field", "-login-lines");
  const note = document.createElement("p");
  note.className = "hint";
  note.id = box.id.replace("-login-field", "-login-note");
  note.style.marginTop = "-2px";

  box.append(label, lines, note);
  anchor.parentNode.insertBefore(box, anchor.nextSibling);
}

function mediaRenderLogin(kind, p) {
  const box = mediaEl(kind, "login-field");
  if (!box) return;
  const lg = p && p.login;
  box.hidden = !lg;
  if (!lg) return;
  const lines = mediaEl(kind, "login-lines");
  if (lines) {
    lines.textContent = "";
    const add = (tag, cmd) => {
      if (!cmd) return;
      const row = document.createElement("div");
      row.className = "media-cmd-row";
      const t = document.createElement("span");
      t.className = "media-cmd-tag";
      t.textContent = tag;
      const code = document.createElement("code");
      code.className = "media-cmd";
      code.textContent = cmd;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn ghost media-cmd-copy";
      btn.textContent = "复制";
      btn.onclick = () => mediaCopy(cmd, btn);
      row.append(t, code, btn);
      lines.appendChild(row);
    };
    // 顺序 = 用户的实际动作顺序：装 → 登录 → 自查
    add("装一次", lg.install_cmd);
    add("登录", lg.login_cmd);
    add("自查", lg.status_cmd);
  }
  const note = mediaEl(kind, "login-note");
  if (note) {
    note.textContent = [
      lg.note || "",
      "命令不在这里执行（登录是交互式的，代跑会挂超时，还可能清掉你原有的登录态）。"
        + "跑完回对话说一句「检测登录态」，我读真状态并把可用模型列给你。",
    ].filter(Boolean).join(" ");
  }
}

// opts.fill: 是否把端点/模型写进输入框（面板打开时只回显，不覆盖已保存值）
// opts.mem:  是否回填该站点的 key 记忆（只在用户主动切换站点时）
function mediaApplySite(kind, id, opts) {
  const o = opts || {};
  const sel = mediaEl(kind, "site");
  if (sel && typeof id === "string") sel.value = id;
  const link = mediaEl(kind, "key-url");
  const note = mediaEl(kind, "note");
  const keyEl = mediaEl(kind, "key");
  const keyField = keyEl && keyEl.closest ? keyEl.closest(".field") : null;
  const modelEl = mediaEl(kind, "model");
  const p = mediaPreset(id, kind);
  if (!p) {
    mediaRenderSiteIcon(kind, null);
    if (link) link.hidden = true;
    if (note) note.textContent = "";
    if (keyField) keyField.hidden = false;
    if (modelEl) modelEl.placeholder = kind === "image" ? "Kwai-Kolors/Kolors" : "视频模型名";
    mediaRenderLogin(kind, null);
    return;
  }
  if (o.fill) {
    if (p.id === "custom") { // 自定义 = 清空，让用户从「选站点」退回手填
      for (const f of ["base", "model", "key", "submit", "query", "extra"]) {
        const el = mediaEl(kind, f);
        if (el) el.value = "";
      }
    } else {
      if (p.base_url) mediaEl(kind, "base").value = p.base_url;
      if (kind === "video") {
        if (p.submit_url) mediaEl(kind, "submit").value = p.submit_url;
        if (p.query_url) mediaEl(kind, "query").value = p.query_url;
        const extraEl = mediaEl(kind, "extra");
        if (extraEl) extraEl.value = p.extra && typeof p.extra === "object" ? JSON.stringify(p.extra) : "";
      }
      const models = Array.isArray(p.models) ? p.models : [];
      if (models.length) mediaEl(kind, "model").value = models[0].name || "";
    }
  }
  if (link) {
    if (p.key_url) { link.href = p.key_url; link.hidden = false; } else { link.hidden = true; }
  }
  // 站点行右侧的品牌图标：<option> 里塞不了 SVG（浏览器只渲染文本），
  // 所以图标单独占一格，由这里随选中站点同步。图标与供应商宫格同源。
  mediaRenderSiteIcon(kind, p);
  // api_key 行：登录式来源（requires_key:false）没它，隐藏掉
  if (keyField) keyField.hidden = p.requires_key === false;
  // model 输入框：CLI 来源的模型名由账号决定（面板无从枚举），留空 = 自动选
  const models = Array.isArray(p.models) ? p.models : [];
  if (modelEl) {
    if (p.login && !models.length) modelEl.placeholder = "可留空 = 自动选当前账号可用的第一个模型";
    else if (!p.login) modelEl.placeholder = kind === "image" ? "Kwai-Kolors/Kolors" : "视频模型名";
  }
  mediaRenderLogin(kind, p);
  if (note) {
    const parts = [];
    if (p.free_note) parts.push(p.free_note);
    if (models.length) {
      parts.push("可用模型：" + models.map((m) => m.name + (m.free ? "（免费）" : "")).join("、"));
    }
    if (p.login) {
      parts.push("登录式来源：不需要 api_key");
      parts.push("base_url 只是占位（cli-only.invalid 永不解析），真正执行走本机 CLI");
    } else if (!p.requires_key) parts.push("该站点不需要 key");
    note.textContent = parts.join(" · ");
  }
  if (o.mem) {
    const mem = localStorage.getItem(mediaKeyMemId(kind, id)) || "";
    if (keyEl && /^[\x21-\x7e]+$/.test(mem)) {
      keyEl.value = mem;
      keyEl.placeholder = "已记忆该站点 key（尾号 " + mem.slice(-4) + "，可覆盖）";
    }
  }
}

// 站点行右侧的图标预览位。查不到图形就清空——空位不留灰框。
function mediaRenderSiteIcon(kind, p) {
  const el = mediaEl(kind, "site-ico");
  if (!el) return;
  const key = p && typeof window.RSI_ICON_KEY === "function" ? window.RSI_ICON_KEY(p.id) : "";
  const svg = key && typeof window.RSI_ICON_SVG === "function" ? window.RSI_ICON_SVG(key, "vico msite-i") : "";
  el.innerHTML = svg;
  el.title = p && p.name ? p.name : "";
}

async function initMediaSiteSelectors() {
  if (!mediaPresetsData) {
    try {
      const r = await fetch("vendor/media-presets.json", { cache: "no-store" });
      if (r.ok) {
        const v = await r.json();
        if (v && Array.isArray(v.presets)) mediaPresetsData = v;
      }
    } catch (e) { /* 静态 JSON 缺失就退回手填，不影响保存 */ }
  }
  if (!mediaPresetsData) {
    for (const k of ["image", "video"]) {
      const s = mediaEl(k, "site");
      if (s) s.hidden = true;
    }
    return;
  }
  for (const kind of ["image", "video"]) {
    const sel = mediaEl(kind, "site");
    if (!sel) continue;
    mediaBuildLoginRow(kind);
    if (!sel.options.length) {
      const o0 = document.createElement("option");
      o0.value = "";
      o0.textContent = "（自定义 / 保持当前）";
      sel.appendChild(o0);
      for (const id of (mediaPresetsData.media || {})[kind] || []) {
        const p = mediaPreset(id, kind);
        if (!p) continue;
        const o = document.createElement("option");
        o.value = id;
        o.textContent = p.name;
        sel.appendChild(o);
      }
      sel.onchange = () => mediaApplySite(kind, sel.value, { fill: true, mem: true });
    }
    const cur = mediaCurSite(kind);
    sel.value = cur;
    if (cur) mediaApplySite(kind, cur); // 只回显外链/说明，不动输入框
    else mediaApplySite(kind, "");
  }
  // 端点被手改后，站点下拉跟着回到「自定义」
  for (const kind of ["image", "video"]) {
    const el = mediaEl(kind, "base");
    if (el && !el.dataset.siteHooked) {
      el.dataset.siteHooked = "1";
      el.addEventListener("input", () => {
        const sel = mediaEl(kind, "site");
        if (sel) sel.value = mediaCurSite(kind);
      });
    }
  }
  // 保存成功后记住该站点的 key（config.json 只留当前生效那一个，记忆在浏览器）
  for (const kind of ["image", "video"]) {
    const btn = mediaEl(kind, "save");
    const sel = mediaEl(kind, "site");
    if (btn && sel && !btn.dataset.siteHooked) {
      btn.dataset.siteHooked = "1";
      btn.addEventListener("click", () => {
        const keyEl = mediaEl(kind, "key");
        const id = sel.value;
        const k = keyEl ? keyEl.value.trim() : "";
        if (k && id) localStorage.setItem(mediaKeyMemId(kind, id), k);
      });
    }
  }
}

window.initMediaSiteSelectors = initMediaSiteSelectors;