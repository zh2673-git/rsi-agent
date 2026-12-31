/* 扩展 → 组件中心（GET /api/components + POST /api/components/<id>/install|uninstall|verify）。
   IIFE，只暴露 window.RSI_HubComponents，避免污染全局命名空间。
   与 hub-plugins.js 同构：orca-hub.js 在 cfg.custom === "components" 时调 renderComponents(mountEl)。 */
(() => {
  "use strict";

  function toast(text, isErr) {
    if (typeof window.RSI_toast === "function") window.RSI_toast(text, isErr);
  }

  async function apiJson(method, url) {
    const r = await fetch(url, { method: method, headers: { "content-type": "application/json" } });
    let v = null;
    try { v = await r.json(); } catch (_) { v = null; }
    if (!v || typeof v !== "object") return { ok: false, error: { code: "K" + r.status, message: "宿主返回了非 JSON 响应（HTTP " + r.status + "）" } };
    return v;
  }

  const stateLabel = {
    bundled: "已内置",
    installed: "已装",
    missing: "未装",
    installing: "安装中",
    failed: "安装失败",
    removing: "卸载中",
  };

  function esc(s) {
    return String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }

  function humanSize(n) {
    const b = Number(n) || 0;
    if (b <= 0) return "—";
    if (b < 1024) return b + " B";
    const kb = b / 1024;
    if (kb < 1024) return kb.toFixed(0) + " KB";
    const mb = kb / 1024;
    if (mb < 1024) return mb.toFixed(1) + " MB";
    return (mb / 1024).toFixed(2) + " GB";
  }

  // 错误文案：code 必给，kind / detail 有则补——用户照着 code 能查、照着 detail 能改。
  function errText(err) {
    if (!err) return "未知错误";
    const parts = [];
    parts.push("[" + (err.code || "K?") + "] " + (err.message || "操作失败"));
    if (err.kind) parts.push("原因=" + err.kind);
    if (err.field) parts.push("字段=" + err.field);
    if (err.detail) parts.push("细节：" + err.detail);
    return parts.join(" · ");
  }

  // 按 fix 字段给出的建议动作决定主按钮（后端 fix_hint 已判定，前端不再另立一套规则）。
  function canInstall(c) {
    if (c.bundled) return false;
    if (c.strategy === "bundled") return false;
    return c.state === "missing" || c.state === "failed";
  }
  function canUninstall(c) {
    return c.state === "installed" && c.uninstall_allowed === true;
  }

  function cardHtml(c) {
    const btns = [];
    if (canInstall(c)) btns.push('<button type="button" class="btn ghost" data-comp-act="install" data-comp-id="' + esc(c.id) + '">安装</button>');
    if (c.state === "installed" || c.state === "bundled") btns.push('<button type="button" class="btn ghost" data-comp-act="verify" data-comp-id="' + esc(c.id) + '">校验</button>');
    if (canUninstall(c)) btns.push('<button type="button" class="btn ghost" data-comp-act="uninstall" data-comp-id="' + esc(c.id) + '">卸载</button>');
    if (c.state === "failed" || c.state === "missing") btns.push('<button type="button" class="btn ghost" data-comp-act="verify" data-comp-id="' + esc(c.id) + '">重新检测</button>');
    const dep = Array.isArray(c.dependents) && c.dependents.length ? ' <span class="mp-empty">被依赖：' + esc(c.dependents.join("、")) + "</span>" : "";
    return (
      '<div class="mp-card" data-comp-row="' + esc(c.id) + '">' +
        '<div class="mp-card-head">' +
          "<b>" + esc(c.name || c.id) + "</b>" +
          ' <span class="mp-badge" data-comp-state="' + esc(c.state) + '">' + esc(stateLabel[c.state] || c.state) + "</span>" +
          (c.required ? ' <span class="mp-empty">必需</span>' : "") +
          (c.version ? ' <span class="mp-empty">v' + esc(c.version) + "</span>" : "") +
          ' <span class="mp-empty">' + esc(humanSize(c.size_bytes)) + "</span>" +
          dep +
        "</div>" +
        '<div class="mp-empty">' + esc(c.id) + (c.kind ? " · " + esc(c.kind) : "") + (c.fix ? " · 建议：" + esc(c.fix) : "") + "</div>" +
        '<div class="mp-gw-hint">' + esc(c.path || "（尚未落盘）") + "</div>" +
        '<div class="row">' + btns.join("") + "</div>" +
        '<div class="mp-flash" data-comp-flash="' + esc(c.id) + '"></div>' +
      "</div>"
    );
  }

  function renderPluginsInto(root, view) {
    const list = Array.isArray(view.components) ? view.components : [];
    const mount = root.querySelector("[data-comp-list]");
    const head = root.querySelector("[data-comp-meta]");
    if (head) {
      head.textContent = `${list.length} 个组件 · 平台 ${view.platform || "?"} · 落地目录 ${view.components_dir || "?"}`;
    }
    if (!mount) return;
    if (!list.length) {
      mount.innerHTML = '<div class="mp-empty">注册表为空（runtime/components.json 未加载）。</div>';
      return;
    }
    mount.innerHTML = list.map(cardHtml).join("");
  }

  function setFlash(root, id, msg, bad) {
    const el = root.querySelector('[data-comp-flash="' + id + '"]');
    if (!el) return;
    el.className = "mp-flash" + (bad ? " err" : "");
    el.textContent = msg || "";
  }

  async function load(root) {
    const err = root.querySelector("[data-comp-err]");
    if (err) err.textContent = "";
    try {
      const v = await apiJson("GET", "/api/components");
      if (!v.ok) {
        if (err) err.textContent = errText(v.error);
        return;
      }
      renderPluginsInto(root, v);
    } catch (e) {
      if (err) err.textContent = "读取组件列表失败：" + (e && e.message ? e.message : e);
    }
  }

  async function act(root, id, kind) {
    setFlash(root, id, kind === "install" ? "安装中…（下载 + 解包，可能需要几十秒）" : kind === "uninstall" ? "卸载中…" : "检测中…");
    const v = await apiJson("POST", "/api/components/" + encodeURIComponent(id) + "/" + kind);
    if (!v.ok) {
      setFlash(root, id, errText(v.error), true);
      toast(errText(v.error), true);
      return;
    }
    const c = v.component || {};
    const done = kind === "install"
      ? (v.already ? `已装（无需重复安装）：${c.name || id}` : `已装：${c.name || id}` + (v.landed ? ` → ${v.landed}` : ""))
      : kind === "uninstall"
        ? `已卸载：${c.name || id}`
        : `检测完成：${c.name || id} = ${stateLabel[c.state] || c.state}`;
    setFlash(root, id, done);
    toast(done);
    // 列表里的 state/size 要一起刷新（重探是纯只读，直接再取一次全表最省事）。
    await load(root);
    setFlash(root, id, done);
  }

  function renderComponents(mount) {
    const root = document.createElement("div");
    root.className = "mp-pane sk-pane";
    root.innerHTML =
      '<div class="mp-topbar">' +
        '<div class="mp-gw-info">' +
          '<div class="mp-gw-row"><span class="mp-empty" data-comp-meta>正在检查本地组件…</span></div>' +
          '<div class="mp-gw-hint">组件落地在用户目录（不占安装包体积），装卸只动该目录；内置运行时（Python/Node 等）是安装树硬依赖，只能校验不能卸。安装需要联网，代理走「设置 → 网络」。</div>' +
        "</div>" +
        '<div class="row"><button type="button" class="btn ghost" data-comp-refresh>重新检测</button></div>' +
      "</div>" +
      '<div class="mp-flash err" data-comp-err></div>' +
      '<div data-comp-list></div>';
    mount.appendChild(root);

    root.addEventListener("click", (e) => {
      const b = e.target && e.target.closest ? e.target.closest("[data-comp-act]") : null;
      if (b) {
        const id = b.getAttribute("data-comp-id");
        const kind = b.getAttribute("data-comp-act");
        b.disabled = true;
        act(root, id, kind).catch((err) => setFlash(root, id, String(err && err.message ? err.message : err), true)).finally(() => {
          b.disabled = false;
        });
        return;
      }
      const rf = e.target && e.target.closest ? e.target.closest("[data-comp-refresh]") : null;
      if (rf) {
        rf.disabled = true;
        load(root).finally(() => { rf.disabled = false; });
      }
    });

    load(root);
    return null;
  }

  window.RSI_HubComponents = { renderComponents: renderComponents };
})();
