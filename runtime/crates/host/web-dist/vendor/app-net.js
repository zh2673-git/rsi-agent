// 「设置 → 网络」小区（net 段）：代理模式 / 代理地址 / npm 镜像 / 超时 / 测试连接。
//
// 独立模块（不改 app-settings.js 任何既有函数）：
//   - 页面节点由 index.html 的 <div id="sec-net"> 承载（追加在 #tab-llm 末尾）；
//   - 回显读 GET /api/config 的 config.net（net_config_view 已把缺省补齐成 auto）；
//   - 保存走 PUT /api/config {net:{...}}（只落盘 —— net 由 net.rs 在 spawn 联网子进程时现读，
//     故改后需重启 host 生效）。
(function () {
  const $ = (id) => document.getElementById(id);
  const flash = (el, msg, bad) => {
    if (!el) return;
    el.textContent = msg || "";
    el.style.color = bad ? "var(--bad, #d9544d)" : "";
    if (msg) setTimeout(() => { if (el.textContent === msg) el.textContent = ""; }, 6000);
  };

  function wireCollapse() {
    const head = $("net-head");
    const body = $("sec-net");
    if (!head || !body) return;
    head.onclick = () => {
      body.hidden = !body.hidden;
      const chev = head.querySelector(".chev");
      if (chev) chev.textContent = "";
      head.classList.toggle("closed", body.hidden);
    };
  }

  function fill(net) {
    if (!net) return;
    const mode = net.proxy_mode || "auto";
    const sel = $("net-proxy-mode");
    if (sel) sel.value = mode;
    const url = $("net-proxy-url");
    if (url) {
      url.value = mode === "manual" ? (net.proxy || "") : "";
      url.disabled = mode !== "manual";
    }
    if ($("net-no-proxy")) $("net-no-proxy").value = net.no_proxy || "";
    if ($("net-registry")) $("net-registry").value = net.npm_registry || "";
    if ($("net-timeout")) $("net-timeout").value = net.timeout_secs ?? 120;
    const st = $("net-status");
    if (st) {
      st.textContent = net.env_proxy_active
        ? "当前生效：代理已下发（HTTPS_PROXY 走 config 的 net 段或环境变量）"
        : "当前生效：未下发代理（auto 且环境里没有 HTTP(S)_PROXY = 与之前行为一致）";
    }
  }

  async function loadConfig() {
    try {
      const r = await fetch("/api/config");
      const v = await r.json();
      const net = (v.config && v.config.net) || (window.__cfgCache && window.__cfgCache.net) || null;
      fill(net);
    } catch (_e) {
      /* 回显失败不阻塞保存 */
    }
  }

  async function save() {
    const fl = $("net-flash");
    const mode = ($("net-proxy-mode") || {}).value || "auto";
    const url = (($("net-proxy-url") || {}).value || "").trim();
    const proxy = mode === "manual" ? url : mode;
    if (mode === "manual" && !/^(https?|socks5):\/\//.test(proxy)) {
      flash(fl, "手填代理需以 http:// 或 socks:// 开头", true);
      return;
    }
    const payload = {
      net: {
        proxy: proxy,
        no_proxy: (($("net-no-proxy") || {}).value || "").trim(),
        npm_registry: (($("net-registry") || {}).value || "").trim(),
        timeout_secs: Number((($("net-timeout") || {}).value || "0").trim()) || null,
      },
    };
    flash(fl, "保存中…");
    try {
      const r = await fetch("/api/config", {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(payload),
      });
      const v = await r.json().catch(() => ({}));
      if (v.ok) {
        flash(fl, "已保存（重启 host 生效）");
        await loadConfig();
      } else {
        const msg = (v.error && v.error.message) || "保存失败";
        flash(fl, msg, true);
      }
    } catch (e) {
      flash(fl, "保存失败：" + e, true);
    }
  }

  // 测试连接：对 npm 镜像发一个 no-cors HEAD（浏览器侧可达性；host 子进程的实际出口由
  // net.proxy 决定，二者可能不同——所以结果只作「这台机器能不能到该源」的参考）。
  async function testConn() {
    const fl = $("net-conn-flash");
    const reg = (($("net-registry") || {}).value || "").trim() || "https://registry.npmjs.org";
    if (!/^https?:\/\//.test(reg)) {
      flash(fl, "镜像地址需以 http:// 或 https:// 开头", true);
      return;
    }
    flash(fl, "测试中…");
    const ctl = typeof AbortController !== "undefined" ? new AbortController() : null;
    const timer = ctl ? setTimeout(() => ctl.abort(), 8000) : null;
    const t0 = Date.now();
    try {
      await fetch(reg, { method: "HEAD", mode: "no-cors", cache: "no-store", signal: ctl ? ctl.signal : undefined });
      flash(fl, `可达（${Date.now() - t0}ms）`);
    } catch (e) {
      flash(fl, "不可达：" + (e && e.message ? e.message : e), true);
    } finally {
      if (timer) clearTimeout(timer);
    }
  }

  function init() {
    if (!$("sec-net")) return;
    wireCollapse();
    const sel = $("net-proxy-mode");
    if (sel) {
      sel.onchange = () => {
        const url = $("net-proxy-url");
        if (url) {
          url.disabled = sel.value !== "manual";
          if (sel.value !== "manual") url.value = "";
        }
      };
    }
    if ($("net-save")) $("net-save").onclick = save;
    if ($("net-test")) $("net-test").onclick = testConn;
    loadConfig();
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
