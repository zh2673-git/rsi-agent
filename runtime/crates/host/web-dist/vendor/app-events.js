"use strict";
// ── 事件渲染 ──
const pending = new Map();
// ── 0.3.1：派活实时卡（dispatch_live）────────────────────────────────────────
// 可见性归 UI：直接读 /api/dispatch/activity（宿主读任务会话 trace + 心跳），不经过
// 主窗 LLM、不往主窗上下文里塞任何 worker 输出。卡片默认折叠，展开看最近动作。
const liveDispatches = new Map(); // delivery_id -> entry
let livePollTimer = null;
const LIVE_POLL_MS = 2500;
function liveFmtAgo(ts) {
  const n = Number(ts) || 0;
  if (!n) return "";
  const sec = Math.max(0, Math.floor((Date.now() - n) / 1000));
  if (sec < 60) return sec + " 秒前";
  const m = Math.floor(sec / 60);
  return m < 60 ? m + " 分钟前" : Math.floor(m / 60) + " 小时 " + (m % 60) + " 分前";
}
function liveStatusText(st) {
  return ({ pending: "投递中", queued: "排队中", running: "进行中", done: "已完成", failed: "失败", timeout: "超时" })[st] || st || "?";
}
function liveSummaryLine(data) {
  const a = (data && data.activity) || {};
  const parts = [];
  if (a.round) parts.push("第 " + Number(a.round) + " 轮");
  if (a.tool_calls) parts.push("工具 " + Number(a.tool_calls) + " 次");
  if (a.last_tool && a.last_tool.name) parts.push("最近 " + a.last_tool.name);
  if (a.last_event_ts) parts.push(liveFmtAgo(a.last_event_ts));
  return parts.join(" · ");
}
function renderLiveActivity(entry, data) {
  const card = entry.card;
  const st = String(data.status || "");
  const openSt = (st === "pending" || st === "running" || st === "unknown");
  const a = data.activity || {};
  entry.lastData = data;
  entry.status = st;
  entry.terminal = !openSt;
  const title = card.querySelector(".dl-title");
  const meta = card.querySelector(".dl-meta");
  const dot = card.querySelector(".statedot");
  const taskTxt = data.task_id || card.dataset.task || "";
  const sidTxt = data.session_id || card.dataset.session || "";
  if (title) title.textContent = openSt ? "任务进行中" : "任务已结束";
  if (meta) {
    const sum = liveSummaryLine(data);
    meta.textContent = [taskTxt, sidTxt, sum, data.stale ? "长时间无新进展" : ""].filter(Boolean).join(" · ");
  }
  if (dot) dot.className = "statedot " + (data.stale ? "warn" : (st === "done" ? "ok" : (st === "failed" || st === "timeout" ? "fail" : "run")));
  card.classList.toggle("stale", data.stale === true);
  card.classList.toggle("done", st === "done");
  card.classList.toggle("failed", st === "failed" || st === "timeout");
  // 展开态才渲染最近动作（折叠态只更新摘要行，减少 DOM 工作）
  if (card.open) {
    const body = card.querySelector(".dl-body");
    if (body) {
      const rows = (a.recent || []).map((r) =>
        `<div class="dl-row"><span class="dl-k">${esc(r.kind || "")}${r.name ? " " + esc(r.name) : ""}</span>` +
        `<span class="dl-t">${esc(liveFmtAgo(r.ts))}</span><span class="dl-v">${esc(r.text || "")}</span></div>`).join("");
      body.innerHTML =
        `<div class="dl-head">${esc(data.agent || "?")} → ${esc(sidTxt || "?")} · ${esc(liveStatusText(st))}` +
        (data.elapsed_ms ? ` · 用时 ${Math.floor(Number(data.elapsed_ms) / 1000)}s` : "") +
        (a.file_changes ? ` · 文件改动 ${Number(a.file_changes)} 次` : "") +
        (a.compactions ? ` · 压缩 ${Number(a.compactions)} 次` : "") +
        (data.stale ? ` · <span class="dl-warn">长时间无新进展</span>` : "") + `</div>` +
        (rows ? `<div class="dl-list">${rows}</div>` : `<div class="dl-empty">还没有工具调用记录</div>`) +
        `<div class="dl-actions"><button type="button" class="dl-open-task">打开任务卡</button><button type="button" class="dl-open-session">打开任务会话</button></div>`;
      const b1 = body.querySelector(".dl-open-task");
      if (b1) b1.onclick = () => { if (taskTxt && typeof window.openTaskCardById === "function") window.openTaskCardById(taskTxt).catch(() => {}); };
      const b2 = body.querySelector(".dl-open-session");
      if (b2) b2.onclick = () => { if (sidTxt && typeof switchSession === "function") switchSession(sidTxt); };
    }
  }
  // 异常自动展开（只自动一次，用户收起后不再强行弹开）
  const needOpen = data.stale === true || st === "failed" || st === "timeout" || (a.last_tool && a.last_tool.name === "ask_user");
  if (needOpen && !entry.autoOpened) { entry.autoOpened = true; card.open = true; }
  // 0.3.2：失败/超时/长时间无进展 → 所属请求链的执行过程也自动展开
  if (needOpen && entry.chain) {
    entry.chain.hasFailure = true;
    if (entry.chain.foldEl) entry.chain.foldEl.open = true;
  }
}
async function livePollOne(entry) {
  if (!entry || entry.terminal) return;
  const card = entry.card;
  if (!card || !card.isConnected) { liveDispatches.delete(entry.id); return; }
  try {
    const r = await api("GET", `/api/dispatch/activity?delivery_id=${encodeURIComponent(entry.id)}&limit=40`);
    if (!card.isConnected) { liveDispatches.delete(entry.id); return; }
    if (r && r.found !== false) { entry.fails = 0; renderLiveActivity(entry, r); }
    else { entry.fails = (entry.fails || 0) + 1; if (entry.fails >= 8) entry.terminal = true; }
  } catch (_) {
    entry.fails = (entry.fails || 0) + 1;
    if (entry.fails >= 8) entry.terminal = true;
  }
}
function liveEnsurePoll() {
  if (livePollTimer) return;
  livePollTimer = setInterval(() => {
    let active = 0;
    for (const entry of [...liveDispatches.values()]) {
      if (!entry.terminal) { active++; livePollOne(entry); }
    }
    if (!active) { clearInterval(livePollTimer); livePollTimer = null; }
  }, LIVE_POLL_MS);
}
function resetLiveDispatches() {
  if (livePollTimer) { clearInterval(livePollTimer); livePollTimer = null; }
  liveDispatches.clear();
}
// ── 0.3.2：用户请求链（执行过程折叠）─────────────────────────────────────────
// 一条链 = 一次普通用户请求 + 它触发的派活/内部 wake/回执 + 最终答复。
// 等待期间宏观提示与任务卡照常显示；最终答复到达时，把链内中间节点（宏观提示、任务卡、
// 回执卡、transcript 工具调用、内部 wake 行）整体收进一个「执行过程」<details>，
// 只留最终答复在框外。失败/超时/需要用户拍板时自动展开。
let currentChain = null;
const chainsByDelivery = new Map();
let turnHadDispatchLive = false;

