/* Orca 扩展面板统一调度：只负责把左栏按钮分发到各模块暴露的 window.RSI_Open* 与维护待处理角标。
   整文件 IIFE 包裹，不声明任何全局词法绑定（防止多 classic script 间 TDZ 互相污染）。 */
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

  window.RSI_toast = window.RSI_toast || function (text, isErr) {
    let wrap = document.querySelector(".rsi-ext-toast-wrap");
    if (!wrap) {
      wrap = document.createElement("div");
      wrap.className = "rsi-ext-toast-wrap";
      document.body.appendChild(wrap);
    }
    const item = document.createElement("div");
    item.className = "rsi-ext-toast" + (isErr ? " err" : "");
    item.textContent = String(text ?? "");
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

  function bind() {
    document.querySelectorAll("[data-orchub]").forEach((btn) => {
      if (btn.dataset.orchubBound === "1") return;
      btn.dataset.orchubBound = "1";
      btn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        openFeature(btn.getAttribute("data-orchub"));
      });
    });
    // 原快捷入口「手机」改为打开新的局域网手机远控面板（IM 通道入口在新面板内保留）。
    const sbMobile = document.querySelector('#sbrail [data-sb="mobile"]');
    if (sbMobile && sbMobile.dataset.orchubMobileBound !== "1") {
      sbMobile.dataset.orchubMobileBound = "1";
      sbMobile.title = "手机远程控制：扫码局域网访问、远程发消息与审批（内含原 IM 通道入口）";
      sbMobile.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopImmediatePropagation();
        openFeature("mobile");
      }, true);
    }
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
})();
