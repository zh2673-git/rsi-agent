/* M 轮：媒体站点预设（选站点即填端点，只差一个 key）
 *
 * 数据源：vendor/media-presets.json —— 由 skills/media-gen/tools/media_presets.py
 * 同源生成（.scratch/gen_media_presets_web.py），静态文件落在 vendor/ 下
 * （web-dist 的 vendor 白名单放行 .json），故不新增 Rust 路由、不重编译 host。
 *
 * 为什么不是「点平台自动登录」：实测所有可生图/生视频站点都要求 API key，
 * 没有站点提供扫码发 key；本机网关也没有 image 模型（18 账号 188 模型里
 * outputs 含 image 的为 0）。能兑现的是把「查文档找端点 → 猜模型名 → 找
 * key 页面 → 手填 5 个字段」压成「选站点 → 点申请 key → 粘贴 → 保存」。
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
  }, arm);
}

function mediaEl(kind, suffix) {
  return $(kind === "image" ? "media-img-" + suffix : "media-vid-" + suffix);
}

function mediaCurSite(kind) {
  if (!mediaPresetsData) return "";
  const base = (mediaEl(kind, "base").value || "").trim().replace(/\/+$/, "");
  if (!base) return "";
  for (const id of (mediaPresetsData.media || {})[kind] || []) {
    const arm = mediaPreset(id, kind);
    if (arm && (arm.base_url || "").replace(/\/+$/, "") === base) return id;
  }
  return "";
}

// opts.fill: 是否把端点/模型写进输入框（面板打开时只回显，不覆盖已保存值）
// opts.mem:  是否回填该站点的 key 记忆（只在用户主动切换站点时）
function mediaApplySite(kind, id, opts) {
  const o = opts || {};
  const sel = mediaEl(kind, "site");
  if (sel && typeof id === "string") sel.value = id;
  const link = mediaEl(kind, "key-url");
  const note = mediaEl(kind, "note");
  const p = mediaPreset(id, kind);
  if (!p) {
    if (link) link.hidden = true;
    if (note) note.textContent = "";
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
  if (note) {
    const parts = [];
    if (p.free_note) parts.push(p.free_note);
    const models = Array.isArray(p.models) ? p.models : [];
    if (models.length) {
      parts.push("可用模型：" + models.map((m) => m.name + (m.free ? "（免费）" : "")).join("、"));
    }
    if (!p.requires_key) parts.push("该站点不需要 key");
    note.textContent = parts.join(" · ");
  }
  if (o.mem) {
    const keyEl = mediaEl(kind, "key");
    const mem = localStorage.getItem(mediaKeyMemId(kind, id)) || "";
    if (keyEl && /^[\x21-\x7e]+$/.test(mem)) {
      keyEl.value = mem;
      keyEl.placeholder = "已记忆该站点 key（尾号 " + mem.slice(-4) + "，可覆盖）";
    }
  }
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