function newChain(userEl) {
  const c = {
    userEl: userEl || null,
    deliveries: new Set(),
    wakeCount: 0,
    sawWake: false,
    hasFailure: false,
    folded: false,
    foldEl: null,
    firstIntermediateEl: null,
    nodes: [],
    prevFinalEls: [],
  };
  currentChain = c;
  return c;
}
function chainForDelivery(did) {
  return (did && chainsByDelivery.get(did)) || currentChain;
}
function isInternalWake(text) {
  const t = String(text || "").trim();
  return /^(@T-[A-Za-z0-9_-]+\s+)?\[派活(回执|状态|进度|通知|结果|提醒)\]/.test(t);
}
function answerNeedsUser(text) {
  const t = String(text || "").trim();
  if (!t) return false;
  return /[?？]\s*$/.test(t)
    || /(需要|请)(你)?(拍板|确认|决定|选择)|要不要|你看(哪|行|怎么)|等你(确认|决定|回复)/.test(t);
}
function chainNote(node, chain) {
  if (!chain || !node) return;
  if (!chain.nodes.includes(node)) chain.nodes.push(node);
  if (!chain.firstIntermediateEl) chain.firstIntermediateEl = node;
}
function updateChainSummary(chain) {
  const box = chain && chain.foldEl;
  if (!box) return;
  const meta = box.querySelector(".ec-meta");
  if (!meta) return;
  const parts = [];
  if (chain.deliveries.size) parts.push(chain.deliveries.size + " 个任务");
  if (chain.wakeCount) parts.push(chain.wakeCount + " 次回执");
  meta.textContent = parts.join(" · ");
}
function foldChain(chain, finalEl, answerText) {
  if (!chain || !finalEl || !feed.contains(finalEl)) return;
  let details = chain.foldEl && chain.foldEl.isConnected ? chain.foldEl : null;
  const nodes = (chain.nodes || []).filter((n) => n && n.isConnected && n !== finalEl && n !== details);
  if (!nodes.length && !details) return;
  if (!details) {
    details = el(`<details class="ev exec-chain"><summary><span class="plabel">执行过程</span><span class="ec-meta"></span><span class="chev">›</span></summary><div class="ec-body"></div></details>`);
    const first = nodes[0] || null;
    if (first) feed.insertBefore(details, first);
    else feed.insertBefore(details, finalEl);
    chain.foldEl = details;
  }
  const body = details.querySelector(".ec-body");
  const ordered = nodes.slice().sort((a, b) => {
    const pos = a.compareDocumentPosition(b);
    return pos & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1;
  });
  for (const n of ordered) body.appendChild(n);
  chain.nodes = [];
  chain.folded = true;
  chain.prevFinalEls = [finalEl]; // 同链后续回执到达时，这张「上轮最终答复」会降级为中间结果
  updateChainSummary(chain);
  if (chain.hasFailure || answerNeedsUser(answerText)) details.open = true;
}
// app-stream.js（先于本文件加载）在过程框创建 / 最终答复渲染时回调这里，把节点登记进当前链。
window.__rsiChainNote = function (node) {
  if (!currentChain || !node) return;
  if (currentChain.deliveries.size || currentChain.sawWake) chainNote(node, currentChain);
};
window.__rsiChainAssistant = function (node, ev) {
  const chain = currentChain;
  if (!chain || !node) return;
  // 本回合新派了活（出现 dispatch_live）或链里还没有回执 → 这条 assistant 是宏观提示/中间轮，
  // 先记进链内节点，等最终答复到达时一并折叠；普通单轮对话（没有派活也没有 wake）不登记。
  if (turnHadDispatchLive || !chain.sawWake) {
    if (chain.deliveries.size || chain.sawWake) chainNote(node, chain);
    return;
  }
  // 已有 wake 且本回合没有新派活 → 最终答复：折叠链内中间过程，只留这张答案卡可见。
  foldChain(chain, node, ev && ev.answer ? ev.answer : "");
};
// R2：本回合内已渲染的 user 轮次（idx = trace 内第几条 user 事件，0 基）。
// 回滚按「第 N 条 user 消息」定位；重新生成复用最后一轮的原文+附件（trace user 事件带全量 b64）。
let userTurns = [];
// 回合级卡片追踪：产物卡/来源卡流式期间按到达序即时渲染（反馈优先），回合收敛时
// 统一移到最终答案之后置底（appendChild 对既有节点即移动）。来源卡回合内累计去重。
let turnArtifacts = [];
let turnSourceBox = null;
let turnTail = null; // 框外收纳区：流式期间的产物/来源卡随到达序排过程框下方（W9.1），答案出现后移出置底
const turnSourceUrls = new Set();
const turnArtifactPaths = new Set(); // 同回合同路径只出一张卡（write_file 结构化 + 答案兜底双登记）
function render(ev) {
  const ts = ev.ts ? new Date(ev.ts).toLocaleTimeString() : "";
  // R11 子代理事件路由：带 sub 标签的事件（镜像 trace + 子流式帧）进子框，不与主链
  // 渲染（气泡/答案卡/主 pending 表）串线；artifact/sources/file_change 除外——子代理
  // 生成的成品文件、引用来源与文件变更同样汇入主链卡片收纳区。
  if (ev.sub && ev.type !== "artifact" && ev.type !== "sources" && ev.type !== "file_change") {
    const t = String(ev.type);
    if (t === "stream_start") subStreamStart(ev);
    else if (t === "stream_delta") subStreamDelta(ev);
    else if (t === "stream_end") subStreamEnd(ev);
    else if (t === "stream_error") { /* 子轮异常：镜像 error 事件会跟进 */ }
    else renderSubEvent(ev);
    scrollFeed();
    return;
  }
  switch (ev.type) {
    case "user": {
      if (statusEl.textContent === "出错") setStatus(""); // 新回合清掉上一轮遗留的「出错」（重放旧 error 事件后 header 不再永久显示出错）
      doneSids.clear(); // 新回合开始：作废上一回合标记，防止同 round sid 碰撞误伤新回合流式
      processBox = processBody = processThink = null; // 过程链框按用户回合划分
      subBoxes.clear(); // 子代理框按用户回合划分（引用随 DOM 重建，旧引用弃用）
      roundCards = []; // 答案卡按用户回合累积，新回合清空
      turnArtifacts = []; turnSourceBox = null; turnSourceUrls.clear(); turnArtifactPaths.clear(); turnTail = null; turnFcBox = null; // 回合级卡片追踪归位（卡已在 DOM，仅弃引用）
      const idx = userTurns.length;
      const raw = String(ev.text ?? "");
      const internal = isInternalWake(raw);
      // 内部 wake 也要进 userTurns：回滚索引按 trace 内 user 事件序对齐，跳过会错位。
      userTurns.push({ idx, text: raw, atts: ev.attachments ?? [], internal });
      turnHadDispatchLive = false;
      if (internal) {
        // 0.3.2：内部 wake（[派活回执]/[派活状态]…）不是用户说的话，不渲染用户气泡；
        // 归属到派发该任务的请求链，作为「执行过程」的一部分（最终答复到达时折叠）。
        const did = (raw.match(/dlv-[A-Za-z0-9_-]+/) || [])[0] || "";
        let chain = did ? chainsByDelivery.get(did) : null;
        if (!chain) chain = currentChain && (currentChain.deliveries.size || currentChain.sawWake) ? currentChain : null;
        if (!chain) chain = newChain(null);
        if (did) { chain.deliveries.add(did); chainsByDelivery.set(did, chain); }
        chain.sawWake = true;
        chain.wakeCount++;
        if (/状态\s*(failed|timeout)/.test(raw)) chain.hasFailure = true;
        // 同链的后续回执：上一轮的「最终答复」现在只是中间结果，收回折叠体，等新最终答复。
        if (chain.foldEl && chain.foldEl.isConnected && chain.prevFinalEls.length) {
          const body = chain.foldEl.querySelector(".ec-body");
          for (const n of chain.prevFinalEls) if (n && n.isConnected) body.appendChild(n);
          chain.prevFinalEls = [];
        }
        const mark = el(`<div class="ev chain-wake" title="${esc(raw)}"><span class="cw-tag">内部唤醒</span><span class="cw-txt">${esc(raw.replace(/\s+/g, " ").slice(0, 140))}</span></div>`);
        chainNote(mark, chain);
        feed.appendChild(mark);
        currentChain = chain;
        scrollFeed();
        break;
      }
      // R3 附件重放：图片缩略图 / 文件条（trace user 事件带全量 b64）
      const attsHtml = (ev.attachments ?? []).map((a) =>
        a.mime && a.mime.startsWith("image/") && a.data_b64
          ? `<img class="batt-img" alt="${esc(a.name)}" src="data:${esc(a.mime)};base64,${a.data_b64}">`
          : `<span class="batt-file">${ICO.file} ${esc(a.name)}</span>`
      ).join("");
      // 派活回执的唤醒文本由宿主 dispatch.rs::wake_text 拼成一条 user 事件注入，
      // 正文带 **粗体**/`代码`/`- 列表`，但普通 user 气泡是纯文本 pre-wrap，
      // 星号反引号全原样显示（另一条 dispatch_receipt 卡走 md() 才正常）。
      // 只把「元信息行 + 答复摘要：<摘要首行>」整段按纯文本保留原样式（.txt/pre-wrap），
      // 摘要首行之后的正文交给 md()——粗体/列表/行内代码生效，且元信息/引导词
      // 不会被当标题或列表吃掉，也不被 md 的 <p> 包出额外空行。
      const receiptHead = raw.match(/^(\[派活回执\][^\n]*\n答复摘要：[^\n]*)(\n[\s\S]*)?$/);
      const bodyHtml = receiptHead
        ? esc(receiptHead[1]) + md(receiptHead[2] ?? "")
        : esc(raw);
      const uel = el(`<div class="ev user"><button class="rb-btn" title="删除该问题及其后的对话，回到提问前">⤺ 回滚</button><div class="bubble">${attsHtml ? `<div class="batts">${attsHtml}</div>` : ""}<div class="txt">${bodyHtml}</div></div></div>`);
      // X1：普通回滚也把本轮来源传进去——预填需要原文，索引只能定位不能恢复文字。
      const _turn = userTurns[userTurns.length - 1];
      uel.querySelector(".rb-btn").onclick = () => rollbackTo(idx, false, _turn);
      feed.appendChild(uel);
      // 普通用户请求 = 新请求链（旧链若仍在等回执，由 chainsByDelivery 继续关联）
      newChain(uel);
      break;
    }
    case "assistant":
      renderAssistant(ev, ts);
      break;
    case "artifact":
      renderArtifactCard(ev);
      break;
    case "sources":
      renderSourcesCard(ev); // 信息溯源：web 检索/阅读引用链接
      break;
    case "file_change":
      renderFileChange(ev); // R15：按回合聚合 chip + 抽屉（定位 / diff），兼回滚撤销索引
      break;
    case "stream_start":
      if (!(ev.sid && doneSids.has(ev.sid))) startStream(ev.sid);
      break;
    case "stream_delta":
      if (!(ev.sid && doneSids.has(ev.sid))) pushStream(ev);
      break;
    case "stream_end":
      if (!(ev.sid && doneSids.has(ev.sid))) endStream(ev);
      break;
    case "stream_error":
      if (!(ev.sid && doneSids.has(ev.sid))) endStream(null);
      break;
    case "tool_call": {
      ensureProcessBox(); // 工具卡与思考段同框（过程链）
      const card = el(`<details class="tool" open><summary><span class="statedot"></span><span class="name">${ICO.settings} ${esc(ev.name)}</span><span class="round">round ${esc(ev.round)}</span><span class="ms"></span><span class="chev">›</span></summary><div class="body"><div class="sec"><div class="lbl">参数</div><pre class="result-pre">${esc(JSON.stringify(ev.args ?? {}, null, 2))}</pre></div>${renderFileDiff(ev)}<div class="sec result-sec" style="display:none"><div class="lbl">结果</div><div class="result-pre result-body"></div></div></div></details>`);
      tagFileCard(card, ev); // V2：文件工具卡打定位标记（抽屉点击回跳）
      processBody.appendChild(card);
      pending.set(ev.id ?? `${ev.round}|${ev.name}`, card); // id 优先：同轮同名工具共用 round|name 会互相覆盖，导致前者永挂「运行中」
      break;
    }
    case "tool_result": {
      const key = ev.id ?? `${ev.round}|${ev.name}`; // 与 tool_call 侧同一 key 规则
      let card = pending.get(key);
      if (!card) {
        ensureProcessBox();
        card = el(`<details class="tool"><summary><span class="statedot"></span><span class="name">${ICO.settings} ${esc(ev.name)}</span><span class="round">round ${ev.round}</span><span class="ms"></span><span class="chev">›</span></summary><div class="body"><div class="sec result-sec"><div class="lbl">结果</div><div class="result-pre result-body"></div></div></div></details>`);
        processBody.appendChild(card);
      }
      card.classList.add("done", ev.ok ? "ok" : "fail");
      card.open = false; // 执行结束自动收起（用户仍可点开看参数与结果）
      const ms = card.querySelector(".ms"); if (ms) ms.textContent = `${ev.ms ?? "?"}ms`;
      const rs = card.querySelector(".result-sec"); if (rs) rs.style.display = "";
      const rb = card.querySelector(".result-body"); if (rb) rb.textContent = ev.result_truncated ?? "";
      pending.delete(key);
      break;
    }
    case "subagent": {
      // R11：委派标记 → 在过程框内创建「子代理」实时子框（task 作标题；后续镜像
      // 事件与子流式帧按 sub 标签汇入同框）。不再是一条静态卡片。
      const sub = String(ev.sub_session ?? "").split("#").pop() || "sub";
      ensureSubBox(sub, ev.task ?? "");
      break;
    }
    case "compaction":
      feed.appendChild(el(`<div class="ev compaction"><span class="line">── 上下文已压缩（摘要 ${esc(ev.summarized)} 条，保留 ${esc(ev.kept)} 条）──</span></div>`));
      break;
    case "skill_installed": {
      // R9/W6：技能就绪内联卡（过程框内，样式同工具卡族）。pending 空 → 仅「已注册」无按钮。
      // 启用永远走配置闸：点击时拉取当前 config 求「现有 ∪ pending」并集（重放卡同样安全）。
      ensureProcessBox();
      const loaded = ev.tools_loaded ?? [];
      const pend = ev.tools_pending ?? [];
      const card = el(`<details class="tool skill-installed" open><summary><span class="statedot"></span><span class="name">${ICO.puzzle} 技能 ${esc(ev.skill)} 已就绪</span><span class="round">${pend.length ? `工具 ${pend.length} 件待启用` : "已注册"}</span><span class="chev">›</span></summary><div class="body"><div class="sec"><div class="lbl">配套工具（装载 ≠ 启用）</div><div class="si-tools"></div><div class="si-actions"></div></div></div></details>`);
      const toolsBox = card.querySelector(".si-tools");
      if (!(loaded.length || pend.length)) {
        toolsBox.innerHTML = '<span class="si-note">无配套工具（仅注册，技能正文下轮对话可见）</span>';
      } else {
        for (const t of loaded) {
          const isPending = pend.includes(t);
          toolsBox.appendChild(el(`<div class="si-tool"><span class="si-dot ${isPending ? "pending" : "on"}"></span>${esc(t)}${isPending ? ' <span class="si-tag">待启用</span>' : ""}</div>`));
        }
      }
      const actions = card.querySelector(".si-actions");
      if (pend.length) {
        const btn = el(`<button class="btn ghost si-enable">一键启用（${pend.length}）</button>`);
        btn.onclick = async () => {
          btn.disabled = true;
          try {
            const c = (await api("GET", "/api/config")).config;
            const cur = new Set((c.tools ?? []).filter((x) => x.enabled).map((x) => x.name));
            for (const t of pend) cur.add(t);
            await api("PUT", "/api/config", { tools: { enabled: [...cur] } });
            actions.innerHTML = '<span class="si-note">已启用 · 在会话中 load_skill 后生效</span>';
            card.querySelector(".statedot").style.background = "var(--ok)";
            loadConfig(); // 刷新 cfgTools 缓存（若抽屉已开）
          } catch (e) {
            btn.disabled = false;
            actions.innerHTML = `<span class="si-note">启用失败: ${esc(e.message)}</span>`;
          }
        };
        actions.appendChild(btn);
      }
      processBody.appendChild(card);
      break;
    }
    case "agent_call": {
      // P2：跨实例派活的答复卡。答复发生在**另一个实例**里，本窗口收不到它的 SSE，
      // 故 host 在派活成功后往本会话 trace 补一条 `agent_call`（正文在 `answer`）。
      // 不用 `.ev.assistant` 之外的样式族：它和 assistant 卡一样是「一段可读的答案」，
      // 只是来源是别的 agent，差异用 `.who` 里的 `@名字` 表达。
      const ans = ev.answer == null ? "" : (typeof ev.answer === "string" ? ev.answer : JSON.stringify(ev.answer));
      const secs = ev.elapsed_ms ? ` · ${(ev.elapsed_ms / 1000).toFixed(1)}s` : "";
      const card = el(`<div class="ev assistant"><div class="card agentcall"><div class="meta"><span class="who">@${esc(ev.agent ?? "agent")}</span><span>跨实例派活${secs}</span></div><div class="md"></div></div></div>`);
      card.querySelector(".md").innerHTML = md(ans || "（对方未返回正文）");
      feed.appendChild(card);
      break;
    }
    case "dispatch_live": {
      // 0.3.1：派活成功后宿主补的实时进度卡。默认折叠，摘要行实时更新；展开看对面最近动作。
      // 数据来自 /api/dispatch/activity（宿主读 trace + 心跳），纯 UI，不进主窗上下文。
      const did = String(ev.delivery_id || "");
      if (!did) break;
      const tid = ev.task_id ? String(ev.task_id) : "";
      const sid = ev.session_id ? String(ev.session_id) : "";
      const card = el(
        `<details class="ev dispatch-live"><summary><span class="statedot run"></span>` +
        `<span class="dl-title">任务进行中</span>` +
        `<span class="dl-meta">${esc([tid, sid || ev.agent || ""].filter(Boolean).join(" · "))}</span>` +
        (tid ? `<button class="dl-open-task" type="button" title="在主窗打开任务卡详情（不弹任务窗口）">任务卡</button>` : "") +
        `<span class="chev">›</span></summary>` +
        `<div class="dl-body"><div class="dl-empty">加载进度…</div></div></details>`
      );
      // 0.3.2：任务卡入口——不再自动拉起任务窗口，点主窗任务卡看详情抽屉/弹窗
      const dlOpen = card.querySelector(".dl-open-task");
      if (dlOpen) dlOpen.onclick = (e) => {
        e.preventDefault(); e.stopPropagation();
        if (tid && typeof window.openTaskCardById === "function") window.openTaskCardById(tid).catch(() => {});
      };
      card.dataset.delivery = did;
      card.dataset.task = tid;
      card.dataset.session = sid;
      const entry = { id: did, card, status: "running", terminal: false, fails: 0, autoOpened: false, lastData: null, chain: null };
      liveDispatches.set(did, entry);
      // 0.3.2：归入当前请求链（宏观提示/任务卡属于该链的执行过程，最终答复到达时折叠）。
      const chain = currentChain || newChain(null);
      chain.deliveries.add(did);
      chainsByDelivery.set(did, chain);
      entry.chain = chain;
      turnHadDispatchLive = true;
      if (processBox && processBox.isConnected) chainNote(processBox, chain);
      chainNote(card, chain);
      card.addEventListener("toggle", () => {
        if (card.open && entry.lastData) renderLiveActivity(entry, entry.lastData);
      });
      feed.appendChild(card);
      liveEnsurePoll();
      livePollOne(entry);
      break;
    }
    case "dispatch_receipt": {
      // S 轮异步派活的回执。派活时对面在**另一个实例**里跑，本窗口收不到它的 SSE；
      // 它这一轮结束时宿主往本会话 trace 补一条 `dispatch_receipt`，SSE 自动送到这里。
      // 0.3.1：默认折叠成一行（状态 + 摘要首行），展开看全文；失败/超时自动展开。
      const st = String(ev.status ?? "");
      const secs = ev.elapsed_ms ? ` · ${(Number(ev.elapsed_ms) / 1000).toFixed(1)}s` : "";
      const label = { done: "已完成", failed: "失败", timeout: "超时（对面可能仍在跑）" }[st] || st || "?";
      const ans = ev.answer_preview == null ? "" : String(ev.answer_preview);
      const err = ev.error;
      let errHtml = "";
      if (err && typeof err === "object") {
        errHtml = `<p class="dr-err">${esc(err.code ?? "")} ${esc(err.message ?? "")}</p>`;
      }
      const briefSrc = (err && typeof err === "object")
        ? `${err.code ?? ""} ${err.message ?? ""}`.trim()
        : (ans.trim() || (st === "timeout" ? "未收到任何响应；对面可能仍在运行" : "（无答复正文）"));
      const brief = briefSrc.replace(/\s+/g, " ").slice(0, 90);
      const openAttr = (st === "failed" || st === "timeout") ? " open" : "";
      const tid = ev.task_id ? String(ev.task_id) : "";
      const card = el(
        `<div class="ev assistant"><details class="card dispatch-receipt ${esc(st)}"${openAttr}>` +
          `<summary class="dr-sum"><span class="who">@${esc(ev.agent ?? "agent")}</span>` +
          `<span class="dr-meta">派活回执 · ${esc(label)}${secs}</span>` +
          `<span class="dr-brief">${esc(brief)}</span><span class="chev">›</span></summary>` +
          `<div class="dr-body"><div class="md"></div>` +
          `<div class="dr-foot"><span>${esc(ev.delivery_id ?? "")}</span>` +
          (tid ? `<button type="button" class="dr-open-task">打开任务卡</button>` : "") + `</div></div></details></div>`
      );
      const body = card.querySelector(".md");
      if (errHtml) {
        body.innerHTML = errHtml;
      } else if (ans.trim()) {
        body.innerHTML = md(ans);
      } else {
        body.innerHTML = `<p class="dr-note">${esc(st === "timeout" ? "未收到任何响应；不重试、不重派，对面可能仍在运行。" : "（无答复正文）")}</p>`;
      }
      const openBtn = card.querySelector(".dr-open-task");
      if (openBtn) openBtn.onclick = () => { if (tid && typeof window.openTaskCardById === "function") window.openTaskCardById(tid).catch(() => {}); };
      feed.appendChild(card);
      // 0.3.2：回执卡归入对应请求链；失败/超时标记该链需要自动展开。
      {
        const chain = chainForDelivery(ev.delivery_id) || currentChain;
        if (chain) {
          if (ev.delivery_id) chainsByDelivery.set(String(ev.delivery_id), chain);
          chainNote(card, chain);
          if (st === "failed" || st === "timeout") {
            chain.hasFailure = true;
            if (chain.foldEl) chain.foldEl.open = true;
          }
        }
      }
      break;
    }
    case "error": {
      const em = ev.message;
      const emsg = typeof em === "string" ? em : (em && em.message) ? em.message : (em ? JSON.stringify(em) : "");
      feed.appendChild(el(`<div class="ev error"><div class="banner">${ICO.x} [${esc(ev.where ?? "?")}] ${esc(emsg)}</div></div>`));
      setStatus("出错");
      break;
    }
      break;
    default:
      return; // 未知事件类型：忽略（前向兼容）
  }
  scrollFeed();
}

