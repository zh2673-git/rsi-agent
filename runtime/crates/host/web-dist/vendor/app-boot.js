/* BOOT-V1 开场动画的控制器（G1）
 *
 * 为什么放在 body 开头、非 defer：这一层是「窗口一出现就占满屏」的遮罩，必须早于
 * 界面元素参与首帧。defer 要到解析完才执行，那时 UI 已经画出来了 —— 遮罩反而会
 * 「后盖上来」，出现一次内容闪现再被盖住，比没有还糟。
 *
 * 三段时序（与 style.css 的 @keyframes 对齐，改一处必须同时改另一边）：
 *   0.06s  mark 缩放进场 .62s
 *   0.18s  字母逐个上浮 .48s（每个推后 45ms，最后一个落在 ~1.02s）
 *   0.12s  进度条扫满 .92s
 * 所以最早可撤的时刻是 1.15s；document 已经 complete 就直接撤，最多等到 3.0s
 * （host 没起来/接口慢时不把用户锁在遮罩里）。
 *
 * 何时放、何时不放：
 *   - prefers-reduced-motion: reduce  → 一帧都不放（无障碍硬要求，不是可选项）
 *   - 同一个窗口里按 F5 重载        → 不放（用户是在等界面，不是在等开场）
 *   - 点开 exe 开新窗口/新标签页    → 放（这才是「刚点开启动」那一刻）
 */
(function () {
  var el = document.getElementById('boot');
  if (!el) return;

  var MIN = 1150;   // 动画本身要放完，否则等于闪一下
  var MAX = 3000;   // 兜底：超过这个时间无论 readyState 都撤
  var done = false;
  var t0 = (window.performance && performance.now) ? performance.now() : Date.now();

  function now() { return (window.performance && performance.now) ? performance.now() : Date.now(); }
  function kill() {
    if (el && el.parentNode) el.parentNode.removeChild(el);
  }

  var reduce = false;
  try { reduce = window.matchMedia('(prefers-reduced-motion: reduce)').matches; } catch (e) {}
  if (reduce) { kill(); return; }

  // 桌面薄壳的启动页已经把同一个 mark 放完了，它导航过来时带 ?noboot=1。
  // 这里再放一遍 = 屏幕上那个 R 又凭空闪一次（用户反馈「R 启动了一下」）。
  try {
    if (/(^|[?&])noboot=1(&|$)/.test(location.search)) { kill(); return; }
  } catch (e) {}

  // 只在「重载」这一种情况下沿用上次已放过的标记；新窗口/新标签页一律重放。
  var seen = false;
  try { seen = sessionStorage.getItem('rsi.booted') === '1'; } catch (e) {}
  var navType = '';
  try {
    var navEntry = performance.getEntriesByType && performance.getEntriesByType('navigation')[0];
    navType = navEntry ? navEntry.type : '';
  } catch (e) {}
  if (seen && navType === 'reload') { kill(); return; }

  function out() {
    if (done) return;
    done = true;
    try { sessionStorage.setItem('rsi.booted', '1'); } catch (e) {}
    el.classList.add('out');
    // transitionend 在某些情况下不触发（标签页后台、被裁掉），所以再挂一个定时器兜底
    el.addEventListener('transitionend', function (e) {
      if (e.propertyName === 'opacity') kill();
    });
    setTimeout(kill, 720);
  }

  function tick() {
    if (done) return;
    var t = now() - t0;
    if (t >= MAX || (t >= MIN && document.readyState === 'complete')) { out(); return; }
    setTimeout(tick, 90);
  }
  tick();
})();
