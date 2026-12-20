// ── S 轮调度台：左栏「在办」列表（只读视图）─────────────────────────────────
// 数据唯一来源：GET /api/dispatch → `agents.call` 的 `inflight` op。
// 登记表在**宿主进程内存**里（host/src/dispatch.rs），前端只读，不写任何状态。
//
// 为什么左栏首位要从「会话树」换成「在办」：调度 agent 派活之后，用户唯一想知道的
// 是「派给谁 / 哪个工作区 / 跑到第几分钟 / 完没完」。会话树回答的是「有哪些会话」，
// 那是另一个问题。会话树仍在（#session-tree），本区块放在它前面。
//
// 状态口径与 host/src/dispatch.rs::Status 逐字一致（pending/running/done/failed/timeout）。
// **不要**在这里新造「验收中 / 阻塞」这类词：后端没有这两个状态，前端造出来就是
// 一个永远不亮的灯。「需要用户拍板」「验收中」这类信息是回执正文的一部分
// （dispatch_receipt 事件 + 唤醒轮次里的答复摘要），由调度 agent 用自然语言说，
// 不是左栏的一个枚举值。
//
// 与 #board-sections 的关系：看板每 20 秒整段重建 innerHTML，所以本区块必须是
// 它的**兄弟**节点，不能嵌进去（与会话树同一条教训）。
"use strict";

const DLIST_TICK_MS = 5000;      // 在办是秒级状态：20 秒太慢（派完 15 秒还看不到卡片＝功能像坏的）
const DLIST_LIMIT = 30;          // 一次最多显示多少条（后端缺省 50，左栏放不下）
const DLIST_KEEP_DONE_MS = 900000; // 已结束的条目在左栏留 15 分钟，之后只留在 trace 里
const DLIST_OPEN_KEY = "ra.dlopen";
// P7：在办默认并进任务卡；老路径（#dispatch-list 完整列表）保留，一键切回。
const DLIST_MERGE_KEY = "ra.dispatch.merge";

let dlistItems = [];             // 最近一次 /api/dispatch 的 items
let dlistMerge = true;
try { dlistMerge = localStorage.getItem(DLIST_MERGE_KEY) !== "0"; } catch { dlistMerge = true; }
function setDlistMerge(v) {
  dlistMerge = !!v;
  try { localStorage.setItem(DLIST_MERGE_KEY, dlistMerge ? "1" : "0"); } catch { /* 隐私模式：忽略 */ }
}
let dlistSeq = 0;                // 请求时序令牌：慢响应作废，不覆盖新结果
let dlistBad = "";               // 最近一次拉取的错误（非空写进空态）
let dlistGone = false;           // 端点不存在（旧宿主）：静默隐藏，不再每 5 秒打一次 404

let dlistOpen = true;            // 默认展开：在办是主视图，折起来等于没做
try { dlistOpen = localStorage.getItem(DLIST_OPEN_KEY) !== "0"; } catch { dlistOpen = true; }
function setDlistOpen(v) {
  dlistOpen = !!v;
  try { localStorage.setItem(DLIST_OPEN_KEY, dlistOpen ? "1" : "0"); } catch { /* 隐私模式：忽略 */ }
}

// 状态 → 文案 + 配色类。类名只影响颜色（style.css 里 .dstate-*），
// 文案是给人看的，两者分开：改措辞不该动样式。
const DLIST_STATE = {
  pending: { text: "投递中", cls: "dstate-pending" },
  // T-32：后端 queue_state=queued 时按这个上文案（status 仍是 pending）。
  queued: { text: "排队中", cls: "dstate-pending" },
  running: { text: "进行中", cls: "dstate-running" },
  done: { text: "已完成", cls: "dstate-done" },
  failed: { text: "失败", cls: "dstate-failed" },
  timeout: { text: "超时", cls: "dstate-timeout" },
};

function dstateOf(s) {
  return DLIST_STATE[s] || { text: String(s || "?"), cls: "dstate-unknown" };
}

// 未收尾 = 还在办。与后端 Status::is_open 同口径（只认这两个）。
function disOpen(it) {
  return it && (it.status === "pending" || it.status === "running");
}

// 人读的用时：<1 分钟给秒，其余给「N 分」/「N 小时 M 分」。
// 用 created_ms 算而不是 elapsed_ms：在办条目的 elapsed_ms 只在拉取那一刻快照，
// 5 秒轮询之间会停住不动，看起来像卡住了。created_ms 是绝对时间戳，随时可重算。
function dlistElapsed(it) {
  const created = Number(it && it.created_ms) || 0;
  let ms = Number(it && it.elapsed_ms) || 0;
  if (created && disOpen(it)) ms = Math.max(0, Date.now() - created);
  const sec = Math.floor(ms / 1000);
  if (sec < 60) return sec + " 秒";
  const min = Math.floor(sec / 60);
  if (min < 60) return min + " 分钟";
  return Math.floor(min / 60) + " 小时 " + (min % 60) + " 分";
}