// ── SSE：增量续传。after=0=全量重放（首屏/切换会话，清空 feed）；after>0=断线续传（保留历史，只补新增）。
// host 在重放阶段只推持久 trace 事件、不推流式旁路（最终 assistant 已含完整内容），catch up 后才推 stream_*。
// 这样刷新/重连都只补增量：既不叠加重复气泡，也不整段重绘。
let es = null, lastAfter = 0, reconnectTimer = null;
// 2026-12-20：首屏只回放最近 REPLAY_TAIL 条（长 trace 全量重放会卡死页面）。firstAfter
// 记录当前 feed 里最早一条事件的游标；>1 说明更早历史还在 trace 里，顶部「加载更早」
// 按钮据此出现并往前翻页（整段重放，不动数据）。
let firstAfter = 0;

// P7 会话重置集中化：首屏/切换会话/回滚后的全量清场，过去是 connect(0) 里一行 20+ 变量的
// 手工链（跨模块直改 app-stream/app-files 内部状态），任何一处漏登记就是串台 bug。
// 现在各模块只暴露一个 reset 入口，这里按依赖序调用；新增状态在本模块 reset 内登记。
function resetSessionFeed() {
  feed.innerHTML = "";
  pending.clear();
  resetLiveDispatches();
  lastAfter = 0;
  firstAfter = 0;
  preciseCursor = false;             // Q 轮：重放回到近似计数口径，收到 cursor 帧后才转精确
  doneSids.clear();
  resetStreamState();   // app-stream.js：流式句柄 + 过程框 + 回合卡 + 子代理框 + 缓冲
  resetFileChanges();   // app-files.js：文件变更视图
  userTurns = [];
  turnArtifacts = [];
  turnSourceBox = null;
  turnSourceUrls.clear();
  turnArtifactPaths.clear();
  turnTail = null;
  turnFcBox = null;
  currentChain = null;
  chainsByDelivery.clear();
  turnHadDispatchLive = false;
}

