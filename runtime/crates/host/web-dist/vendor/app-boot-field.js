/* H2 开场「铺满屏」：#boot 里加一层星点 field（canvas，#boot-field）。
 *
 * 反馈：「启动界面有点单调，画面只局限在最中间的一部分」。改法不是把 mark 放大，
 * 而是把水印的语言借到开场：淡彩星点从全屏四周向中心聚拢，在 mark 周围化开，
 * 随后消散 —— 遮罩淡出时屏幕是从「一整屏星点」收进中央的，不是「中央一小块」。
 *
 * 生命周期完全由 app-boot.js 决定：它先执行，三条 kill 路径（reduce / noboot /
 * 本窗口重载）都会把 #boot 整个摘掉 —— 那时这里 getElementById('boot') 拿不到，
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

  /* 时间轴（ms）：T0 出发 → 每颗按自己的速度 w 飞行（出发时刻还抖 dl）→
     到达后 T_FADE 淡出。最后一颗落地 ≈ 160+180+760 ≈ 1.10s，全散完 ≈ 1.62s ——
     与遮罩 MIN=1150 + 淡出 .42s 几乎同时收尾，看不到「field 还在画、遮罩已经
     没了」的断层。 */
  var N = 170, T0 = 160, T_FLIGHT = 760, T_FADE = 520;
  var cx = W * 0.5, cy = H * 0.5;
  var ps = [], i, ang, rr;
  /* H2b 修正：起点沿视口四条边均匀撒（含四角），不是圆环 —— 圆环半径压不过
     半屏对角线，四角永远空。x/y 取 [0,W]/[0,H]，再向外推 40px，让粒子从
     屏外一点点飞进来；终点仍是 mark 周围一圈。四条边各出 N/4 颗。 */
  for (i = 0; i < N; i++) {
    var side = i % 4, t = Math.random();
    var x0, y0;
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

  var t0 = (window.performance && performance.now) ? performance.now() : Date.now();
  function ease(u) { return u * u * (3 - 2 * u); }
  function frame(now) {
    if (!boot.parentNode) return;          /* 遮罩已被 app-boot.js 摘掉 */
    var t = now - t0, alive = false;
    ctx.clearRect(0, 0, W, H);
    for (var i = 0; i < N; i++) {
      var p = ps[i], x, y, a;
      var u = (t - T0 - p.dl) / (T_FLIGHT * p.w);
      if (u <= 0) { x = p.x0; y = p.y0; a = 0.55; alive = true; }
      else if (u >= 1) {
        x = p.x1; y = p.y1;
        a = 1 - (t - T0 - p.dl - T_FLIGHT * p.w) / T_FADE;
        if (a > 0) alive = true;
      } else {
        var e = ease(u);
        x = p.x0 + (p.x1 - p.x0) * e;
        y = p.y0 + (p.y1 - p.y0) * e;
        a = 0.55 + 0.25 * Math.sin(Math.PI * u);
        alive = true;
      }
      if (a <= 0.01) continue;
      ctx.globalAlpha = Math.min(a, 1) * 0.5;
      ctx.fillStyle = "rgba(" + tints[p.ti] + ",1)";
      ctx.beginPath();
      ctx.arc(x, y, p.sz, 0, 6.28318);
      ctx.fill();
    }
    ctx.globalAlpha = 1;
    if (alive) requestAnimationFrame(frame);
    else ctx.clearRect(0, 0, W, H);
  }
  requestAnimationFrame(frame);
})();
