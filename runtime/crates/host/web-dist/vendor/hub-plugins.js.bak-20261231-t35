/* 扩展 → 插件（Magpie 模型插件）与 Skill 技能子页。
   封装为 IIFE，只暴露 window.RSI_HubPlugins，避免污染全局命名空间。
   所有写操作都走 Host HTTP API（后端再用 argv 调 magpie CLI，不经 shell）。 */
(() => {
  "use strict";

  function esc(v) {
    return String(v == null ? "" : v)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }

  function toast(text, isErr) {
    if (typeof window.RSI_toast === "function") window.RSI_toast(text, isErr);
  }

  async function apiJson(method, url, body) {
    const r = await fetch(url, {
      method,
      cache: "no-store",
      headers: body !== undefined ? { "content-type": "application/json" } : undefined,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const v = await r.json().catch(() => ({}));
    if (!r.ok && !(v && v.needConfirm)) {
      const msg = (v && v.error && v.error.message) || (v && v.message) || ("HTTP " + r.status);
      const err = new Error(msg);
      err.payload = v;
      throw err;
    }
    return v;
  }

  // ════════════════════ 插件（Magpie） ════════════════════

  const mp = {
    mounted: false,
    loading: false,
    busyAction: "",
    overview: null,
    loginTaskId: null,
    loginTimer: null,
    checkinLines: [],
    flash: "",
    flashErr: false,
    loginBoxes: new Map(),
    agBuilder: null,
    rootEl: null,
    overviewGen: 0,
  };

  function activeMpRoot() {
    return mp.rootEl && document.body.contains(mp.rootEl) ? mp.rootEl : null;
  }

  function ui() { return window.RSI_MagpieUI || null; }

  function notifyMagpieChanged(provider) {
    window.dispatchEvent(new CustomEvent("rsi:magpie-changed", { detail: { provider: provider || "", source: "hub" } }));
  }

  function netBadge(net, label) {
    const cls = net === "direct" ? "mp-badge mp-b-green" : (net === "proxy" ? "mp-badge mp-b-warn" : "mp-badge");
    return `<span class="${cls}">${esc(label || net || "")}</span>`;
  }

  function outcomeText(c) {
    if (!c) return "";
    const parts = [];
    parts.push(`${c.accounts} 个号`);
    if (c.claimed) parts.push(`成功 ${c.claimed}（+${Math.round(c.credits)} 积分）`);
    if (c.failed) parts.push(`失败 ${c.failed}`);
    if (c.ineligible) parts.push(`不适用 ${c.ineligible}`);
    if (c.captcha) parts.push(`待客户端领 ${c.captcha}`);
    return parts.join(" · ");
  }

  function renderQuotas(quotas) {
    if (!quotas || !quotas.length) return "";
    const rows = [];
    quotas.slice(0, 4).forEach((q) => {
      const ws = (q.windows || []).map((w) => {
        const d = w.display || (w.used != null && w.limit != null ? `${w.used}/${w.limit}` : w.name);
        return `<span class="mp-quota-chip" title="${esc(w.name)}${w.resetsAt ? " · 重置 " + esc(String(w.resetsAt).slice(0, 10)) : ""}">${esc(w.name || "额度")}: <b>${esc(d)}</b></span>`;
      }).join("");
      rows.push(`<div class="mp-quota-row"><span class="mp-quota-who">${esc(q.name || q.provider)}${q.plan ? " · " + esc(q.plan) : ""}${q.user ? " (" + esc(String(q.user).slice(0, 22)) + ")" : ""}</span>${ws}</div>`);
    });
    return `<div class="mp-quotas"><div class="mp-mini-label">账户额度（网关实时 + 本地缓存）</div>${rows.join("")}</div>`;
  }

  function renderCheckin(checkin, providers) {
    const blocks = [];
    (checkin || []).forEach((row) => {
      const c = row.summary || {};
      const samples = (c.samples || []).slice(0, 2).map((s) => `<div class="mp-ck-sample" title="${esc(s)}">${esc(s)}</div>`).join("");
      blocks.push(`<div class="mp-ck-line"><span class="mp-ck-prov">${esc(row.provider)}</span><span>${esc(outcomeText(c))}</span></div>${samples}`);
    });
    if (!blocks.length) {
      const canCheckin = (providers || []).some((p) => p.checkin);
      if (!canCheckin) return `<div class="mp-ck-none">该来源不通过每日签到领积分（看上方账户额度即可）。</div>`;
      return `<div class="mp-ck-none">今天还没有签到记录。可点顶部「立即签到全部」，或在 Magpie 设置里开启每日自动签到。</div>`;
    }
    return `<div class="mp-ck-wrap"><div class="mp-mini-label">今日签到状态</div>${blocks.join("")}</div>`;
  }

  function providerBlock(p) {
    const u = ui();
    const usableMs = (p.methods || []).filter((m) => m.usable !== false);
    const defIdx = u ? u.defaultMethodIndex(usableMs) : 0;
    const defM = usableMs[defIdx] || usableMs[0] || null;
    const hasWebOAuth = usableMs.some((m) => m.kind === "browser" || m.kind === "oauth");
    const methodSel = usableMs.length
      ? `<select class="mp-method-sel" data-mp-method-for="${esc(p.id)}" aria-label="登录方式">${usableMs.map((m, i) => `<option value="${esc(m.label)}" title="${esc(u ? m.label + "\n" + u.methodTip(m) : m.label)}" ${i === defIdx ? "selected" : ""}>${esc(u ? u.methodOptionLabel(m) : m.label)}</option>`).join("")}</select>`
      : "";
    const sample = (p.sampleModels || []).slice(0, 6).map((id) => `<code class="mp-model-chip" title="${esc(p.id)}/${esc(id)}">${u ? u.modelLogo(id, p.id, "mico mp-chip-ico") : ""}<span>${esc(id)}</span></code>`).join("");
    const logo = u ? u.providerLogo(p.id, p.icon || "", p.name || p.id, "vico mp-pico") : "";
    return `<div class="mp-prov-row" data-mp-prov-row="${esc(p.id)}">
      <div class="mp-prov-head">
        ${logo}
        <b>${esc(p.id)}</b><span class="mp-prov-name">${esc(p.name || "")}</span>
        <span class="mp-badge ${p.signedIn ? "mp-b-green" : "mp-b-dim"}">${p.signedIn ? "已登录" : "未登录/部分未登录"}</span>
        ${p.checkin ? '<span class="mp-badge">支持签到</span>' : ""}
        ${usableMs.length && !hasWebOAuth ? '<span class="mp-badge mp-b-warn" title="该渠道插件未提供浏览器网页 OAuth 登录；请选择本机客户端导入或粘贴 ptKey / API Key 方式">无网页登录</span>' : ""}
        <span class="mp-prov-meta">${p.modelCount || 0} 个声明模型（免费 ${p.freeModelCount || 0}）</span>
      </div>
      ${p.api ? `<div class="mp-prov-api">${esc(p.api)}</div>` : ""}
      ${sample ? `<div class="mp-model-samples">${sample}</div>` : ""}
      <div class="mp-prov-btns">
        ${methodSel}
        <button type="button" class="mp-btn mp-b-accent" data-mp-login="${esc(p.id)}" ${usableMs.length ? "" : "disabled"} title="${usableMs.length ? "在当前渠道下方卡片内完成登录（网页自动打开浏览器；密钥/本机导入按提示填写）" : "该 provider 未声明可用登录方式"}">登录 / 重登</button>
        <button type="button" class="mp-btn" data-mp-logout="${esc(p.id)}" title="调用 magpie plugin logout 清除该 provider 登录态">退出登录</button>
        ${!usableMs.length ? `<span class="mp-prov-tip">终端执行：<code>magpie plugin login ${esc(p.id)}</code></span>` : ""}
      </div>
      ${usableMs.length && defM ? `<div class="mp-prov-mtip" data-mp-mtip="${esc(p.id)}">${esc(u ? u.methodTip(defM) : "")}</div>` : ""}
      <div class="mp-lslot" data-mp-lslot="${esc(p.id)}"></div>
    </div>`;
  }

  function installedCard(it, curMap) {
    const cur = curMap[it.pkg] || null;
    const title = cur ? cur.title : it.pkg;
    const desc = cur ? cur.desc : "已安装的 Magpie 模型插件，提供下列 provider 供本地网关调用。";
    const note = cur ? cur.note : "";
    const net = cur ? netBadge(cur.network, cur.networkLabel) : "";
    const specDisabled = it.enabled ? "" : " mp-card-off";
    const firstProv = (it.providers || [])[0] || {};
    const cardLogo = ui() ? ui().pluginLogo(it.pkg, firstProv.id, firstProv.icon || "", title, "vico mp-card-logo-i") : "";
    const provSummary = (it.providers || []).map((p) => esc(p.id)).join("、") || (it.providerIds || []).map(esc).join("、") || "（未提供 provider）";
    const moreProv = (it.providers || []).length > 1 || !(it.providers || []).length
      ? `<details class="mp-provs"><summary>查看各 provider 与模型明细（${(it.providers || []).length || (it.providerIds || []).length} 个）</summary>${(it.providers || []).map(providerBlock).join("") || `<div class="mp-prov-tip">关联渠道：${provSummary}</div>`}</details>`
      : `<div class="mp-provs">${(it.providers || []).map(providerBlock).join("")}</div>`;
    return `<div class="mp-card${specDisabled}" data-mp-card="${esc(it.pkg)}">
      <div class="mp-card-top">
        <div class="mp-card-title">${cardLogo}<span>${esc(title)}</span></div>
        <span class="mp-badge ${it.enabled ? "mp-b-green" : "mp-b-dim"}">${it.enabled ? "已启用" : "已停用"}</span>
        ${net}
        ${cur && cur.checkinLabel ? `<span class="mp-badge mp-b-info">${esc(cur.checkinLabel)}</span>` : ""}
        <span class="mp-badge ${it.anySignedIn ? "mp-b-green" : "mp-b-warn"}">${it.anySignedIn ? "有已登录账号" : "未登录"}</span>
      </div>
      <div class="mp-pkg">${esc(it.spec)}</div>
      <p class="mp-desc">${esc(desc)}</p>
      ${it.providers && it.providers.length ? `<div class="mp-chan-line">渠道：${(it.providers || []).map((p) => `<code>${esc(p.id)}</code>`).join(" · ")}　|　插件声明模型 <b>${it.modelsCount}</b> 个（其中免费标记 ${it.freeModelCount} 个）</div>` : `<div class="mp-chan-line">声明渠道：${esc(provSummary)}</div>`}
      ${note ? `<div class="mp-note">${esc(note)}</div>` : ""}
      ${it.pkg === "@magpie-community/opencode-zcode-auth" ? `<div class="mp-note mp-note-zcode">ZCode 提示：Gift 礼包（如 Start Plan）需到 ZCode 客户端手动领取，插件因阿里云验证码只展示待领清单不强领；只有 API Key、无 ZCode session 的号不支持领取与 -Trial 免费模型。</div>` : ""}
      <div class="mp-card-cols">
        <div class="mp-col-left">${renderCheckin(it.checkin, it.providers)}${renderQuotas(it.quotas)}</div>
      </div>
      ${moreProv}
      <div class="mp-card-actions">
        <button type="button" class="mp-btn" data-mp-act="${it.enabled ? "off" : "on"}" data-mp-name="${esc(it.pkg)}">${it.enabled ? "停用" : "启用"}</button>
        <button type="button" class="mp-btn mp-b-danger" data-mp-act="rm" data-mp-name="${esc(it.pkg)}">卸载</button>
      </div>
    </div>`;
  }

  function curatedCard(c) {
    const cLogo = ui() ? ui().pluginLogo(c.pkg, "", "", c.title, "vico mp-card-logo-i") : "";
    return `<div class="mp-card mp-cur-card">
      <div class="mp-card-top">
        <div class="mp-card-title">${cLogo}<span>${esc(c.title)}</span></div>
        ${netBadge(c.network, c.networkLabel)}
      </div>
      <div class="mp-pkg">${esc(c.pkg)}</div>
      <div style="margin:6px 0"><span class="mp-badge mp-b-info">${esc(c.checkinLabel)}</span></div>
      <p class="mp-desc">${esc(c.desc)}</p>
      <div class="mp-note">${esc(c.note)}</div>
      <div class="mp-card-actions">
        <button type="button" class="mp-btn mp-b-accent" data-mp-install="${esc(c.pkg)}">安装到本地网关</button>
      </div>
    </div>`;
  }

  function renderMpLists(root) {
    const data = mp.overview;
    if (!data) return;
    const curMap = {};
    (data.catalog || []).forEach((c) => { curMap[c.pkg] = c; });
    const inst = data.installed || [];
    const instPkgs = new Set(inst.map((i) => i.pkg));
    const notInst = (data.catalog || []).filter((c) => !instPkgs.has(c.pkg));

    const gw = data.gateway || {};
    const gwBox = root.querySelector("[data-mp-gw-summary]");
    if (gwBox) {
      const stateHtml = gw.up
        ? `<span class="mp-badge mp-b-green">网关运行中 · 当前 /v1/models 共 ${gw.modelCount != null ? esc(gw.modelCount) : "?"} 个模型</span>`
        : `<span class="mp-badge ${gw.configured ? "mp-b-warn" : ""}">${gw.configured ? "本地网关未运行" : "当前未配本地网关 base_url"}</span>`;
      gwBox.innerHTML = `${stateHtml}<span class="mp-gw-base">${gw.baseUrl ? esc(gw.baseUrl) + "（当前 provider: " + esc(gw.provider || "") + "）" : "未检测到本机回环 base_url"}</span>`;
    }
    const gwBtns = root.querySelector("[data-mp-gw-actions]");
    if (gwBtns) {
      gwBtns.innerHTML =
        (gw.configured && !gw.up ? `<button type="button" class="mp-btn mp-b-accent" data-mp-gw="start">启动本地网关</button>` : "") +
        (gw.up ? `<button type="button" class="mp-btn" data-mp-gw="restart" title="会短暂中断本地网关请求几秒，让网关重新加载插件">重启本地网关（热加载兜底）</button>` : "") +
        `<button type="button" class="mp-btn" data-mp-refresh="1" ${mp.loading || mp.busyAction ? "disabled" : ""}>刷新列表</button>`;
    }

    const listBox = root.querySelector("[data-mp-installed]");
    if (listBox) {
      if (mp.loading && !data) {
        listBox.innerHTML = `<div class="mp-empty">正在读取已装插件…</div>`;
      } else {
        const headNote = data.listError ? `<div class="mp-note mp-note-err">读取 magpie plugin list 提示：${esc(data.listError)}（已用本地 plugins.json 兜底展示）</div>` : "";
        listBox.innerHTML = headNote + (inst.length
          ? inst.map((it) => installedCard(it, curMap)).join("")
          : `<div class="mp-empty">还没装任何模型插件。下方精选目录可一键安装（比如 ZCode / 魔搭 / WorkBuddy）。</div>`);
      }
    }
    const curBox = root.querySelector("[data-mp-curated]");
    if (curBox) {
      curBox.innerHTML = notInst.length
        ? notInst.map(curatedCard).join("")
        : `<div class="mp-empty">精选目录里的插件都已安装了。想装其它渠道可在上方填包名自定义安装。</div>`;
    }
    const countEl = root.querySelector("[data-mp-inst-count]");
    if (countEl) countEl.textContent = `${inst.length} 个已装 · ${notInst.length} 个可装`;

    const flashBox = root.querySelector("[data-mp-flash]");
    if (flashBox) {
      flashBox.hidden = !mp.flash;
      flashBox.className = "mp-flash" + (mp.flashErr ? " err" : "");
      flashBox.textContent = mp.flash || "";
    }
    const ckBox = root.querySelector("[data-mp-checkin-out]");
    if (ckBox) {
      ckBox.hidden = !mp.checkinLines.length;
      ckBox.textContent = mp.checkinLines.join("\n");
    }
    // 把缓存的登录面板 DOM 挂回对应渠道卡片的槽位（innerHTML 重绘不丢正在输入的内容）。
    for (const [pid, lbox] of mp.loginBoxes.entries()) {
      const slot = root.querySelector(`[data-mp-lslot="${CSS.escape(pid)}"]`);
      if (slot && lbox.el.parentNode !== slot) slot.appendChild(lbox.el);
    }
  }

  function renderLoginBanner(root) {
    // 顶部横幅保留 DOM 兼容（CSS 契约要求保留 [hidden] 规则），实际登录状态直接显示在各渠道卡片内。
    const box = root.querySelector("[data-mp-login-banner]");
    if (box) { box.hidden = true; box.innerHTML = ""; }
  }

  function getHubLoginBox(root, provider) {
    if (mp.loginBoxes.has(provider)) return mp.loginBoxes.get(provider);
    if (!ui()) return null;
    const lbox = ui().createLoginBox({
      provider,
      label: provider,
      onSettled: (st) => {
        if (st.status === "done") {
          toast(`${provider} 登录成功，正在刷新插件与模型目录…`);
          apiJson("POST", "/api/magpie-plugins/action", { action: "refresh_models" }).catch(() => {});
          if (typeof window.autoSyncModels === "function") {
            try { window.autoSyncModels().catch(() => {}); } catch (_) {}
          }
        }
        notifyMagpieChanged(provider);
        if (mp.mounted && document.body.contains(root)) loadOverview(root, true);
      },
    });
    mp.loginBoxes.set(provider, lbox);
    return lbox;
  }

  async function startLogin(root, provider) {
    if (mp.busyAction) return toast("正有安装/卸载操作在进行，请稍候", true);
    if (!ui()) return toast("登录组件未加载，请刷新页面", true);
    const sel = root.querySelector(`[data-mp-method-for="${CSS.escape(provider)}"]`);
    let method = sel && sel.value ? sel.value : undefined;
    let mObj = null;
    for (const it of ((mp.overview && mp.overview.installed) || [])) {
      const p = (it.providers || []).find((x) => x.id === provider);
      if (p && Array.isArray(p.methods)) {
        mObj = p.methods.find((m) => m.label === method) || ui().defaultMethod(p.methods);
        break;
      }
    }
    if (!method && mObj) method = mObj.label;
    const lbox = getHubLoginBox(root, provider);
    // 若卡片是折叠 details 包着的，先帮用户展开，让登录框看得见
    const rowEl = root.querySelector(`[data-mp-prov-row="${CSS.escape(provider)}"]`);
    if (rowEl) {
      let anc = rowEl.parentElement;
      while (anc && anc !== root) {
        if (anc.tagName === "DETAILS") anc.open = true;
        anc = anc.parentElement;
      }
    }
    try {
      await lbox.start(method);
      const slot = root.querySelector(`[data-mp-lslot="${CSS.escape(provider)}"]`);
      if (slot) slot.appendChild(lbox.el);
      if (lbox.el.scrollIntoView) lbox.el.scrollIntoView({ behavior: "smooth", block: "nearest" });
      const tip = (mObj && mObj.kind === "local-import") ? "正在读取本机客户端登录态（此方式不弹网页，结果会直接显示在渠道卡片内）"
        : (mObj && mObj.kind === "api") ? "已启动密钥登录（不弹网页），请在渠道卡片内按提示依次填入内容"
        : "已启动网页登录：会自动打开系统浏览器；若未弹出，点卡片内「在系统浏览器打开登录页」按钮";
      toast(`${provider}：${tip}`);
    } catch (e) {
      toast(e.message, true);
      mp.flash = "登录启动失败：" + e.message;
      mp.flashErr = true;
      renderMpLists(root);
    }
  }

  async function doAction(root, payload, label) {
    if (mp.busyAction) { toast("上一个操作还没完成，请稍候", true); return; }
    mp.busyAction = label || payload.action;
    mp.flash = `${label || payload.action} 进行中，请稍候（npm 安装可能需要几十秒）…`;
    mp.flashErr = false;
    renderMpLists(root);
    try {
      const v = await apiJson("POST", "/api/magpie-plugins/action", payload);
      if (v.needConfirm) {
        const okGo = window.confirm(v.message || "该包不在精选目录中，确认安装吗？");
        mp.busyAction = "";
        mp.flash = "";
        renderMpLists(root);
        if (okGo) {
          return doAction(root, Object.assign({}, payload, { confirmRisk: true }), label);
        }
        return;
      }
      if (!v.ok) {
        mp.flash = `${label || payload.action} 失败：${v.message || "未知原因"}`;
        mp.flashErr = true;
        toast(mp.flash, true);
      } else {
        let extra = "";
        if (v.modelsRefresh && v.modelsRefresh.count) extra = `；已刷新模型目录（当前 ${v.modelsRefresh.count} 个模型）`;
        mp.flash = `${label || payload.action} 成功${extra}`;
        if (payload.action === "add" || payload.action === "rm") {
          mp.flash += "。若本地网关模型列表暂未出现新渠道，点右上角「重启本地网关」即可加载。";
        }
        mp.flashErr = false;
        toast(`${label || payload.action} 成功${extra}`);
        if (payload.action === "add") {
          toast("插件已装好：直接在上方新渠道卡片点「登录 / 重登」，或到「设置 → 本地网关」登录（两边自动同步）");
        }
        notifyMagpieChanged("");
        if (typeof window.autoSyncModels === "function") {
          try { window.autoSyncModels().catch(() => {}); } catch (_) {}
        }
      }
    } catch (e) {
      mp.flash = `${label || payload.action} 请求失败：${e.message}`;
      mp.flashErr = true;
      toast(mp.flash, true);
    } finally {
      mp.busyAction = "";
      if (mp.mounted && document.body.contains(root)) {
        renderMpLists(root);
        await loadOverview(root, true);
      }
    }
  }

  async function loadOverview(root, force) {
    if (mp.loading) {
      // 面板可能在请求进行中重挂载：立即用缓存画一次，等当前请求结束后统一画到最新挂载根
      if (mp.overview) renderMpLists(activeMpRoot() || root);
      return;
    }
    mp.loading = true;
    const gen = ++mp.overviewGen;
    renderMpLists(activeMpRoot() || root);
    try {
      const v = await apiJson("GET", "/api/magpie-plugins" + (force ? "?refresh=1" : ""));
      // overview 是全局缓存，不因旧 DOM 根被替换而丢弃；只有最新一代请求才覆盖
      if (gen === mp.overviewGen) {
        mp.overview = v;
        if (!v.ok && v.error && !v.magpieFound) {
          mp.flash = v.error;
          mp.flashErr = true;
        }
      }
    } catch (e) {
      if (gen === mp.overviewGen) {
        mp.flash = "加载插件列表失败：" + e.message;
        mp.flashErr = true;
      }
    } finally {
      mp.loading = false;
      const target = activeMpRoot();
      if (target && mp.overview) renderMpLists(target);
    }
  }

  async function renderPlugins(mount) {
    mp.mounted = true;
    mount.innerHTML = "";
    const root = document.createElement("div");
    root.className = "mp-pane";
    root.innerHTML = `
      <div class="mp-topbar">
        <div class="mp-gw-info">
          <div class="mp-gw-row" data-mp-gw-summary><span class="mp-empty">正在检查本地网关…</span></div>
          <div class="mp-gw-hint">插件装在 Magpie 用户目录，不增加 rsi-agent 安装包体积；装卸后自动刷新本地网关模型目录，不用可卸载或停用。是否用本地网关模型由「设置 → 大模型 → 本地网关」的模型选择决定。</div>
        </div>
        <div class="mp-gw-actions">
          <div data-mp-gw-actions class="mp-btn-row"></div>
          <button type="button" class="mp-btn" data-mp-checkin="1" title="执行 magpie accounts checkin，对所有支持签到的账号立即签到">立即签到全部</button>
        </div>
      </div>
      <div class="mp-flash" data-mp-flash hidden></div>
      <pre class="mp-ck-out" data-mp-checkin-out hidden></pre>
      <div data-mp-login-banner hidden></div>

      <div class="mp-install-bar">
        <input type="text" class="mp-custom-input" placeholder="自定义 npm 包名或社区短名，如 @magpie-community/opencode-zcode-auth / zcode" data-mp-custom-input>
        <button type="button" class="mp-btn mp-b-accent" data-mp-custom-add="1">自定义安装</button>
        <button type="button" class="mp-btn" data-mp-update-all="1" title="运行 magpie plugin update 更新所有已装插件">更新全部插件</button>
        <span class="mp-inst-count" data-mp-inst-count></span>
      </div>

      <h3 class="mp-sec-h">已安装插件 <small>停用可临时下掉某来源，卸载则彻底移除插件包</small></h3>
      <div class="mp-grid" data-mp-installed><div class="mp-empty">正在加载插件列表（首次约需 2~10 秒）…</div></div>

      <h3 class="mp-sec-h">精选推荐（未安装） <small>2026-12-28 实测口径；额度与风控限制已如实标出</small></h3>
      <div class="mp-grid" data-mp-curated></div>

      <h3 class="mp-sec-h">自定义 Auto 路由组 <small>搜索模型 → 勾选各平台模型 → 自由取名（如 deepseek-4.1-flash）→ 后台跨平台自动路由</small></h3>
      <div class="mp-ag-panel" data-mp-autobuilder></div>
    `;
    mount.appendChild(root);
    if (ui()) {
      if (!mp.agBuilder) {
        const holder = document.createElement("div");
        mp.agBuilder = ui().createAutoGroupBuilder(holder, {
          showGroupList: true,
          onCreated: async (publicId) => {
            if (typeof window.autoSyncModels === "function") {
              try { await window.autoSyncModels(publicId); } catch (_) {}
            }
            if (typeof window.RSI_PICK_MODEL === "function") window.RSI_PICK_MODEL(publicId);
            toast(`已创建路由组 ${publicId} 并设为当前模型选择（在「设置 → 大模型」点保存后长期生效）`);
          },
          onPick: (id) => {
            if (typeof window.RSI_PICK_MODEL === "function") window.RSI_PICK_MODEL(id);
            toast(`已把模型选择切到 ${id}（在「设置 → 大模型」点保存后长期生效）`);
          },
        });
        mp.agBuilderRoot = holder.firstElementChild;
      }
      const agSlot = root.querySelector("[data-mp-autobuilder]");
      if (agSlot && mp.agBuilderRoot) agSlot.appendChild(mp.agBuilderRoot);
    }

    root.addEventListener("change", (e) => {
      const t = e.target;
      if (!t || !t.getAttribute || t.getAttribute("data-mp-method-for") === null) return;
      const pid = t.getAttribute("data-mp-method-for");
      const mtip = root.querySelector(`[data-mp-mtip="${CSS.escape(pid)}"]`);
      if (!mtip || !ui()) return;
      for (const it of ((mp.overview && mp.overview.installed) || [])) {
        const p = (it.providers || []).find((x) => x.id === pid);
        if (p) {
          const m = (p.methods || []).find((x) => x.label === t.value) || ui().defaultMethod(p.methods);
          mtip.textContent = ui().methodTip(m);
          break;
        }
      }
    });

    root.addEventListener("click", async (e) => {
      const t = e.target.closest("button");
      if (!t || t.disabled) return;
      const gwBtn = t.getAttribute("data-mp-gw");
      if (gwBtn === "start") {
        t.disabled = true; t.textContent = "启动中…";
        try {
          const r = await apiJson("POST", "/api/upstream/start");
          toast(r && r.up ? "本地网关已启动" : "已发起启动，网关尚未就绪，请稍后再刷新", !(r && r.up));
        } catch (err) { toast("启动失败：" + err.message, true); }
        loadOverview(root, false);
        return;
      }
      if (gwBtn === "restart") {
        if (!window.confirm("重启本地网关会中断正在通过本地网关跑的几秒模型请求（重启完成后恢复），用于让网关重新加载刚装卸的插件。确认重启吗？")) return;
        doAction(root, { action: "restart_gateway" }, "重启本地网关");
        return;
      }
      if (t.getAttribute("data-mp-refresh")) { loadOverview(root, true); return; }
      if (t.getAttribute("data-mp-checkin")) {
        mp.flash = "正在对全部账号执行每日签到（账号多时需要几十秒）…";
        mp.flashErr = false;
        renderMpLists(root);
        try {
          const v = await apiJson("POST", "/api/magpie-plugins/action", { action: "checkin" });
          mp.checkinLines = Array.isArray(v.lines) ? v.lines : [];
          mp.flash = v.ok ? "签到流程执行完成（逐号结果见下方日志框与各卡片今日状态）" : "签到流程未完全成功（详见输出与下方逐号状态）";
          mp.flashErr = !v.ok;
        } catch (err) {
          mp.flash = "签到请求失败：" + err.message;
          mp.flashErr = true;
        }
        renderMpLists(root);
        await loadOverview(root, true);
        return;
      }
      if (t.getAttribute("data-mp-update-all")) {
        if (window.confirm("将更新所有已安装的 Magpie 插件到最新版，期间可能需要几十秒。继续吗？")) {
          doAction(root, { action: "update" }, "更新全部插件");
        }
        return;
      }
      if (t.getAttribute("data-mp-custom-add")) {
        const inp = root.querySelector("[data-mp-custom-input]");
        const val = (inp && inp.value || "").trim();
        if (!val) { toast("请先输入 npm 包名", true); return; }
        doAction(root, { action: "add", name: val }, `安装 ${val}`);
        return;
      }
      if (t.getAttribute("data-mp-install")) {
        doAction(root, { action: "add", name: t.getAttribute("data-mp-install") }, "安装插件");
        return;
      }
      const act = t.getAttribute("data-mp-act");
      if (act) {
        const name = t.getAttribute("data-mp-name");
        if (act === "rm" && !window.confirm(`确认卸载插件「${name}」吗？卸载后它提供的模型渠道会从本地网关移除（已存的登录态文件默认保留）。`)) return;
        doAction(root, { action: act, name }, ({ add: "安装", rm: "卸载", on: "启用", off: "停用" }[act] || act));
        return;
      }
      const loginProv = t.getAttribute("data-mp-login");
      if (loginProv) { startLogin(root, loginProv); return; }
      const logoutProv = t.getAttribute("data-mp-logout");
      if (logoutProv) {
        if (!window.confirm(`确认清除「${logoutProv}」的登录态吗？清除后该渠道在重新登录前可能无法调用模型或签到。`)) return;
        doAction(root, { action: "logout", provider: logoutProv }, `退出 ${logoutProv} 登录`);
        return;
      }
      if (t.getAttribute("data-mp-login-close")) {
        renderLoginBanner(root);
      }
    });

    mp.rootEl = root;
    if (mp.overview) renderMpLists(root);
    loadOverview(root, false);
    return () => {
      if (mp.rootEl === root) {
        mp.rootEl = null;
        mp.mounted = false;
      }
      if (mp.loginTimer) { clearInterval(mp.loginTimer); mp.loginTimer = null; }
    };
  }

  // ════════════════════ Skill 技能 ════════════════════

  const sk = {
    rows: [],
    catalog: null,
    catalogLoading: false,
    editorName: null, // null=关闭, ""=新建, 其它=正在编辑的技能名
    editorContent: "",
    busy: false,
    msg: "",
  };

  async function renderSkills(mount) {
    mount.innerHTML = "";
    const root = document.createElement("div");
    root.className = "mp-pane sk-pane";
    mount.appendChild(root);

    async function loadSkills() {
      try {
        const v = await apiJson("GET", "/api/skills");
        sk.rows = Array.isArray(v.skills) ? v.skills : [];
      } catch (e) {
        sk.msg = "技能列表加载失败：" + e.message;
      }
      draw();
    }

    async function loadCatalog(force) {
      if (sk.catalogLoading) return;
      if (sk.catalog && !force) return;
      sk.catalogLoading = true;
      draw();
      try {
        const v = await apiJson("GET", "/api/skills/catalog");
        sk.catalog = Array.isArray(v.skills) ? v.skills : [];
      } catch (e) {
        sk.msg = "技能仓库清单拉取失败（访问 GitHub 可能需稳定网络）：" + e.message;
      } finally {
        sk.catalogLoading = false;
        draw();
      }
    }

    async function openEditor(name) {
      sk.editorName = name;
      if (!name) {
        sk.editorContent = "---\nname: my-skill\ndescription: 一句话说明这个技能什么时候触发\n---\n\n# 技能正文\n\n在这里写具体步骤、判断标准和输出格式。\n";
        draw();
        return;
      }
      try {
        const v = await apiJson("GET", "/api/skills/" + encodeURIComponent(name));
        sk.editorContent = v.content || "";
      } catch (e) {
        sk.msg = "读取技能失败：" + e.message;
        sk.editorName = null;
      }
      draw();
    }

    function draw() {
      const installedNames = new Set(sk.rows.map((s) => s.name));
      const q = ((root.querySelector("[data-sk-filter]") || {}).value || "").toLowerCase().trim();
      let editorHtml = "";
      if (sk.editorName !== null) {
        const isNew = sk.editorName === "";
        editorHtml = `<div class="mp-card sk-editor">
          <div class="mp-card-title">${isNew ? "新建 Skill 技能" : "编辑技能：" + esc(sk.editorName)}</div>
          <p class="mp-desc">SKILL.md 需以 frontmatter（<code>---</code> 包裹的 <code>name:</code> / <code>description:</code>）开头；保存到用户技能目录，下一轮对话生效。编辑出厂技能保存后会自动转为用户副本。</p>
          <div class="mp-install-bar">
            <input type="text" class="mp-custom-input" placeholder="技能目录名（字母数字/_/-）" data-sk-name value="${isNew ? "my-skill" : esc(sk.editorName)}" ${isNew ? "" : "readonly"}>
            <button type="button" class="mp-btn mp-b-accent" data-sk-save="1">保存技能</button>
            <button type="button" class="mp-btn" data-sk-close-editor="1">关闭</button>
            <span class="mp-msg">${esc(sk.msg)}</span>
          </div>
          <textarea class="sk-textarea" data-sk-content spellcheck="false">${esc(sk.editorContent)}</textarea>
        </div>`;
      }

      const instHtml = sk.rows.length ? sk.rows.map((s) => {
        const isPreset = s.origin === "preset";
        const tools = Array.isArray(s.tools_detail) ? s.tools_detail : [];
        const toolRows = tools.length ? `<div class="sk-tools">${tools.map((t) => `<label class="sk-tool"><input type="checkbox" data-sk-tool="${esc(t.name)}" ${t.enabled ? "checked" : ""}> <span>${esc(t.name)}</span><small>${esc(t.description || "")}</small></label>`).join("")}</div>` : "";
        return `<div class="mp-card">
          <div class="mp-card-top">
            <div class="mp-card-title">${esc(s.name)}</div>
            <span class="mp-badge ${isPreset ? "" : "mp-b-green"}">${isPreset ? "内置技能" : "用户技能"}</span>
          </div>
          <p class="mp-desc">${esc(s.description || "（无描述）")}</p>
          ${toolRows}
          <div class="mp-card-actions">
            <button type="button" class="mp-btn" data-sk-edit="${esc(s.name)}">查看 / 编辑 SKILL.md</button>
            ${!isPreset ? `<button type="button" class="mp-btn mp-b-danger" data-sk-del="${esc(s.name)}">删除</button>` : ""}
          </div>
        </div>`;
      }).join("") : `<div class="mp-empty">暂无已装技能（或正在加载）</div>`;

      let catalogHtml = "";
      if (sk.catalogLoading) {
        catalogHtml = `<div class="mp-empty">正在从技能总仓库拉取清单（访问 GitHub，约 5~15 秒）…</div>`;
      } else if (Array.isArray(sk.catalog)) {
        const filtered = sk.catalog.filter((r) => !q || String(r.name || "").toLowerCase().includes(q) || String(r.description || "").toLowerCase().includes(q));
        const rows = filtered.slice(0, 120).map((r) => {
          const stLabel = r.state === "missing" ? "可安装" : (r.state === "differs" ? "本地已改" : "已安装");
          const stCls = r.state === "missing" ? "mp-b-info" : (r.state === "differs" ? "mp-b-warn" : "mp-b-green");
          const btnLabel = r.state === "missing" ? "安装" : "覆盖重装";
          return `<div class="mp-card">
            <div class="mp-card-top"><div class="mp-card-title">${esc(r.name)}</div><span class="mp-badge ${stCls}">${stLabel}</span></div>
            <p class="mp-desc">${esc(r.description || "")}</p>
            <div class="mp-card-actions"><button type="button" class="mp-btn ${r.state === "missing" ? "mp-b-accent" : ""}" data-sk-install="${esc(r.name)}" data-sk-state="${esc(r.state || "")}" ${installedNames.has(r.name) && r.state === "missing" ? "disabled" : ""}>${btnLabel}</button></div>
          </div>`;
        });
        catalogHtml = rows.length ? rows.join("") : `<div class="mp-empty">没有匹配「${esc(q)}」的仓库技能</div>`;
      }

      root.innerHTML = `
        <div class="mp-topbar">
          <div class="mp-gw-info">
            <b>Skill 技能扩展</b>
            <div class="mp-gw-hint">技能是教 Agent 固定流程与判断标准的方法包（SKILL.md），装在 rsi-agent 用户技能目录，下一轮对话生效；与上面的 Magpie 模型插件互不冲突。</div>
          </div>
          <div class="mp-btn-row">
            <button type="button" class="mp-btn mp-b-accent" data-sk-new="1">新建技能</button>
            <button type="button" class="mp-btn" data-sk-refresh="1">刷新已装</button>
            <button type="button" class="mp-btn" data-sk-catalog="1">${sk.catalog ? "重新拉仓库清单" : "浏览技能总仓库"}</button>
          </div>
        </div>
        ${sk.msg ? `<div class="mp-flash">${esc(sk.msg)}</div>` : ""}
        ${editorHtml}
        <h3 class="mp-sec-h">已安装技能（${sk.rows.length}） <small>配套工具开关直接改 Agent 工具白名单</small></h3>
        <div class="mp-grid">${instHtml}</div>
        <h3 class="mp-sec-h">技能总仓库（zh2673-git/skills） <small>按文件树哈希校验安装，来源可靠</small></h3>
        ${sk.catalog !== null ? `<div class="mp-install-bar"><input type="text" class="mp-custom-input" placeholder="过滤技能名或描述…" data-sk-filter value="${esc(q)}"><span class="mp-inst-count">显示前 120 条匹配项</span></div>` : ""}
        <div class="mp-grid">${catalogHtml || `<div class="mp-empty">点击上方「浏览技能总仓库」加载可安装技能（首次需访问 GitHub 约 5~15 秒）。</div>`}</div>
      `;
    }

    root.addEventListener("input", (e) => {
      if (e.target.matches("[data-sk-filter]")) {
        clearTimeout(sk._t);
        sk._t = setTimeout(draw, 200);
      }
      if (e.target.matches("[data-sk-content]")) sk.editorContent = e.target.value;
      if (e.target.matches("[data-sk-name]")) sk._newName = e.target.value;
    });

    root.addEventListener("click", async (e) => {
      const t = e.target.closest("button");
      if (!t || t.disabled) return;
      sk.msg = "";
      if (t.getAttribute("data-sk-new") !== null) { openEditor(""); return; }
      if (t.getAttribute("data-sk-refresh") !== null) { await loadSkills(); return; }
      if (t.getAttribute("data-sk-catalog") !== null) { await loadCatalog(sk.catalog !== null); return; }
      if (t.getAttribute("data-sk-close-editor") !== null) { sk.editorName = null; draw(); return; }
      const editName = t.getAttribute("data-sk-edit");
      if (editName) { openEditor(editName); return; }

      if (t.getAttribute("data-sk-save") !== null) {
        const nameEl = root.querySelector("[data-sk-name]");
        const name = ((sk.editorName || (nameEl && nameEl.value) || "") + "").trim();
        if (!/^[A-Za-z0-9_-]{1,64}$/.test(name)) { sk.msg = "技能名只能包含字母、数字、下划线、短横线（1~64 位）"; draw(); return; }
        t.disabled = true;
        try {
          await apiJson("PUT", "/api/skills/" + encodeURIComponent(name), { content: sk.editorContent });
          sk.msg = `技能 ${name} 已保存（下一轮对话可见）`;
          sk.editorName = null;
          await loadSkills();
        } catch (err) {
          sk.msg = "保存失败：" + err.message;
          draw();
        }
        return;
      }

      const delName = t.getAttribute("data-sk-del");
      if (delName) {
        if (!window.confirm(`确认删除用户技能「${delName}」吗？此操作会删除其 SKILL.md 目录，不可恢复。`)) return;
        try {
          await apiJson("DELETE", "/api/skills/" + encodeURIComponent(delName));
          sk.msg = `已删除技能 ${delName}`;
        } catch (err) { sk.msg = "删除失败：" + err.message; }
        await loadSkills();
        return;
      }

      const instName = t.getAttribute("data-sk-install");
      if (instName) {
        const state = t.getAttribute("data-sk-state");
        if (state === "differs" && !window.confirm(`技能「${instName}」本地内容与仓库不同，覆盖重装会用仓库版本替换本地修改。确认继续？`)) return;
        t.disabled = true; t.textContent = "安装中…";
        try {
          await apiJson("POST", "/api/skills/install", { name: instName });
          sk.msg = `${instName} 安装完成（下一轮对话生效）`;
          toast(sk.msg);
        } catch (err) { sk.msg = "安装失败：" + err.message; toast(sk.msg, true); }
        await loadSkills();
        return;
      }
    });

    root.addEventListener("change", async (e) => {
      const cb = e.target.closest("input[data-sk-tool]");
      if (!cb) return;
      const tname = cb.getAttribute("data-sk-tool");
      const want = cb.checked;
      try {
        const c = await apiJson("GET", "/api/config");
        const conf = c.config || {};
        const set = new Set((conf.tools || []).filter((x) => x.enabled).map((x) => x.name));
        if (want) set.add(tname); else set.delete(tname);
        await apiJson("PUT", "/api/config", { tools: { enabled: Array.from(set) } });
        toast(want ? `已启用配套工具 ${tname}` : `已停用配套工具 ${tname}`);
      } catch (err) {
        cb.checked = !want;
        toast("工具启停失败：" + err.message, true);
      }
    });

    sk.editorName = null;
    sk.msg = "";
    draw();
    await loadSkills();
  }

  window.RSI_HubPlugins = { renderPlugins, renderSkills };
})();