function connect(after, useCache, noTail) {
  const cached = useCache && after === undefined ? restoreSessionFeed(session) : null;
  after = after || (cached ? cached.cursor : 0);
  if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
  if (es) es.close();
  if (!cached && after === 0) resetSessionFeed(); // 首屏/切换/回滚后：集中重置（P7），清空后全量重放
  // 清 DOM 后流式句柄一并失效，避免继续写入已移除的气泡
  if (!cached) streamSid = streamCard = streamBody = streamStats = null;
  // 长 trace 首屏全量重放会把浏览器主线程卡死（main 实测 7 万事件/140MB → 页面无响应、
  // 发消息不显示）：after=0 时只回放最后 REPLAY_TAIL 条，更早历史仍留在 trace 里。
  const REPLAY_TAIL = 600;
  es = new EventSource(`/api/events?session=${encodeURIComponent(session)}&after=${after}` + (after === 0 && !noTail ? `&tail=${REPLAY_TAIL}` : ""));
  bindQueueUI(); syncRunUI();
  es.onopen = () => { connEl.classList.add("live"); setStatus(""); };
  // onerror 同时会收到「连接错误」和「服务端 event: error 帧」：带 data 的是业务错误帧，
  // 只渲染横幅，绝不能在这里重连——否则每条 trace.read 失败都会关连接重建、清空 feed，
  // 页面表现为持续闪烁。真断线则延迟 1s 用当前游标续传（保留已渲染内容，防重连风暴）。
  es.onerror = (e) => {
    if (e && typeof e.data === "string" && e.data) {
      let ev; try { ev = JSON.parse(e.data); } catch { return; }
      try { render(ev); } catch (err) { console.warn("render failed:", ev?.type, err); }
      return;
    }
    connEl.classList.remove("live"); setStatus("连接断开，重连中…");
    if (reconnectTimer) return; // 已有排队重连：避免同一故障触发多次重建
    const dead = es;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      if (es === dead) connect(lastAfter);
    }, 1000);
  };
  es.onmessage = (m) => {
    let ev; try { ev = JSON.parse(m.data); } catch { return; }
    // Q 轮：服务端帧带精确 trace 游标（after + 本批序号）。优先用之——
    // 跨批/跳帧时前端自增计数会漂，切回缓存会话就会重放重复气泡。
    if (ev && typeof ev.cursor === "number" && ev.cursor >= 0) {
      lastAfter = ev.cursor; preciseCursor = true;
      if (firstAfter === 0 || ev.cursor < firstAfter) { firstAfter = ev.cursor; queueHistMore(); }
    } else if (ev && ev.type && !String(ev.type).startsWith("stream_") && !preciseCursor) {
      lastAfter++; // 无 cursor 字段的旧服务端：退回自增近似
    }
    if (ev) delete ev.cursor;           // 渲染层不感知游标字段
    try { render(ev); } catch (e) { console.warn("render failed:", ev?.type, e); } // 单事件渲染异常不拖垮游标与后续事件
  };
}

