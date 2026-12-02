/* H2/H6 开场「铺满屏」：#boot 里加一层星点 field（canvas，#boot-field）。
 *
 * 反馈 H2：「启动界面有点单调，画面只局限在最中间的一部分」。改法不是把 mark 放大，
 * 而是把水印的语言借到开场：淡彩星点从全屏四周向中心聚拢，在 mark 周围化开。
 *
 * 反馈 H6：「开场动画是从点开图标后就开始……是要点开后就一边加载一边铺开，然后
 * 动画可以反复发散一直到真正加载好了之后」。所以这里从「一次 1.6s 的演出」改成
 * 「按拍循环」：每 EVERY 毫秒起一拍（N 颗从四条边出发、飞向中心、化开），两拍
 * 在屏幕上重叠 —— 任何时刻都同时在飞，永远是「还在铺」的状态，不会出现「铺完了
 * 在那儿干等」的静场。
 *
 * 什么时候收：由 app-boot.js 决定。它等 document.readyState === 'complete' 之后
 * 调 window.__bootField.finish()，这里停止起新拍，在飞的几颗飞完自然收干净。
 * 三条 kill 路径（reduce / 本窗口重载 / 遮罩被摘）仍然先跑：那时 #boot 拿不到，
 * 一帧都不画。#boot.out 淡出时 field 跟着遮罩一起淡（继承 opacity）。
 *
 * 色盘与水印同源：--wm-tints（style.css H1a）。JS 只读值不定义值。
 * 性能与水印引擎同一纪律：只碰 canvas，不碰 DOM 布局；rAF 自停，无常驻循环。 */
(function () {
  var boot = document.getElementById("boot");
  var cv = document.getElementById("boot-field");
  if (!boot || !cv) return;
  var ctx = cv.getContext("2d");
  if (!ctx) return;

  var tints = ["230,146,150", "234,172,126", "224,200,128", "150,199,158", "134,196,199", "146,172,219", "178,160,214"];
  try {
    var raw = (getComputedStyle(document.documentElement)
      .getPropertyValue("--wm-tints") || "").trim();
    var arr = raw ? raw.split("|").map(function (s) { return s.trim(); })
      .filter(function (s) { return /^\d+\s*,\s*\d+\s*,\s*\d+$/.test(s); }) : [];
    if (arr.length >= 2) tints = arr;
  } catch (e) {}

  var dpr = Math.min(window.devicePixelRatio || 1, 2);
  var W = boot.clientWidth, H = boot.clientHeight;
  if (!W || !H) return;
  cv.width = Math.round(W * dpr);
  cv.height = Math.round(H * dpr);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

  /* 一拍的时间轴（ms）：T0 出发 → 每颗按自己的速度 w 飞行（出发时刻还抖 dl）→
     到达后 T_FADE 淡出。一拍最长 T0 + 180 + T_FLIGHT*1.5 + T_FADE ≈ 1.81s，
     EVERY 980 < 这个值 —— 这就是「两拍重叠」的来源。 */
  var N = 132, EVERY = 980, T0 = 120, T_FLIGHT = 820, T_FADE = 460;
  var cx = W * 0.5, cy = H * 0.5;
  var waves = [], fin = false, i, ang;

  function spawn(now) {
    var ps = [], k, side, t, x0, y0;
    /* H2b 修正：起点沿视口四条边均匀撒（含四角），不是圆环 —— 圆环半径压不过
       半屏对角线，四角永远空。x/y 取 [0,W]/[0,H]，再向外推 40px，让粒子从
       屏外一点点飞进来；终点仍是 mark 周围一圈。四条边各出 N/4 颗。 */
    for (k = 0; k < N; k++) {
      side = k % 4; t = Math.random();
      if (side === 0) { x0 = t * W; y0 = -40; }          /* 上 */
      else if (side === 1) { x0 = W + 40; y0 = t * H; }  /* 右 */
      else if (side === 2) { x0 = t * W; y0 = H + 40; }  /* 下 */
      else { x0 = -40; y0 = t * H; }                     /* 左 */
      ps.push({
        x0: x0, y0: y0,
        /* 终点：散在 mark 周围一圈，不叠成一团 */
        x1: cx + (Math.random() * 2 - 1) * 46,
        y1: cy + (Math.random() * 2 - 1) * 34,
        ti: (Math.random() * tints.length) | 0,
        sz: 1.6 + Math.random() * 2.2,
        dl: Math.random() * 180,
        w: 0.6 + Math.random() * 0.9
      });
    }
    waves.push({ t0: now, ps: ps });
    if (waves.length > 3) waves.shift();   /* 一拍最长 1.81s，留三拍够用 */
  }

  function ease(u) { return u * u * (3 - 2 * u); }

  function frame(now) {
    if (!boot.parentNode) return;          /* 遮罩已被 app-boot.js 摘掉 */
    if (!waves.length) spawn(now);
    else if (now - waves[waves.length - 1].t0 >= EVERY) spawn(now);

    ctx.clearRect(0, 0, W, H);
    var wi, p, x, y, a, u, t, e, alive = 0, wv;
    for (wi = 0; wi < waves.length; wi++) {
      wv = waves[wi];
      t = now - wv.t0;
      for (i = 0; i < wv.ps.length; i++) {
        p = wv.ps[i];
        u = (t - T0 - p.dl) / (T_FLIGHT * p.w);
        if (u <= 0) { x = p.x0; y = p.y0; a = 0.55; }
        else if (u >= 1) {
          x = p.x1; y = p.y1;
          a = 1 - (t - T0 - p.dl - T_FLIGHT * p.w) / T_FADE;
        } else {
          e = ease(u);
          x = p.x0 + (p.x1 - p.x0) * e;
          y = p.y0 + (p.y1 - p.y0) * e;
          a = 0.55 + 0.25 * Math.sin(Math.PI * u);
        }
        if (a <= 0.01) continue;
        alive++;
        ctx.globalAlpha = Math.min(a, 1) * 0.5;
        ctx.fillStyle = "rgba(" + tints[p.ti] + ",1)";
        ctx.beginPath();
        ctx.arc(x, y, p.sz, 0, 6.28318);
        ctx.fill();
      }
    }
    ctx.globalAlpha = 1;
    /* 收尾之后没有在飞的、也不再起新拍时自动停机（app-boot.js 摘掉遮罩后
       这个分支已经走不到，frame 开头就 return 了） */
    if (alive || !fin) requestAnimationFrame(frame);
    else ctx.clearRect(0, 0, W, H);
  }

  /* app-boot.js 的唯一入口：停止起新拍，在飞的飞完。 */
  window.__bootField = {
    finish: function () { fin = true; },
    waves: function () { return waves.length; }
  };

  requestAnimationFrame(frame);
})();