// 工作区只显示最后一段（完整路径进 title），侧栏只有 264px。
function dlistWsLabel(ws) {
  const t = String(ws || "").replace(/[\\/]+$/, "");
  if (!t) return "未登记工作区";
  const parts = t.split(/[\\/]/);
  return parts[parts.length - 1] || t;
}

// 已结束且超过保留期的条目不再显示（后端仍留着供 inflight 查，左栏不铺）。
function dlistVisible(it) {
  if (disOpen(it)) return true;
  const created = Number(it && it.created_ms) || 0;
  const elapsed = Number(it && it.elapsed_ms) || 0;
  if (!created) return true;
  return Date.now() - (created + elapsed) < DLIST_KEEP_DONE_MS;
}

// 单条在办：状态徽标 + 目标 agent + 工作区 + 用时；点击回到发起方会话（回执在那）。
function dlistRow(it) {
  // T-32：后端 queue_state=queued 时优先按「排队中」文案（status 仍是 pending）。
  const qs = (it && it.queue_state === "queued") ? "queued" : (it && it.status);
  const st = dstateOf(qs);
  const row = document.createElement("div");
  const origin = (it && it.origin) || {};
  const mine = origin.session && origin.session === session;
  row.className = "dlist-row " + st.cls + (mine ? " mine" : "") + (disOpen(it) ? " open" : " shut");
  const ws = (it && it.workspace) || "";
  row.title = [
    (it && it.delivery_id) || "",
    "目标：" + ((it && it.agent) || "?") + "（会话 " + ((it && it.session_id) || "?") + "）",
    "工作区：" + (ws || "?"),
    "状态：" + (it && it.status) + "｜用时 " + dlistElapsed(it),
    origin.session ? "发起会话：" + origin.session : "发起会话：未登记",
  ].join("\n");

  const head = document.createElement("div");
  head.className = "dlist-head";
  const pos = Number(it && it.position) || 0;
  const posChip = qs === "queued"
    ? `<span class="dlist-pos">排队${pos > 0 ? " #" + pos : ""}</span>`
    : "";
  head.innerHTML =
    `<span class="dlist-state">${esc(st.text)}</span>` +
    posChip +
    `<span class="dlist-agent">${esc((it && it.agent) || "?")}</span>` +
    `<span class="dlist-time">${esc(dlistElapsed(it))}</span>`;
  row.appendChild(head);

  const sub = document.createElement("div");
  sub.className = "dlist-sub";
  const wsName = dlistWsLabel(ws);
  const waitTxt = dlistWaitText(it);
  sub.innerHTML = `<span class="dlist-ws">${esc(wsName)}</span>` +
    (waitTxt ? `<span class="dlist-wait">${esc(waitTxt)}</span>` : "");
  const err = it && it.error;
  if (err && !disOpen(it)) {
    const code = (err && err.code) || "";
    const msg = (err && err.message) || "";
    const tail = document.createElement("span");
    tail.className = "dlist-err";
    tail.textContent = code ? code : "错误";
    tail.title = code ? code + " " + msg : msg;
    sub.appendChild(tail);
  }
  row.appendChild(sub);

  // P7：有 task_id 即优先开任务卡（弹窗主入口）；失败或没 id 时回落原路径——
  // 回到发起方会话，回执（dispatch_receipt）与调度 agent 的汇总都在那条会话里。
  // 条目来自本宿主登记表，origin.session 必然是本机会话 id，直接 switchSession 即可。
  const tid = it && it.task_id ? String(it.task_id) : "";
  if (origin.session || tid) {
    row.classList.add("jump");
    row.onclick = async () => {
      if (tid && typeof window.openTaskCardById === "function") {
        try {
          if (await window.openTaskCardById(tid)) return;
        } catch { /* 回落：任务卡打不开就回会话，不让用户点了个空 */ }
      }
      try {
        if (origin.session && origin.session !== session) switchSession(origin.session);
      } catch (e) {
        setStatus("打开发起会话失败: " + (e && e.message ? e.message : e));
      }
    };
  }
  return row;
}