// ── 加载更早历史（2026-12-20）──────────────────────────────────────────────────
// 首屏只回放最近 REPLAY_TAIL 条事件（长 trace 全量重放会卡死页面）。更早的事件仍在
// trace 里：feed 顶部按需出现「加载更早历史」按钮，点击后把重放起点往前挪一页并
// 整段重放（resetSessionFeed + connect(更早游标, false, true)），与首屏重放走同一条
// 状态机路径；HIST_MAX_WINDOW 限制单次重放窗口，避免又慢到像卡死。
const HIST_PAGE = 1500;        // 每页往前多回放多少条事件（约 50 个回合）
const HIST_MAX_WINDOW = 6000;  // 单次整段重放上限（约 2 天 / 220 个回合）
let histMoreEl = null, histMoreQueued = false;
function histMoreBox() {
  if (histMoreEl && histMoreEl.isConnected) return histMoreEl;
  const stream = $("stream");
  if (!stream) return null;
  histMoreEl = el(`<div id="hist-more" hidden><button type="button"></button></div>`);
  const feedEl = $("feed");
  if (feedEl && feedEl.parentNode === stream) stream.insertBefore(histMoreEl, feedEl);
  else stream.appendChild(histMoreEl);
  histMoreEl.querySelector("button").onclick = loadEarlier;
  return histMoreEl;
}
function queueHistMore() {
  if (histMoreQueued) return;
  histMoreQueued = true;
  requestAnimationFrame(() => { histMoreQueued = false; renderHistMore(); });
}
function renderHistMore() {
  const box = histMoreBox();
  if (!box) return;
  const rest = firstAfter > 1 ? firstAfter - 1 : 0;
  if (!rest) { box.hidden = true; return; }
  box.hidden = false;
  const btn = box.querySelector("button");
  const startAfter = Math.max(0, firstAfter - 1 - HIST_PAGE);
  if (lastAfter - startAfter > HIST_MAX_WINDOW) {
    btn.disabled = true;
    btn.textContent = `已展开最近约 ${HIST_MAX_WINDOW} 条事件；更早还有 ${rest} 条，仍在 trace 里未加载`;
    return;
  }
  btn.disabled = false;
  btn.textContent = `加载更早历史（还有 ${rest} 条更早事件）`;
  btn.title = "从 trace 往前多回放一页；历史不会丢，只是重新渲染更长的窗口";
}
function loadEarlier() {
  if (!firstAfter || firstAfter <= 1) return;
  const startAfter = Math.max(0, firstAfter - 1 - HIST_PAGE);
  if (startAfter >= firstAfter - 1) return;
  if (lastAfter - startAfter > HIST_MAX_WINDOW) return;
  const btn = histMoreEl && histMoreEl.querySelector("button");
  if (btn) btn.disabled = true;
  setStatus("正在加载更早历史…");
  resetSessionFeed();
  connect(startAfter, false, true);
}
connect();
// W17：实例名徽章随启动渲染（loadConfig 仅在打开设置/保存时触发，启动路径须单独补）
api("GET", "/api/config").then((v) => { instName = v.config?.instance_name ?? ""; showInstBadge(instName); }).catch(() => {});
// W17：header 显示当前工作区文件夹名（主窗口启动即绑定工作区，选新文件夹只在「新窗口」时发生）
api("GET", "/api/tree?limit=1").then((t) => {
  const name = String(t.root || "").replace(/\\\\\?\\/, "").replace(/[\\/]+$/, "").split(/[\\/]/).pop();
  if (name) { const el = $("ws-tag"); el.innerHTML = "· " + ICO.folder + " " + esc(name); el.hidden = false; }
}).catch(() => {});

