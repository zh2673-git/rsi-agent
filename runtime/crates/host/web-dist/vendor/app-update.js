/* app-update.js - release notice for zip-distributed users.
 * Dev trees have no /vendor/manifest.json -> fetch 404 -> this script stays silent.
 * The "update" button calls POST /api/self/update; the host asks scripts/update_check.py
 * to download + verify the newer zip release, then performs the handover.
 *
 * ── F 轮：满宽蓝色横条 → 右下角玻璃 toast ───────────────────────────────────
 * 用户的反馈是「新版本提示现在是满宽横条占顶，改成角落优雅提醒」。
 * 改前的实现把样式写死在 cssText 里：position:fixed;top:0;left:0;right:0;
 * background:#2563eb —— 这个蓝(#2563eb)在全站奶油/陶土的色系里是唯一的冷色，
 * 而且满宽 = 它把 header 压下去、把整个页面往下推了一行。
 *
 * 改法（三条都是量出来的，不是审美）：
 * 1. 位置取右下角、底边距 104px：composer 实测占 x442..1262 / y836..884，
 *    视口 900 高，所以「贴右下角」必须抬到 composer 之上，否则直接压住输入框
 *    （实测右侧只剩 178px 余量，来不及放一个 300px 宽的卡片）；
 * 2. 宽度 300px 固定，玻璃底（blur 12px + 半透明白），与全站卡片同一套材质；
 * 3. 「稍后」写 localStorage(rsi.update.skip=版本号) —— 改前点「稍后」只是
 *    bar.remove()，刷新就再弹一次；现在同一个版本只提醒一次。
 * 另外导出 window.__rsiUpdateToast，量表（.scratch/chk_soft.js 的 S5）靠它
 * 在没有新版本的机器上也能触发并量尺寸——没有这个钩子就只能靠改版本号碰运气。
 */
(function () {
  var SKIP_KEY = 'rsi.update.skip';
  var TOAST_ID = 'rsi-update-toast';

  function vercmp(a, b) {
    var x = String(a || '').split('.').map(Number), y = String(b || '').split('.').map(Number);
    for (var i = 0; i < 3; i++) { var d = (x[i] || 0) - (y[i] || 0); if (d) return d; }
    return 0;
  }

  function skipped(latest) {
    try { return localStorage.getItem(SKIP_KEY) === String(latest); } catch (e) { return false; }
  }
  function remember(latest) {
    try { localStorage.setItem(SKIP_KEY, String(latest)); } catch (e) { /* 隐私模式：至少本次会话不烦 */ }
  }

  function btn(text, css) {
    var b = document.createElement('button');
    b.type = 'button';
    b.textContent = text;
    b.style.cssText = css;
    return b;
  }

  function show(cur, latest, note) {
    if (!latest) return;
    if (skipped(latest)) return;
    var old = document.getElementById(TOAST_ID);
    if (old) old.remove();                       // 同屏只留一张，连点不叠

    var box = document.createElement('div');
    box.id = TOAST_ID;
    box.setAttribute('role', 'status');
    box.style.cssText = [
      'position:fixed', 'right:16px', 'bottom:104px', 'width:300px', 'z-index:99999',
      'box-sizing:border-box', 'padding:12px 14px 11px',
      'border-radius:14px',
      'background:rgba(253,251,247,.88)',
      'backdrop-filter:blur(12px) saturate(1.06)',
      '-webkit-backdrop-filter:blur(12px) saturate(1.06)',
      'border:1px solid rgba(255,255,255,.60)',
      'box-shadow:0 10px 30px rgba(58,53,45,.14), inset 0 1px 0 rgba(255,255,255,.70)',
      'color:#2b2721',
      'font:13px/1.5 "Segoe UI", system-ui, sans-serif',
      'animation:ff-toast-in .34s cubic-bezier(.22,.61,.36,1) both'
    ].join(';');

    var head = document.createElement('div');
    head.style.cssText = 'display:flex;align-items:center;gap:7px;font-weight:600;font-size:13px;letter-spacing:.1px';
    var dot = document.createElement('span');
    dot.style.cssText = 'width:7px;height:7px;border-radius:50%;background:#d97757;flex:0 0 auto;box-shadow:0 0 0 3px rgba(217,119,87,.16)';
    var title = document.createElement('span');
    title.textContent = '新版本 v' + latest;
    head.appendChild(dot); head.appendChild(title);

    var sub = document.createElement('div');
    sub.style.cssText = 'margin:5px 0 10px;color:#6d6558;font-size:12px;line-height:1.5';
    sub.textContent = (note ? String(note) + ' · ' : '') + '当前 v' + cur;

    var row = document.createElement('div');
    row.style.cssText = 'display:flex;gap:8px;align-items:center';

    var go = btn('立即更新', 'flex:1 1 auto;background:#2b2721;color:#fbf9f3;border:0;border-radius:9px;padding:7px 10px;font:600 12.5px/1.2 inherit;cursor:pointer');
    go.onclick = function () {
      go.disabled = true;
      go.textContent = '下载中…';
      fetch('/api/self/update', { method: 'POST' }).then(function (r) {
        if (!r.ok) throw new Error('HTTP ' + r.status);
        go.textContent = '正在重启…';
        sub.textContent = '页面会短暂断开并自动重连';
      }).catch(function (e) {
        go.disabled = false;
        go.textContent = '重试';
        sub.textContent = '触发失败：' + e.message;
      });
    };

    var later = btn('稍后', 'flex:0 0 auto;background:transparent;color:#6d6558;border:1px solid rgba(58,53,45,.14);border-radius:9px;padding:7px 12px;font:12.5px/1.2 inherit;cursor:pointer');
    later.onclick = function () {
      remember(latest);                          // 同一个版本不再提醒（改前只 bar.remove()）
      box.remove();
    };

    row.appendChild(go); row.appendChild(later);
    box.appendChild(head); box.appendChild(sub); box.appendChild(row);
    document.body.appendChild(box);
    return box;
  }

  /* 量表钩子：没有新版本可等，必须能手工触发一次才能量宽度/贴角/不压输入区。 */
  window.__rsiUpdateToast = show;

  function init() {
    fetch('/vendor/manifest.json').then(function (r) { return r.ok ? r.json() : null; }).then(function (m) {
      if (!m || !m.version) return;
      fetch('https://api.github.com/repos/zh2673-git/rsi-agent/releases/latest').then(function (r) { return r.json(); }).then(function (j) {
        var lv = String(j && j.tag_name || '').replace(/^v/, '');
        var hasZip = (j.assets || []).some(function (a) { return /\.zip$/i.test(a.name); });
        if (lv && hasZip && vercmp(lv, m.version) > 0) show(m.version, lv);
      });
    }).catch(function () { /* offline or dev tree: stay silent */ });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init); else init();
})();
