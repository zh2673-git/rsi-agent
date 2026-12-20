// ── 统一任务视图 v2：主对话顶部宏观提示（只读，不进 trace / 不进对话气泡）──────
// 用户原话：调度台会话「最多有一些提示，比如目前一共 XX 个任务，其中 XX 任务
// 目前进展到第 X 步，调度 agent 和任务 agent 正在沟通」。
// 数据源只用前端已有两处：boardData（GET /api/board）与 window.dispatchInfoForMacro
// （app-dispatch.js 暴露的 /api/dispatch items）。resetSessionFeed 会清空 #feed，
// 所以提示条挂在 #stream 内、#feed 之外，会话切换不会丢。
(function () {
  "use strict";
  function macroEl() {
    let box = document.getElementById("macro-hints");
    if (!box) {
      const stream = document.getElementById("stream");
      const feed = document.getElementById("feed");
      if (!stream || !feed) return null;
      box = document.createElement("div");
      box.id = "macro-hints";
      stream.insertBefore(box, feed);
    }
    return box;
  }

  function dispatchMacro() {
    try {
      if (typeof window.dispatchItemsForMacro === "function") {
        return window.dispatchItemsForMacro() || [];
      }
    } catch { /* 旧宿主：静默降级，不影响看板 */ }
    return [];
  }

  function renderMacroHints() {
    const box = macroEl();
    if (!box) return;
    const tasks = (window.boardDataForMacro && window.boardDataForMacro()) || [];
    const total = tasks.length;
    const open = tasks.filter((t) => t.status === "planning" || t.status === "doing" || t.status === "verifying");
    const dis = dispatchMacro();
    const live = dis.filter((it) => it.status === "pending" || it.status === "running");

    const bits = [];
    bits.push(`<b>当前共 ${total} 个任务</b>`);
    if (open.length) {
      const t = open.find((x) => x.status === "doing") || open[0];
      const d = Number(t.progress?.done ?? 0), n = Number(t.progress?.total ?? 0);
      bits.push(`<span class="mh-tid">${esc(t.id)}</span> 进展到第 ${d}/${n} 步`);
    } else if (total) {
      bits.push(`<span class="mh-empty">全部任务已落地</span>`);
    }
    if (live.length) {
      bits.push(`<span class="mh-live">调度台与任务 agent 正在沟通（${live.length} 路）</span>`);
    } else {
      bits.push(`<span class="mh-empty">暂无在办派活</span>`);
    }
    box.innerHTML = bits.join(`<span class="mh-sep">·</span>`);
  }

  window.renderMacroHints = renderMacroHints;
  // 首次渲染：等看板与在办的首轮拉取落地；之后由 board/dispatch 侧主动调用。
  setTimeout(renderMacroHints, 0);
  setTimeout(renderMacroHints, 1200);
})();