// ── R3 附件：待发托盘（FileReader → base64；与 host 校验口径一致：≤4 个、单个 ≤2MB）──
const ATT_MAX_COUNT = 4, ATT_MAX_BYTES = 2000000;
let pendingAtts = [];
const EXT_MIME = { md: "text/plain", markdown: "text/plain", txt: "text/plain", log: "text/plain",
  py: "text/x-python", js: "text/javascript", ts: "text/typescript", tsx: "text/typescript",
  rs: "text/x-rust", go: "text/x-go", java: "text/x-java", c: "text/x-c", cpp: "text/x-c", h: "text/x-c",
  json: "application/json", toml: "text/plain", yaml: "text/plain", yml: "text/plain",
  xml: "text/xml", html: "text/html", css: "text/css", sql: "text/plain", sh: "text/x-sh", csv: "text/csv" };

$("attach").onclick = () => $("file").click();
$("file").onchange = async (e) => { for (const f of e.target.files) await addAttach(f); e.target.value = ""; };
input.addEventListener("paste", (e) => {
  const files = [...(e.clipboardData?.files ?? [])];
  if (files.length) { e.preventDefault(); files.forEach(addAttach); }
});

function addAttach(f) {
  return new Promise((done) => {
    if (pendingAtts.length >= ATT_MAX_COUNT) { setStatus(`附件最多 ${ATT_MAX_COUNT} 个`); return done(); }
    if (f.size > ATT_MAX_BYTES) { setStatus(`附件 ${f.name} 超过 2MB 上限`); return done(); }
    const mime = f.type || EXT_MIME[String(f.name.split(".").pop() || "").toLowerCase()] || "application/octet-stream";
    const r = new FileReader();
    r.onload = () => {
      pendingAtts.push({ name: f.name, mime, data_b64: String(r.result).split(",")[1] || "" });
      renderAtts(); done();
    };
    r.onerror = () => { setStatus(`读取 ${f.name} 失败`); done(); };
    r.readAsDataURL(f);
  });
}
function renderAtts() {
  const box = $("atts");
  box.innerHTML = ""; box.hidden = !pendingAtts.length;
  pendingAtts.forEach((a, i) => {
    const item = el(`<div class="att">${a.mime.startsWith("image/") ? `<img alt="" src="data:${esc(a.mime)};base64,${a.data_b64}">` : ""}<span>${esc(a.name)}</span><span class="rm" title="移除">×</span></div>`);
    item.querySelector(".rm").onclick = () => { pendingAtts.splice(i, 1); renderAtts(); };
    box.appendChild(item);
  });
}

// ── P2 `@` 派活候选：composer 里打 `@` 弹已注册 agent 名 ──
// 数据源走既有的 `GET /api/instances`（已含 name/online），不为候选列表新增路由；
// 结果缓存 30s——实例增减不频繁，而每次按键都探活会把输入框拖卡。
// 与 host 侧 `agents::parse_at` 严格同口径：**只有消息开头**的 `@token` 算候选
// （一句里出现多个 `@` 时无法判断派给谁，候选弹出来只会误导）。
let instName = ""; // 本实例名（与 W17 徽章同源）：候选里排除自己
let atMenu = null, atItems = [], atSel = 0, atCache = { at: 0, list: [] }, atInflight = null;

async function atNames() {
  if (Date.now() - atCache.at < 30000) return atCache.list;
  if (atInflight) return atInflight; // 并发按键只发一次请求
  atInflight = (async () => {
    let list = [];
    try {
      const v = await fetch("/api/instances").then((r) => r.json());
      const selfPort = Number(location.port || 0);
      list = (v.instances ?? [])
        .filter((i) => i.name && i.name !== instName && !(selfPort && i.port === selfPort))
        // 在线优先：离线实例派活必然失败（host 侧要过 identity_alive），
        // 但不隐藏——用户可能刚启动它，列表刷新前先看见比看不见强。
        .sort((a, b) => (b.online ? 1 : 0) - (a.online ? 1 : 0));
    } catch { /* 列表拿不到就当作没有候选，不影响发送 */ }
    atCache = { at: Date.now(), list };
    return list;
  })();
  try { return await atInflight; } finally { atInflight = null; }
}
// 预热：实测 50+ 实例并行探活要 3s 起（离线实例每个 connect 失败退 ~1-2s），
// 等用户打下 `@` 才开始拉会让候选菜单迟迟不出现。页面空闲时先拉一次。
setTimeout(() => { atNames(); }, 1500);