function renderDispatchList() {
  const box = $("dispatch-list");
  if (!box) return;
  try {
    box.textContent = "";
    const rows = (dlistItems || []).filter(dlistVisible);
    const nOpen = rows.filter(disOpen).length;

    const head = document.createElement("div");
    head.className = "dlist-title" + (dlistOpen ? "" : " shut");
    head.title = dlistOpen ? "收起在办" : "展开在办";
    head.innerHTML =
      `<span class="dlist-ico">${ICO.repeat}</span><span class="dlist-t">在办</span>` +
      `<span class="dlist-count">${nOpen ? nOpen : ""}</span>` +
      `<span class="dlist-chev"></span>` +
      // P7：老路径保留，开关只是切回；默认「并入任务卡」。
      `<button type="button" class="dlist-mode" title="${dlistMerge ? "切回原列表" : "并入任务卡"}">${dlistMerge ? "列表" : "并卡"}</button>`;
    head.onclick = () => { setDlistOpen(!dlistOpen); renderDispatchList(); };
    const modeBtn = head.querySelector(".dlist-mode");
    modeBtn.onclick = (e) => {
      e.stopPropagation();
      setDlistMerge(!dlistMerge);
      renderDispatchList();
      try { if (typeof window.refreshBoardWindow === "function") window.refreshBoardWindow(); } catch (_) {}
    };
    box.appendChild(head);

    if (!dlistOpen) return;      // 折叠 = 只留标题行（在办数为 0 时标题行也只有一行）

    // P7：合并态只留一行摘要，详情在任务卡里；老列表代码原样保留在下面，
    // 点标题上的「列表」即可切回（ra.dispatch.merge=0）。
    if (dlistMerge) {
      const em = document.createElement("div");
      em.className = "dlist-empty";
      em.textContent = dlistBad
        ? "在办列表暂不可用（" + dlistBad + "）"
        : (nOpen ? nOpen + " 件在办已并入任务卡，点开看板查看" : "暂无在办：派活后会并入任务卡");
      if (!dlistBad) {
        em.classList.add("jump");
        em.onclick = () => {
          try { if (typeof window.openBoardWin === "function") window.openBoardWin(); } catch (_) {}
        };
      }
      box.appendChild(em);
      return;
    }

    if (!rows.length) {
      const em = document.createElement("div");
      em.className = "dlist-empty";
      em.textContent = dlistBad
        ? "在办列表暂不可用（" + dlistBad + "）"
        : "暂无在办：派活后这里会按工作区列出来";
      box.appendChild(em);
      return;
    }
    for (const it of rows) box.appendChild(dlistRow(it));
  } catch (e) {
    // 只读视图：渲染失败不能打断对话主流程
    try { setStatus("在办列表渲染失败: " + (e && e.message ? e.message : e)); } catch (_) {}
  }
}

async function refreshDispatchList() {
  const box = $("dispatch-list");
  if (!box || dlistGone) return;
  const seq = ++dlistSeq;
  let items = [];
  let bad = "";
  try {
    // 不带 session 过滤：这是「本实例全部在办」，跨会话也能看见（调度 agent 的
    // 派活可能来自任意会话）。行内用 .mine 标出「发起方就是当前会话」。
    const v = await api("GET", "/api/dispatch?limit=" + DLIST_LIMIT);
    items = Array.isArray(v.items) ? v.items : [];
  } catch (e) {
    // 旧宿主没有这个端点：整块静默消失，不要每 5 秒弹一次「失败」
    if (e && (e.status === 404 || e.status === 405)) {
      dlistGone = true;
      box.hidden = true;
      return;
    }
    bad = e && e.message ? String(e.message) : "请求失败";
  }
  if (seq !== dlistSeq) return;  // 已有更新的请求，本次结果作废
  dlistItems = items;
  dlistBad = bad;
  renderDispatchList();
  try { if (typeof window.renderMacroHints === "function") window.renderMacroHints(); } catch (_) {}
  // P7h: 合并态任务卡里的在办段跟着 5 秒轮询走；弹窗未开时是 no-op。
  try { if (typeof window.refreshBoardWindow === "function") window.refreshBoardWindow(); } catch (_) {}
}

function dlistTick() {
  if (document.visibilityState && document.visibilityState !== "visible") return;
  refreshDispatchList();
}

// 切换车道后重画（.mine 高亮跟着当前 session 走；不等 5 秒的定时刷新）。
(function dlistWrapSwitch() {
  const prev = switchSession;
  if (typeof prev !== "function") return;
  switchSession = function (sid) {
    const r = prev(sid);
    try { renderDispatchList(); } catch (_) {}
    return r;
  };
})();

(function initDispatchList() {
  refreshDispatchList();
  setInterval(dlistTick, DLIST_TICK_MS);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refreshDispatchList();
  });
})();

// P7：给任务卡供数（只读，不写宿主状态）与状态文案；跨文件调用一律容错。
window.dispatchItemsForMacro = function () { return dlistItems.map((it) => ({
  status: it.status, task_id: it.task_id, agent: it.agent,
})); };
window.dispatchItemsForTask = function (tid) {
  if (!tid) return [];
  return (dlistItems || []).filter((it) => it && it.task_id === tid && dlistVisible(it));
};
window.dispatchStateText = function (s) { return dstateOf(s).text; };
// T-32：排队等待时长（enqueued_ms 起算；排队中实时重算）。
function dlistWaitText(it) {
  if (!it || it.queue_state !== "queued") return "";
  const enq = Number(it.enqueued_ms) || 0;
  let ms = Number(it.wait_ms) || 0;
  if (enq) ms = Math.max(0, Date.now() - enq);
  const sec = Math.floor(ms / 1000);
  if (sec < 60) return "已等 " + sec + " 秒";
  return "已等 " + Math.floor(sec / 60) + " 分钟";
}
// T-32：按 delivery_id 停一单（协作式中断）。返回后端响应；失败抛错由调用方展示。
window.stopDelivery = async function (deliveryId, actor) {
  if (!deliveryId) return { ok: false, error: { message: "缺 delivery_id" } };
  const v = await api("POST", "/api/dispatch/stop", {
    delivery_id: deliveryId,
    actor: actor || "user",
  });
  try { await refreshDispatchList(); } catch (_) {}
  return v;
};
