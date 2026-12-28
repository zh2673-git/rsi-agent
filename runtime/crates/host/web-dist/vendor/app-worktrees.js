/* Git worktree 全生命周期管理前端（Orca 风格）。IIFE 包裹，无全局词法泄漏。 */
(() => {
  "use strict";

  const esc = (s) =>
    String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");

  const BRANCH_SVG =
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><path d="M6 8.5v7M18 8.5c0 4.5-12 4-12 7"/></svg>';
  const HEAD_ICON_SVG =
    '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3v12"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/></svg>';

  const curSid = () => {
    try { if (typeof session === "string" && session) return session; } catch (_) {}
    return "main";
  };
  void curSid;

  function toast(msg, isErr) {
    if (typeof window.RSI_toast === "function") {
      try { window.RSI_toast(msg, !!isErr); return; } catch (_) {}
    }
    try {
      const d = document.createElement("div");
      d.textContent = String(msg || "");
      d.style.cssText = "position:fixed;right:20px;bottom:80px;z-index:13000;padding:9px 14px;border-radius:8px;background:var(--paper,#fbfaf8);border:1px solid var(--border);color:" + (isErr ? "var(--err,#c94f4f)" : "var(--text,#26251e)") + ";box-shadow:0 8px 28px rgba(0,0,0,.14);font-size:12px;max-width:360px;";
      document.body.appendChild(d);
      setTimeout(() => { try { d.remove(); } catch (_) {} }, isErr ? 6000 : 3600);
    } catch (_) {}
  }

  function errMsg(data, status) {
    if (data && data.error && data.error.message) return String(data.error.message);
    if (data && typeof data.message === "string" && data.message) return data.message;
    return "请求失败（HTTP " + status + "）";
  }

  async function api(path, method, bodyObj) {
    const opt = { method: method || "GET", cache: "no-store", headers: { "Content-Type": "application/json" } };
    if ((method || "GET") !== "GET") opt.body = JSON.stringify(bodyObj || {});
    let resp;
    try {
      resp = await fetch(path, opt);
    } catch (e) {
      return { status: 0, ok: false, data: { ok: false, error: { message: "网络请求失败：" + (e && e.message ? e.message : e) } } };
    }
    let data = {};
    try { data = await resp.json(); } catch (_) {}
    return { status: resp.status, ok: resp.ok && (!data || data.ok !== false), data: data || {} };
  }

  async function copyText(text) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.cssText = "position:fixed;left:-9999px;top:-9999px;";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch (_) { return false; }
  }

  const state = {
    open: false,
    repo: "",
    data: null,
    loading: false,
    showArchived: false,
    showCreate: false,
    cardBusy: {},
    creating: false,
    browsing: false,
    error: "",
    notice: "",
    detailDiff: null, // {path, branch, base, loading, error, stat, diff, branch_stat, untracked, truncated}
    lastOpened: null, // {branch, name, port, url, reused}
    confirm: null, // {type:"remove"|"merge", wt, delBranch:false, forceRm:false, unmerged:null, removeErr:"", busy:false}
    visible: [],
  };

  let rootEl = null;
  let repoInput = null;
  let listWrap = null;
  let detailWrap = null;
  let metaLine = null;
  let createSection = null;
  let createForm = null;
  let errBar = null;
  let noticeBar = null;
  let confirmEl = null;

  function ensureRoot() {
    if (rootEl && document.body.contains(rootEl)) return;
    rootEl = document.createElement("div");
    rootEl.className = "wt-root";
    rootEl.hidden = true;
    rootEl.innerHTML =
      '<div class="wt-backdrop" data-wt-backdrop="1"></div>' +
      '<div class="wt-dialog" role="dialog" aria-modal="true" aria-label="Git 工作树管理">' +
        '<div class="wt-head">' +
          '<div><div class="wt-title">' + HEAD_ICON_SVG + '<span>Git 工作树（Worktrees）</span></div>' +
          '<div class="wt-sub">独立分支并行开发 · 隔离工作区实例 · 未合并分支保护 · 归档与休眠</div></div>' +
          '<button type="button" class="wt-close" data-act="close" title="关闭 (Esc)">×</button>' +
        '</div>' +
        '<div class="wt-toolbar">' +
          '<span class="wt-repo-label">仓库</span>' +
          '<input type="text" class="wt-repo-input" id="wt-repo-input" placeholder="Git 仓库路径（留空取当前工作区）" spellcheck="false" />' +
          '<button type="button" class="wt-btn" data-act="browse">浏览…</button>' +
          '<button type="button" class="wt-btn" data-act="switch-repo">切换</button>' +
          '<button type="button" class="wt-btn" data-act="refresh" id="wt-refresh-btn">刷新</button>' +
          '<span class="wt-spacer"></span>' +
          '<label class="wt-check"><input type="checkbox" data-change="show-archived" />显示已归档</label>' +
          '<button type="button" class="wt-btn primary" data-act="toggle-create" id="wt-new-btn">+ 新建工作树</button>' +
        '</div>' +
        '<div class="wt-errbar" hidden></div>' +
        '<div class="wt-noticebar" hidden></div>' +
        '<div class="wt-body">' +
          '<section class="wt-create" hidden>' +
            '<div class="wt-create-title"><span>新建 Git 工作树</span><span class="wt-hint">默认创建在 &lt;仓库同级&gt;/&lt;仓库名&gt;-worktrees/&lt;分支slug&gt;</span></div>' +
            '<form id="wt-create-form">' +
              '<div class="wt-form-grid">' +
                '<div class="wt-field"><label>分支名（新建或复用现有本地分支）*</label><input type="text" name="branch" class="mono" required placeholder="例如 feat/login-ui" maxlength="200" /></div>' +
                '<div class="wt-field"><label>起点 base（可选分支或手输 commit/分支，默认当前分支）</label><input type="text" name="base" list="wt-base-datalist" class="mono" placeholder="留空自动（当前分支 / main）" /><datalist id="wt-base-datalist"></datalist></div>' +
                '<div class="wt-field full"><label>工作树路径（留空自动，避免在仓库内部嵌套）</label><input type="text" name="path" class="mono" placeholder="留空使用默认安全路径" /></div>' +
                '<div class="wt-field full"><label>备注（可选，显示在卡片上）</label><input type="text" name="note" placeholder="这个工作树用来做什么…" /></div>' +
              '</div>' +
              '<div class="wt-form-checks">' +
                '<label class="wt-check"><input type="checkbox" name="existing_branch" />复用已存在的本地分支（--no-track 不新建分支）</label>' +
                '<label class="wt-check" id="wt-include-wrap" hidden><input type="checkbox" name="copy_include" checked />复制 .worktreeinclude 私有文件</label>' +
              '</div>' +
              '<div class="wt-form-actions">' +
                '<button type="button" class="wt-btn" data-act="toggle-create">取消</button>' +
                '<button type="submit" class="wt-btn primary" id="wt-create-submit">创建 worktree</button>' +
              '</div>' +
            '</form>' +
          '</section>' +
          '<div class="wt-meta-line"></div>' +
          '<div class="wt-detail-wrap"></div>' +
          '<div class="wt-list-wrap"></div>' +
        '</div>' +
      '</div>' +
      '<div class="wt-confirm" hidden></div>';

    document.body.appendChild(rootEl);
    repoInput = rootEl.querySelector("#wt-repo-input");
    listWrap = rootEl.querySelector(".wt-list-wrap");
    detailWrap = rootEl.querySelector(".wt-detail-wrap");
    metaLine = rootEl.querySelector(".wt-meta-line");
    createSection = rootEl.querySelector(".wt-create");
    createForm = rootEl.querySelector("#wt-create-form");
    errBar = rootEl.querySelector(".wt-errbar");
    noticeBar = rootEl.querySelector(".wt-noticebar");
    confirmEl = rootEl.querySelector(".wt-confirm");

    rootEl.addEventListener("click", onClick);
    rootEl.addEventListener("change", onChange);
    rootEl.addEventListener("submit", (e) => {
      if (e.target === createForm) {
        e.preventDefault();
        submitCreate();
      }
    });
    repoInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        switchRepo();
      }
      e.stopPropagation();
    });

    document.addEventListener("keydown", onGlobalKeydown, true);
  }

  function onGlobalKeydown(e) {
    if (!state.open || !rootEl || rootEl.hidden) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      if (typeof e.stopImmediatePropagation === "function") e.stopImmediatePropagation();
      if (state.confirm && !state.confirm.busy) {
        state.confirm = null;
        renderConfirm();
      } else if (!state.confirm) {
        closeModal();
      }
    }
  }

  function setError(msg) {
    state.error = msg ? String(msg) : "";
    state.notice = "";
    renderBanners();
  }

  function setNotice(msg) {
    state.notice = msg ? String(msg) : "";
    state.error = "";
    renderBanners();
  }

  function renderBanners() {
    if (!rootEl) return;
    if (state.error) {
      errBar.textContent = state.error;
      errBar.hidden = false;
    } else {
      errBar.hidden = true;
    }
    if (state.notice) {
      noticeBar.textContent = state.notice;
      noticeBar.hidden = false;
    } else {
      noticeBar.hidden = true;
    }
  }

  function isBusy(path, op) {
    return !!state.cardBusy[path + "::" + op] || !!state.cardBusy[path + "::*"];
  }

  async function withCardBusy(path, op, fn) {
    const key = path + "::" + op;
    if (state.cardBusy[key]) return;
    state.cardBusy[key] = true;
    renderList();
    try {
      await fn();
    } finally {
      delete state.cardBusy[key];
      renderList();
    }
  }

  async function loadList(opts) {
    const silent = opts && opts.silent;
    if (state.loading) return;
    state.loading = true;
    const refreshBtn = rootEl.querySelector("#wt-refresh-btn");
    if (refreshBtn) { refreshBtn.disabled = true; refreshBtn.textContent = "加载中…"; }
    const repoParam = (repoInput.value || "").trim();
    try {
      const qs = repoParam ? "?repo=" + encodeURIComponent(repoParam) : "";
      const r = await api("/api/worktrees" + qs, "GET");
      if (!r.data || r.data.ok === false) {
        if (!silent) setError(errMsg(r.data, r.status));
      } else {
        state.data = r.data;
        state.repo = r.data.repo || repoParam || "";
        if (document.activeElement !== repoInput) repoInput.value = state.repo;
        renderAll();
      }
    } finally {
      state.loading = false;
      if (refreshBtn) { refreshBtn.disabled = false; refreshBtn.textContent = "刷新"; }
    }
  }

  async function switchRepo() {
    state.diffClose = true;
    state.detailDiff = null;
    state.lastOpened = null;
    state.showCreate = false;
    createSection.hidden = true;
    await loadList();
    renderDetail();
  }

  function renderAll() {
    renderBanners();
    renderCreateOptions();
    renderMeta();
    renderList();
    renderDetail();
  }

  function renderCreateOptions() {
    const d = state.data || {};
    const dl = rootEl.querySelector("#wt-base-datalist");
    if (dl) {
      const opts = (d.branches || []).map((b) => '<option value="' + esc(b) + '"></option>').join("");
      dl.innerHTML = opts;
    }
    const wrap = rootEl.querySelector("#wt-include-wrap");
    if (wrap) wrap.hidden = !d.has_worktreeinclude;
    createSection.hidden = !state.showCreate;
    const newBtn = rootEl.querySelector("#wt-new-btn");
    if (newBtn) newBtn.textContent = state.showCreate ? "收起新建表单" : "+ 新建工作树";
    const submitBtn = rootEl.querySelector("#wt-create-submit");
    if (submitBtn) {
      submitBtn.disabled = state.creating;
      submitBtn.textContent = state.creating ? "创建中…" : "创建 worktree";
    }
  }

  function renderMeta() {
    const d = state.data;
    if (!d) { metaLine.innerHTML = ""; return; }
    if (!d.is_git_repo) {
      metaLine.innerHTML = '<span>当前目录不是 Git 仓库，无法列出分支与工作树。</span>';
      return;
    }
    const total = (d.worktrees || []).length;
    const running = (d.worktrees || []).reduce((acc, w) => acc + ((w.instances || []).length), 0);
    metaLine.innerHTML =
      '<span>当前分支：<code>' + esc(d.current_branch || "(detached)") + "</code></span>" +
      "<span>合并基准 base：<code>" + esc(d.base || "") + "</code></span>" +
      "<span>工作树：" + total + " 个</span>" +
      "<span>在线实例：" + running + " 个</span>" +
      "<span>.worktreeinclude：" + (d.has_worktreeinclude ? "已检测到" : "无") + "</span>";
  }

  function badgeHtml(w) {
    const out = [];
    if (w.is_main) out.push('<span class="wt-badge main">主工作树</span>');
    if (w.sleeping) out.push('<span class="wt-badge info">Sleep 休眠中</span>');
    if (w.archived) out.push('<span class="wt-badge">已归档</span>');
    if (w.merged) out.push('<span class="wt-badge ok" title="已合入 ' + esc(w.base || "") + '">已合并</span>');
    else if (!w.bare && w.branch !== "(detached)" && w.branch !== "(bare)") out.push('<span class="wt-badge warn" title="尚未合入 ' + esc(w.base || "") + '">未合并</span>');
    if (w.dirty) out.push('<span class="wt-badge info">脏改动</span>');
    return out.join("");
  }

  function renderList() {
    if (!state.data) {
      listWrap.innerHTML = '<div class="wt-skeleton">正在加载工作树列表…</div>';
      return;
    }
    const d = state.data;
    if (!d.is_git_repo) {
      state.visible = [];
      listWrap.innerHTML =
        '<div class="wt-empty">' +
          "<h3>当前目录还不是 Git 仓库</h3>" +
          "<p>" + esc(d.message || "Git worktree 需要基于 Git 仓库使用。") + "</p>" +
          "<p>如需在此目录启用：请先在终端进入该目录执行 <code>git init</code> 并提交至少一次初始 commit，然后点击上方「刷新」。</p>" +
          '<p class="wt-hint">为避免误改文件，本面板不会自动替你执行 git init。</p>' +
        "</div>";
      return;
    }
    const all = d.worktrees || [];
    state.visible = all
      .filter((w) => state.showArchived || !w.archived)
      .slice()
      .sort((a, b) => {
        if (!!a.is_main !== !!b.is_main) return a.is_main ? -1 : 1;
        if (!!a.archived !== !!b.archived) return a.archived ? 1 : -1;
        return String(a.branch || "").localeCompare(String(b.branch || ""));
      });

    if (state.visible.length === 0) {
      listWrap.innerHTML =
        '<div class="wt-empty"><h3>没有显示中的工作树</h3><p>' +
        (all.length ? "其余工作树已被归档，可勾选顶部「显示已归档」查看。" : "点击右上角「+ 新建工作树」为并行开发创建第一个独立工作区。") +
        "</p></div>";
      return;
    }

    let html = '<div class="wt-grid">';
    state.visible.forEach((w, idx) => {
      const cardCls = ["wt-card", w.is_main ? "is-main" : "", w.archived ? "is-archived" : "", w.sleeping ? "is-sleeping" : ""].filter(Boolean).join(" ");
      const insts = w.instances || [];
      const instHtml = insts.length
        ? '<div class="wt-inst"><span>运行中实例：</span>' +
          insts.map((it) => '<a href="' + esc(it.url) + '" target="_blank" rel="noopener" title="' + esc(it.name) + ' 在新标签打开">:' + esc(it.port) + " ↗</a>").join("") +
          "</div>"
        : "";
      const noteHtml = w.note ? '<div class="wt-note">备注：' + esc(w.note) + "</div>" : "";
      const openBusy = isBusy(w.path, "open");
      const diffBusy = isBusy(w.path, "diff");
      const anyBusy = Object.keys(state.cardBusy).some((k) => k.indexOf(w.path + "::") === 0);

      let ops = "";
      ops += '<button type="button" class="wt-btn sm primary" data-op="open" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">" + (openBusy ? "打开中…" : "打开实例") + "</button>";
      ops += '<button type="button" class="wt-btn sm" data-op="diff" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">" + (diffBusy ? "加载 Diff…" : "Diff") + "</button>";
      if (w.is_main) {
        ops += '<span class="wt-hint" style="align-self:center;margin-left:4px;">主工作树受保护（仅支持打开 / Diff）</span>';
      } else {
        const mergeDis = anyBusy || w.branch === "(detached)" || w.branch === "(bare)";
        ops += '<button type="button" class="wt-btn sm" data-op="merge" data-wt-idx="' + idx + '"' + (mergeDis ? " disabled" : "") + " title=\"合入主仓库当前 base 分支\">合并</button>";
        if (w.sleeping) {
          ops += '<button type="button" class="wt-btn sm" data-op="wake" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">唤醒</button>";
        } else {
          ops += '<button type="button" class="wt-btn sm" data-op="sleep" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">休眠</button>";
        }
        if (w.archived) {
          ops += '<button type="button" class="wt-btn sm" data-op="unarchive" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">取消归档</button>";
        } else {
          ops += '<button type="button" class="wt-btn sm" data-op="archive" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">归档</button>";
        }
        ops += '<span class="spacer"></span>';
        ops += '<button type="button" class="wt-btn sm danger" data-op="remove" data-wt-idx="' + idx + '"' + (anyBusy ? " disabled" : "") + ">移除</button>";
      }

      html +=
        '<div class="' + cardCls + '">' +
          '<div class="wt-card-top">' +
            '<div class="wt-branch" title="' + esc(w.branch) + '">' + BRANCH_SVG + "<span>" + esc(w.branch) + "</span></div>" +
            '<span class="wt-sha" title="' + esc(w.full_head || w.head) + '">' + esc(w.head || "—") + "</span>" +
          "</div>" +
          '<div class="wt-path" title="' + esc(w.path) + '">' + esc(w.path) + "</div>" +
          '<div class="wt-badges">' + badgeHtml(w) + "</div>" +
          instHtml +
          noteHtml +
          '<div class="wt-card-actions">' + ops + "</div>" +
        "</div>";
    });
    html += "</div>";
    listWrap.innerHTML = html;
  }

  function renderDetail() {
    let html = "";
    if (state.lastOpened) {
      const o = state.lastOpened;
      html +=
        '<section class="wt-detail">' +
          '<div class="wt-detail-head"><span>实例已就绪：' + esc(o.branch || o.name) + (o.reused ? "（复用在线实例）" : "") + '</span>' +
          '<div class="ops"><button type="button" class="wt-btn sm" data-act="dismiss-opened">收起</button></div></div>' +
          '<div class="wt-detail-body">' +
            '<div class="wt-url-row">' +
              '<span>实例地址：</span><code>' + esc(o.url) + "</code>" +
              '<a class="wt-btn sm primary" href="' + esc(o.url) + '" target="_blank" rel="noopener">在新标签打开 ↗</a>' +
              '<button type="button" class="wt-btn sm" data-act="copy-opened-url">复制地址</button>' +
            "</div>" +
          "</div>" +
        "</section>";
    }
    const df = state.detailDiff;
    if (df) {
      html += '<section class="wt-detail">' +
        '<div class="wt-detail-head"><span>Diff 预览 · ' + esc(df.branch || "") + " 相对 <code>" + esc(df.base || "") + "</code></span>" +
        '<div class="ops">' + (df.base ? "" : "") + '<button type="button" class="wt-btn sm" data-act="reload-diff">重新加载</button><button type="button" class="wt-btn sm" data-act="close-diff">关闭 Diff</button></div></div>' +
        '<div class="wt-detail-body" id="wt-diff-body"></div></section>';
    }
    detailWrap.innerHTML = html;
    if (df) fillDiffBody();
  }

  function fillDiffBody() {
    const box = rootEl.querySelector("#wt-diff-body");
    const df = state.detailDiff;
    if (!box || !df) return;
    box.innerHTML = "";
    if (df.loading) {
      const div = document.createElement("div");
      div.className = "wt-skeleton";
      div.textContent = "正在拉取 git diff（相对 " + (df.base || "base") + "）…";
      box.appendChild(div);
      return;
    }
    if (df.error) {
      const div = document.createElement("div");
      div.className = "wt-errbar";
      div.style.margin = "0";
      div.textContent = df.error;
      box.appendChild(div);
      return;
    }
    if (df.stat || df.branch_stat) {
      const lbl1 = document.createElement("div");
      lbl1.className = "wt-diff-label";
      lbl1.textContent = "工作区相对 " + df.base + " 的 diff --stat";
      box.appendChild(lbl1);
      const pre = document.createElement("pre");
      pre.className = "wt-diff-stat";
      pre.textContent = df.stat || "(无已跟踪文件改动)";
      box.appendChild(pre);
      if (df.branch_stat) {
        const lblB = document.createElement("div");
        lblB.className = "wt-diff-label";
        lblB.textContent = "分支提交差异 git diff " + df.base + "...HEAD --stat";
        box.appendChild(lblB);
        const preB = document.createElement("pre");
        preB.className = "wt-diff-stat";
        preB.textContent = df.branch_stat;
        box.appendChild(preB);
      }
    }
    const lbl2 = document.createElement("div");
    lbl2.className = "wt-diff-label";
    lbl2.textContent = "完整 diff（新增绿字 / 删除红字 / @@ 蓝字）";
    box.appendChild(lbl2);
    const dpre = document.createElement("pre");
    dpre.className = "wt-diff-pre";
    const code = document.createElement("code");
    const text = df.diff || "";
    if (!text.trim()) {
      const span = document.createElement("span");
      span.textContent = "（相对 base 没有已跟踪文件差异）";
      span.className = "wt-line-meta";
      code.appendChild(span);
    } else {
      const lines = text.split("\n");
      for (let i = 0; i < lines.length; i++) {
        if (i === lines.length - 1 && lines[i] === "") continue;
        const line = lines[i];
        const span = document.createElement("span");
        if (line.indexOf("@@") === 0) span.className = "wt-line-hunk";
        else if (line.charAt(0) === "+" && line.indexOf("+++") !== 0) span.className = "wt-line-add";
        else if (line.charAt(0) === "-" && line.indexOf("---") !== 0) span.className = "wt-line-del";
        else if (/^(diff |index |--- |\+\+\+ |new file|deleted file)/.test(line)) span.className = "wt-line-meta";
        else span.className = "wt-line-plain";
        span.textContent = line;
        code.appendChild(span);
      }
    }
    dpre.appendChild(code);
    box.appendChild(dpre);

    if (df.truncated) {
      const tr = document.createElement("div");
      tr.className = "wt-trunc";
      tr.textContent = "⚠ diff 内容超过 200KB，已截断显示（完整内容请在该工作树终端内执行 git diff 查看）。";
      box.appendChild(tr);
    }
    const ul = df.untracked || [];
    const lbl3 = document.createElement("div");
    lbl3.className = "wt-diff-label";
    lbl3.textContent = "未跟踪文件（" + ul.length + "）";
    box.appendChild(lbl3);
    const uwrap = document.createElement("div");
    uwrap.className = "wt-untracked";
    if (!ul.length) {
      const s = document.createElement("span");
      s.textContent = "无";
      uwrap.appendChild(s);
    } else {
      ul.slice(0, 300).forEach((f) => {
        const s = document.createElement("span");
        s.textContent = f;
        uwrap.appendChild(s);
      });
    }
    box.appendChild(uwrap);
  }

  function renderConfirm() {
    const cf = state.confirm;
    if (!cf) {
      confirmEl.hidden = true;
      confirmEl.innerHTML = "";
      return;
    }
    confirmEl.hidden = false;
    const wt = cf.wt;
    const dis = cf.busy ? " disabled" : "";
    if (cf.type === "merge") {
      confirmEl.innerHTML =
        '<div class="wt-confirm-box">' +
          "<h4>合并分支到 base</h4>" +
          '<div class="wt-confirm-msg">将分支「' + esc(wt.branch) + '」以 git merge --no-ff 合并进主工作树的 base（' + esc(state.data && state.data.base || "") + "）。\n若主仓库当前分支不是目标 base，后端会提示先切换。</div>" +
          '<div class="wt-confirm-actions">' +
            '<button type="button" class="wt-btn" data-cf="cancel"' + dis + ">取消</button>" +
            '<button type="button" class="wt-btn primary" data-cf="merge-ok"' + dis + ">" + (cf.busy ? "合并中…" : "确认合并") + "</button>" +
          "</div>" +
        "</div>";
      return;
    }

    // remove
    let extra = "";
    let footer = "";
    if (cf.unmerged) {
      extra +=
        '<div class="wt-unmerged-alert">⚠ 分支未合并，已保留<br><span style="font-weight:400;font-size:12px;">' +
        esc(cf.unmerged.message || "分支尚未合并到 base，后端已拒绝删除分支。") + "</span></div>";
      footer =
        '<button type="button" class="wt-btn" data-cf="cancel"' + dis + ">取消</button>" +
        '<button type="button" class="wt-btn" data-cf="force-keep"' + dis + ">仅强制移除工作树（保留分支）</button>" +
        '<button type="button" class="wt-btn danger" data-cf="force-del"' + dis + ">我已知晓，强制删除工作树并删分支</button>";
    } else {
      if (cf.removeErr) {
        extra += '<div class="wt-unmerged-alert" style="font-weight:400;">移除未成功：' + esc(cf.removeErr) + "</div>";
      }
      extra +=
        '<div class="wt-confirm-opts">' +
          '<label class="wt-check"><input type="checkbox" data-cf-check="delBranch"' + (cf.delBranch ? " checked" : "") + ">同时删除本地分支（delete_branch，默认保留分支）</label>" +
          '<label class="wt-check"><input type="checkbox" data-cf-check="forceRm"' + (cf.forceRm ? " checked" : "") + ">强制移除（force，忽略未提交/未跟踪改动；仍受未合并保护）</label>" +
        "</div>";
      if (cf.removeErr) {
        footer =
          '<button type="button" class="wt-btn" data-cf="cancel"' + dis + ">关闭</button>" +
          '<button type="button" class="wt-btn danger" data-cf="force-dirty"' + dis + ">强制移除（按上方勾选处理分支）</button>";
      } else {
        footer =
          '<button type="button" class="wt-btn" data-cf="cancel"' + dis + ">取消</button>" +
          '<button type="button" class="wt-btn danger" data-cf="remove-ok"' + dis + ">" + (cf.busy ? "处理中…" : "确认移除") + "</button>";
      }
    }

    confirmEl.innerHTML =
      '<div class="wt-confirm-box">' +
        "<h4>" + (cf.unmerged ? "分支未合并 · 二次确认" : "移除工作树") + "</h4>" +
        (extra.indexOf("wt-unmerged-alert") === 0 || cf.removeErr ? extra : "") +
        '<div class="wt-confirm-msg">工作树路径：' + esc(wt.path) + "\n分支：" + esc(wt.branch) + (wt.dirty ? "（当前有未提交/未跟踪改动）" : "") + "\n移除工作树默认不会删除本地分支。</div>" +
        (extra.indexOf("wt-unmerged-alert") === 0 || cf.removeErr ? "" : extra) +
        '<div class="wt-confirm-actions">' + footer + "</div>" +
      "</div>";
  }

  async function postAction(path, action, extra) {
    const repo = (state.data && state.data.repo) || (repoInput && repoInput.value.trim()) || "";
    const payload = Object.assign({ repo: repo, path: path, action: action }, extra || {});
    return api("/api/worktrees/action", "POST", payload);
  }

  async function handleOpen(w) {
    await withCardBusy(w.path, "open", async () => {
      const r = await api("/api/worktrees/open", "POST", { repo: state.data && state.data.repo, path: w.path });
      if (!r.ok) {
        const m = errMsg(r.data, r.status);
        setError("打开实例失败：" + m);
        toast("打开实例失败：" + m, true);
        return;
      }
      const d = r.data;
      state.lastOpened = { branch: w.branch, name: d.name, port: d.port, url: d.url, reused: !!d.reused };
      setNotice("实例已就绪：" + (d.name || "") + " → " + (d.url || "") + "（可在上方点击「在新标签打开」或复制地址）");
      renderDetail();
      toast((d.reused ? "已复用实例窗口：" : "已启动实例：") + (d.url || ""));
      if (d.url) {
        try { window.open(d.url, "_blank", "noopener"); } catch (_) {}
      }
      await loadList({ silent: true });
    });
  }

  async function loadDiff(w) {
    state.detailDiff = { path: w.path, branch: w.branch, base: state.data && state.data.base || "", loading: true };
    renderDetail();
    const r = await api("/api/worktrees/diff?path=" + encodeURIComponent(w.path) + "&repo=" + encodeURIComponent(state.data && state.data.repo || ""), "GET");
    if (state.detailDiff && state.detailDiff.path === w.path) {
      if (!r.ok) {
        state.detailDiff.loading = false;
        state.detailDiff.error = errMsg(r.data, r.status);
      } else {
        const d = r.data;
        state.detailDiff = Object.assign({}, d, { path: w.path, branch: w.branch, loading: false, error: "" });
      }
      renderDetail();
    }
  }

  async function submitCreate() {
    if (state.creating) return;
    const fd = new FormData(createForm);
    const branch = String(fd.get("branch") || "").trim();
    if (!branch) { toast("请填写分支名", true); return; }
    const repo = (repoInput.value || "").trim();
    const payload = {
      repo: repo || undefined,
      branch: branch,
      base: String(fd.get("base") || "").trim() || undefined,
      path: String(fd.get("path") || "").trim() || undefined,
      existing_branch: !!fd.get("existing_branch"),
      copy_include: fd.get("copy_include") !== null ? !!fd.get("copy_include") : true,
      note: String(fd.get("note") || "").trim(),
    };
    state.creating = true;
    renderCreateOptions();
    try {
      const r = await api("/api/worktrees/create", "POST", payload);
      if (!r.ok) {
        const m = errMsg(r.data, r.status) + (r.data && r.data.stderr ? "\n" + r.data.stderr : "");
        setError("创建工作树失败：\n" + m);
        toast("创建工作树失败（详见面板顶部错误信息）", true);
        return;
      }
      const warns = (r.data.include_warnings || []).length;
      setNotice("工作树已创建：" + (r.data.worktree && r.data.worktree.path || "") + (warns ? "（有 " + warns + " 条 .worktreeinclude 提示）" : ""));
      state.showCreate = false;
      createForm.reset();
      renderCreateOptions();
      toast("工作树创建成功");
      await loadList({ silent: true });
    } finally {
      state.creating = false;
      renderCreateOptions();
    }
  }

  async function runCardOp(op, w) {
    if (op === "open") return handleOpen(w);
    if (op === "diff") return loadDiff(w);
    if (op === "merge") {
      state.confirm = { type: "merge", wt: w, busy: false };
      renderConfirm();
      return;
    }
    if (op === "remove") {
      state.confirm = { type: "remove", wt: w, delBranch: false, forceRm: false, unmerged: null, removeErr: "", busy: false };
      renderConfirm();
      return;
    }
    if (op === "sleep" || op === "wake" || op === "archive" || op === "unarchive") {
      await withCardBusy(w.path, op, async () => {
        const r = await postAction(w.path, op, {});
        if (!r.ok) {
          const m = errMsg(r.data, r.status);
          setError("操作失败（" + op + "）：" + m);
          toast(m, true);
          return;
        }
        const labelMap = { sleep: "已休眠（停止实例，保留目录与分支）", wake: "已标记唤醒", archive: "已归档（文件与分支保留）", unarchive: "已取消归档" };
        setNotice(labelMap[op] || "操作成功");
        toast(labelMap[op] || "操作成功");
        if (op === "unarchive") state.showArchived = true;
        const cb = rootEl.querySelector('[data-change="show-archived"]');
        if (cb) cb.checked = state.showArchived;
        await loadList({ silent: true });
      });
    }
  }

  async function doRemove(path, extra, keepConfirm) {
    if (state.confirm) state.confirm.busy = true;
    renderConfirm();
    try {
      const r = await postAction(path, "remove", extra);
      if (!r.ok) {
        const d = r.data || {};
        if (r.status === 409 && (d.unmerged || (d.error && d.error.code === "K409_UNMERGED"))) {
          if (state.confirm) {
            state.confirm.unmerged = { branch: d.branch || "", message: errMsg(d, r.status), base: d.base || "" };
            state.confirm.busy = false;
          }
          toast("分支未合并，已保留分支与工作树", true);
          renderConfirm();
          return;
        }
        const m = errMsg(d, r.status);
        if (state.confirm && (keepConfirm || extra)) {
          state.confirm.removeErr = m + (d.stderr ? "\n" + d.stderr.trim() : "");
          state.confirm.busy = false;
          renderConfirm();
        } else {
          state.confirm = null;
          renderConfirm();
        }
        setError("移除工作树失败：\n" + m + (d.stderr && d.stderr.trim() !== m ? "\n" + d.stderr.trim() : ""));
        toast("移除失败，详情见面板顶部错误条", true);
        return;
      }
      const d = r.data;
      state.confirm = null;
      renderConfirm();
      const msg = "工作树已移除" + (d.branch_deleted ? "，本地分支 " + (d.branch || "") + " 已删除" : (d.branch ? "（分支 " + d.branch + " 已保留）" : ""));
      setNotice(msg + (d.branch_warning ? "\n注意：" + d.branch_warning : ""));
      toast(msg, false);
      if (d.branch_warning) toast(d.branch_warning, true);
      if (state.detailDiff && state.detailDiff.path === path) { state.detailDiff = null; renderDetail(); }
      await loadList({ silent: true });
    } finally {
      if (state.confirm) { state.confirm.busy = false; renderConfirm(); }
    }
  }

  async function doMerge(cf) {
    cf.busy = true;
    renderConfirm();
    const r = await postAction(cf.wt.path, "merge", { base: state.data && state.data.base });
    if (!r.ok) {
      const m = errMsg(r.data, r.status);
      state.confirm = null;
      renderConfirm();
      setError("合并失败：\n" + m);
      toast("合并未完成，详情见面板顶部错误条", true);
      return;
    }
    state.confirm = null;
    renderConfirm();
    setNotice("合并完成：" + cf.wt.branch + " → " + (r.data.base || "") + (r.data.stdout ? "\n" + String(r.data.stdout).trim() : ""));
    toast("合并完成");
    await loadList({ silent: true });
  }

  function onClick(e) {
    const t = e.target;
    if (!t || !(t instanceof Element)) return;

    if (t.hasAttribute("data-wt-backdrop") && t === e.target) {
      closeModal();
      return;
    }

    const actBtn = t.closest("[data-act]");
    if (actBtn && rootEl.contains(actBtn)) {
      const act = actBtn.getAttribute("data-act");
      if (act === "close") { closeModal(); return; }
      if (act === "refresh") { setError(""); loadList(); return; }
      if (act === "switch-repo") { switchRepo(); return; }
      if (act === "browse") { browseRepo(); return; }
      if (act === "toggle-create") {
        state.showCreate = !state.showCreate;
        renderCreateOptions();
        return;
      }
      if (act === "dismiss-opened") { state.lastOpened = null; renderDetail(); return; }
      if (act === "copy-opened-url") {
        if (state.lastOpened && state.lastOpened.url) {
          copyText(state.lastOpened.url).then((ok) => toast(ok ? "已复制实例地址：" + state.lastOpened.url : "复制失败，请手动复制上方地址", !ok));
        }
        return;
      }
      if (act === "close-diff") { state.detailDiff = null; renderDetail(); return; }
      if (act === "reload-diff") {
        if (state.detailDiff) {
          const target = (state.data && state.data.worktrees || []).find((w) => w.path === state.detailDiff.path);
          if (target) loadDiff(target);
        }
        return;
      }
    }

    const cfBtn = t.closest("[data-cf]");
    if (cfBtn && confirmEl.contains(cfBtn) && state.confirm) {
      const kind = cfBtn.getAttribute("data-cf");
      const cf = state.confirm;
      if (kind === "cancel") { if (!cf.busy) { state.confirm = null; renderConfirm(); } return; }
      if (cf.busy) return;
      if (kind === "remove-ok") { doRemove(cf.wt.path, { force: !!cf.forceRm, delete_branch: !!cf.delBranch }, true); return; }
      if (kind === "force-keep") { doRemove(cf.wt.path, { force: true, delete_branch: false }, true); return; }
      if (kind === "force-del") { doRemove(cf.wt.path, { force: true, delete_branch: true }, true); return; }
      if (kind === "force-dirty") { doRemove(cf.wt.path, { force: true, delete_branch: !!cf.delBranch }, true); return; }
      if (kind === "merge-ok") { doMerge(cf); return; }
    }

    const opBtn = t.closest("[data-op]");
    if (opBtn && listWrap.contains(opBtn) && !opBtn.disabled) {
      const idx = Number(opBtn.getAttribute("data-wt-idx"));
      const w = state.visible[idx];
      if (w) runCardOp(opBtn.getAttribute("data-op"), w);
    }
  }

  function onChange(e) {
    const t = e.target;
    if (!t || !(t instanceof Element)) return;
    if (t.getAttribute("data-change") === "show-archived") {
      state.showArchived = !!t.checked;
      renderList();
      return;
    }
    const cfCheck = t.getAttribute("data-cf-check");
    if (cfCheck && state.confirm) {
      state.confirm[cfCheck] = !!t.checked;
    }
  }

  async function browseRepo() {
    if (state.browsing) return;
    state.browsing = true;
    const btn = rootEl.querySelector('[data-act="browse"]');
    if (btn) { btn.disabled = true; btn.textContent = "选择中…"; }
    try {
      const r = await api("/api/pick-folder", "POST", {});
      if (r.ok && r.data && r.data.path) {
        repoInput.value = r.data.path;
        await switchRepo();
      } else {
        const m = errMsg(r.data, r.status);
        if (m && m.indexOf("未选择") === -1) toast("未选择文件夹（也可直接手动输入路径后点切换）", false);
      }
    } finally {
      state.browsing = false;
      if (btn) { btn.disabled = false; btn.textContent = "浏览…"; }
    }
  }

  function openModal(opts) {
    ensureRoot();
    if (opts && typeof opts.repo === "string" && opts.repo.trim()) {
      repoInput.value = opts.repo.trim();
    }
    if (!rootEl.parentElement) document.body.appendChild(rootEl);
    else document.body.appendChild(rootEl); // 挂到 body 末尾保证层级
    rootEl.hidden = false;
    state.open = true;
    const cb = rootEl.querySelector('[data-change="show-archived"]');
    if (cb) cb.checked = state.showArchived;
    renderAll();
    if (!state.data || (opts && opts.repo)) loadList();
  }

  function closeModal() {
    state.open = false;
    if (rootEl) rootEl.hidden = true;
  }

  window.RSI_OpenWorktrees = (opts) => {
    try {
      openModal(opts || {});
    } catch (e) {
      toast("打开工作树面板失败：" + (e && e.message ? e.message : e), true);
    }
  };
  window.RSIExtWorktrees = {
    open: (opts) => window.RSI_OpenWorktrees(opts || {}),
    close: () => closeModal(),
    refresh: () => { if (state.open) return loadList(); return Promise.resolve(); },
  };
})();