// 光标前是「可选空白 + @ + 无空白 token」→ 返回 token；否则 null。
function atQuery() {
  const pos = input.selectionStart ?? 0;
  const m = input.value.slice(0, pos).match(/^(\s*)@([^\s@]*)$/);
  return m ? m[2] : null;
}

function atClose() {
  if (atMenu) atMenu.hidden = true;
  atItems = [];
}

function atRender() {
  if (!atMenu) {
    atMenu = el(`<div class="at-menu" hidden></div>`);
    document.body.appendChild(atMenu); // 挂 body + position:fixed：footer 会裁剪/滚动，挂里面会错位
  }
  const r = input.getBoundingClientRect();
  atMenu.style.left = `${Math.round(r.left)}px`;
  atMenu.style.width = `${Math.min(Math.round(r.width), 360)}px`;
  atMenu.style.bottom = `${Math.round(window.innerHeight - r.top + 8)}px`;
  atMenu.innerHTML = "";
  atItems.forEach((it, i) => {
    const row = el(`<div class="at-item${i === atSel ? " sel" : ""}"><span class="at-dot ${it.online ? "on" : ""}"></span><span class="at-nm">${esc(it.name)}</span></div>`);
    // mousedown 而非 click：click 之前 textarea 已 blur，菜单会先被关掉
    row.addEventListener("mousedown", (e) => { e.preventDefault(); atPick(i); });
    atMenu.appendChild(row);
  });
  atMenu.hidden = false;
}

async function atRefresh() {
  const q = atQuery();
  if (q === null) return atClose();
  // 看板引用（`@T-…` / `@I-…`）不进候选：那是本机任务上下文，不是派活
  if (/^[TI]-/.test(q)) return atClose();
  const all = await atNames();
  const low = q.toLowerCase();
  const hits = all.filter((i) => i.name.toLowerCase().includes(low));
  if (!hits.length) return atClose();
  atItems = hits; atSel = 0; atRender();
}

// 选中即把 `@token` 换成 `@名字 `（保留用户已打的正文）
function atPick(i) {
  const it = atItems[i];
  if (!it) return atClose();
  const pos = input.selectionStart ?? 0;
  const before = input.value.slice(0, pos);
  const m = before.match(/^(\s*)@([^\s@]*)$/);
  if (!m) return atClose();
  const at = m[1].length; // `@` 的位置（跳过前导空白）
  const after = input.value.slice(pos).replace(/^\s+/, "");
  input.value = `${input.value.slice(0, at)}@${it.name} ${after}`;
  const caret = at + 1 + it.name.length + 1;
  input.setSelectionRange(caret, caret);
  atClose();
  input.focus();
  input.dispatchEvent(new Event("input")); // 触发高度自适应（不会重开候选：光标后已有空格）
}

// Q 轮：发送 = 入队 + 单消费者。运行中连发只入队、不发 fetch；每条在 drain 的
// finally 之后才取下一条，绝不与当前 chat 抢同会话闸。停止 = cancel + 队列退回输入框。
async function send(presetText, presetAtts) {
  const text = (presetText ?? input.value).trim();
  if (!text) return;
  const atts = presetAtts ? presetAtts : pendingAtts.splice(0);
  if (presetText === undefined) { input.value = ""; input.style.height = "48px"; renderAtts(); }
  // 0.3.2：若上下文下拉选了「新会话」，入队前切到新 sid（发完恢复为完整上下文）
  const ctx = takeComposerCtx();
  touchSession(session);
  autoName(session, text); // 标题为空时按首条消息自动命名
  const s = qState(session);
  // Q7：用户又发新消息 = 明确要「继续干活」，解除上一轮停止留下的暂留标记，
  // 队列按原序恢复（新消息排在最后）。不解除的话 send 之后队列还是停着，
  // 用户看到「我发了新指令却什么都没发生」。
  s.queue.forEach((it) => { it.halted = false; });
  s.queue.push({ text, atts, ctx, agentPreset: composerAgentPreset });
  queueOpen = true; renderQueue();
  saveQueue(session);            // Q7：入队即落盘，刷新/关标签页不丢这条
  if (!s.draining) drain(session);
}
sendBtn.onclick = () => send();

// R2 回滚：物理截断到第 idx 条 user 消息之前（该问题及其后全部删除，memory 消息与
// trace 事件同源截断）。R15：区间内 agent 的文件改动随回滚一并撤销（host 冲突检测：
// 变更后又被人工改过的文件自动跳过，绝不硬覆盖）。resend=true 为「重新生成」。
async function rollbackTo(idx, resend, ut) {
  if (qState(session).running) { setStatus("对话进行中，请先停止或等待完成"); return; }
  const affected = [...fcSeen.values()].filter((e) => e.turn >= idx);
  const fileList = affected.slice(0, 8).map((e) => `${{ edit: "编辑", bash: "脚本", write: "写入" }[e.op] ?? e.op} ${e.path}`).join("\n");
  const undoNote = affected.length
    ? `\n\n同时撤销该轮起 agent 的文件改动（${affected.length} 个）：\n${fileList}${affected.length > 8 ? `\n…等共 ${affected.length} 个` : ""}\n（变更后又被手动修改的文件将自动跳过）`
    : "";
  if (!confirm(resend ? `回滚本问题并重新生成回答？${undoNote}` : `回滚到该问题之前？（该问题及其后的对话将被删除）${undoNote}`)) return;
  // D 轮：回滚前把输入框内容存成草稿——用户重打过的字不该因为点了回滚就没了。
  // X1：同时记下将被删掉的那条提问，回滚完成后预填进输入框（改一改即可再发）。
  // X1e：「重新生成」本来就会把原文发出去（下面 send(ut.text)），不能同时预填——
  // 否则输入框留着这句话、而它已经在跑，看起来像没发出去。只有普通回滚才预填。
  stashRollbackTarget(resend ? null : ut);
  stashDraftForRollback();
  try {
    const v = await api("POST", "/api/chat/rollback", { session_id: session, upto_user_index: idx });
    const un = v.undone?.length ?? 0, sk = v.skipped?.length ?? 0;
    var undoMsg = (un || sk) ? `已撤销 ${un} 个文件改动` + (sk ? `，${sk} 个跳过（文件已被修改）` : "") : null;
  } catch (e) { setStatus("回滚失败: " + e.message); return; }
  dropSessionCache(session); // 回滚会 connect(0)，缓存必须失效，防已删内容复活
  connect(0); // 全量重放截断后的历史（重置 SSE 游标）
  restoreDraftAfterRollback(); // D 轮：输入框/附件还回去（输入框已有新内容则不覆盖）
  if (undoMsg) setStatus(undoMsg);
  if (undoMsg) setStatus(undoMsg);
  if (resend && ut) send(ut.text, ut.atts || []);
}

// P2/T1 停止：发送期间可见。置位取消信号（agent-loop 在波次间/轮次边界收敛为 K499），
// 随即 abort 阻塞中的 /api/chat（UI 即时解锁，不再等服务端收敛）。
stopBtn.onclick = async () => {
  stopBtn.disabled = true;
  try {
    const r = await fetch(`/api/chat/cancel?session=${encodeURIComponent(session)}`, { method: "POST" });
    const v = await r.json();
    if (v.ok) {
      setStatus("正在停止…");
      // Q6：用户主动停止——被打断那条直接丢弃（不续跑）。标记须在 abort 之前落。
      markRunningStopped(session);
      returnQueueToInput();             // pi 语义：排队消息退回编辑器，不静默丢弃
      qState(session).abort?.abort();
    } else setStatus("停止失败: " + (v.error?.message ?? r.status));
  } catch (e) { setStatus("停止失败: " + e); }
  finally { stopBtn.disabled = false; }
};
input.addEventListener("keydown", (e) => {
  // P2：`@` 候选打开时先吃导航键——否则 Enter 会既选候选又发送，↑↓ 会跳光标
  if (atMenu && !atMenu.hidden && atItems.length) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      atSel = (atSel + (e.key === "ArrowDown" ? 1 : atItems.length - 1)) % atItems.length;
      atRender();
      return;
    }
    if (e.key === "Enter" || e.key === "Tab") {
      e.preventDefault();
      atPick(atSel);
      return;
    }
    if (e.key === "Escape") { e.preventDefault(); atClose(); return; }
  }
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    if (e.altKey) interruptAndSend();  // Alt+Enter：硬插队（打断当前，本条先跑，原条回头续跑）
    else send();                        // Enter：排队（follow-up）
  } else if (e.key === "Escape" && qState(session).running) {
    e.preventDefault(); stopBtn.onclick(); // Esc：硬中断并退回队列
  }
});
input.addEventListener("input", () => { atRefresh(); });
input.addEventListener("blur", () => { setTimeout(atClose, 120); }); // 等 mousedown 先跑完
// V15（I-20261115-04）：撤掉 composer 旁的独立「插队」键。
// 用户原话：「不需要单独在发送旁边显示插队按钮，就是有了新任务后它会自动排队，
// 然后在排队的哪里有插队的选项发送过去就好了。」
// 故插队入口**统一收回到待发队列行内 ⏭**（runQueueNow → 硬插队 → 被打断者回头续跑），
// composer 只保留「停止 / 发送」。Alt+Enter 的硬插队语义保留（同一套 interruptAndSend），
// 但不再有独立的可见按钮。
input.addEventListener("input", () => {
  input.style.height = "48px";
  input.style.height = Math.min(input.scrollHeight, 180) + "px";
});
input.focus();

// ── 0.3.2：输入区「模式 / 上下文」控件 ─────────────────────────────────────
// 模式：调度 / Solo（PUT /api/config 热生效，设置页 agent.mode 同步）。
// 上下文：完整 / 仅本轮（POST /api/chat 带 context_mode=none）/ 新会话（一次性新建 sid）。
const CTX_KEY = "ra.ctxmode";
const AGENT_PRESET_KEY = "ra.agentpreset";
const AGENT_PRESET_LABELS = {
  standard: "Standard（标准全工具）",
  ptc: "PTC（run_code 代码批量调工具）",
  minimal: "极简终端（仅 bash）",
  chat: "纯对话（不带工具）",
  plan: "计划模式（只读勘察 + 提交方案）",
};
let composerCtx = "full";
try { const v = localStorage.getItem(CTX_KEY); if (v === "none" || v === "full") composerCtx = v; } catch {}
let composerAgentPreset = "standard";
try { const v = localStorage.getItem(AGENT_PRESET_KEY); if (v && Object.prototype.hasOwnProperty.call(AGENT_PRESET_LABELS, v)) composerAgentPreset = v; } catch {}
let composerMode = "dispatch";
let composerPendingNew = false;

window.__rsiComposerAgentPreset = () => composerAgentPreset;

function composerContextMode() { return composerCtx === "none" ? "none" : "full"; }
function composerSyncUI() {
  const ms = $("composer-mode"), cs = $("composer-context"), hint = $("composer-hint");
  const aps = $("composer-agent-preset");
  if (aps) aps.value = composerAgentPreset;
  if (ms) ms.value = composerMode;
  if (cs) cs.value = composerPendingNew ? "new" : composerCtx;
  document.body.dataset.mode = composerMode;
  document.body.dataset.ctx = composerCtx;
  if (hint) {
    hint.textContent = composerPendingNew
      ? "下一条消息将开启新会话"
      : (composerCtx === "none" ? "仅本轮：不带历史" + (composerMode === "dispatch" ? "（自动附在办/最近回执）" : "") : "");
  }
}
function composerSetMode(mode) {
  if (mode === "solo" || mode === "dispatch") composerMode = mode;
  composerSyncUI();
}
async function composerModeRefresh() {
  try {
    const c = (await api("GET", "/api/config")).config;
    composerSetMode(c?.agent?.mode);
  } catch { /* 保留当前显示 */ }
}
// 发送前调用：处理「新会话」一次性切换，并返回本条消息应携带的 context_mode。
function takeComposerCtx() {
  if (composerPendingNew) {
    composerPendingNew = false;
    const newSid = "s-" + Date.now().toString(36);
    try {
      if (typeof switchSession === "function") switchSession(newSid);
      if (session !== newSid) {
        session = newSid;
        try { localStorage.setItem(CKEY, newSid); } catch {}
        connect(0);
      }
    } catch { session = newSid; }
    composerCtx = "full";
    try { localStorage.setItem(CTX_KEY, "full"); } catch {}
    composerSyncUI();
    setStatus("已新建会话");
  }
  return composerContextMode();
}
window.__rsiTakeComposerCtx = takeComposerCtx;

function initComposerControls() {
  const ms = $("composer-mode"), cs = $("composer-context");
  if (!ms || !cs) return;
  composerSyncUI();
  composerModeRefresh();
  ms.onchange = async () => {
    const target = ms.value === "solo" ? "solo" : "dispatch";
    const prev = composerMode;
    ms.disabled = true;
    try {
      await api("PUT", "/api/config", { agent: { mode: target } });
      composerMode = target;
      composerSyncUI();
      const sf = $("agent-mode");
      if (sf) sf.value = target;
      setStatus(target === "solo" ? "已切到 Solo 模式（下轮生效）" : "已切到调度模式（下轮生效）");
    } catch (e) {
      composerMode = prev;
      composerSyncUI();
      setStatus("切换模式失败: " + (e?.message ?? e));
    } finally { ms.disabled = false; }
  };
  cs.onchange = () => {
    const v = cs.value;
    if (v === "new") { composerPendingNew = true; composerSyncUI(); return; }
    composerPendingNew = false;
    composerCtx = v === "none" ? "none" : "full";
    try { localStorage.setItem(CTX_KEY, composerCtx); } catch {}
    composerSyncUI();
  };
  const aps = $("composer-agent-preset");
  if (aps) {
    aps.value = composerAgentPreset;
    aps.onchange = () => {
      const v = aps.value;
      composerAgentPreset = Object.prototype.hasOwnProperty.call(AGENT_PRESET_LABELS, v) ? v : "standard";
      try { localStorage.setItem(AGENT_PRESET_KEY, composerAgentPreset); } catch {}
      composerSyncUI();
      if (typeof setStatus === "function") setStatus("下一条消息起使用 Agent 模式：" + (AGENT_PRESET_LABELS[composerAgentPreset] || composerAgentPreset));
    };
  }
}
initComposerControls();

