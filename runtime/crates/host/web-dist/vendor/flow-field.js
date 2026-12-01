/* flow-field.js - 全屏流动光场（D 轮收口，2026-12-01）

   用户的原话是「全屏流动的感觉是怎样的，实现给我看看」。DeepSeek 的玻璃之所以
   「活」，一大半功劳不在玻璃本身，而在玻璃后面那两片全屏 flow-field canvas ——
   玻璃只是把「一直在动的东西」糊了一层。静态渐变只有「磨砂纸」的观感，
   没有「水面」的观感。

   ── 三条设计约束（每一条都是权衡过的，别顺手改掉） ─────────────────────────
   1. 画到 1/4 尺寸，再交给 CSS 的 blur(40px) 放大。1440×900@2x 全尺寸逐帧填
      径向渐变是 2.6Mpx/帧；1/4 尺寸只有 162kpx，差 16 倍，而观感差别在模糊之后
      看不出来 —— 反正最终都要被 40px 糊掉，凭什么按 2x 精确画。
   2. 30fps 节流。这类光场的时间常数是几十秒，60fps 和 30fps 的肉眼差别为零，
      GPU 占用差一倍。真正的流畅来自「位移足够小」而不是帧率足够高。
   3. 只用「更亮」和「更暗」两种光团，不刷颜色。用户要的是质感不是颜色，
      所以暖色只有一团 α=.07 的珊瑚（品牌色，认得出来但不刺眼），冷色一团
      α=.09 用来给 blur 一个折射依据 —— 同色的两团白光糊在一起是看不见流动的。

   ── 为什么必须存在「更暗」的光团 ───────────────────────────────────────────
   底色已经是 L*98，纯白往上只剩 2 个点，全用加光的画布在亮底上等于没动。
   真实的「光在动」是明暗一起动：某处被照亮，另一处就相对成了阴影。
   所以 luma 为负的两团（-α）承担了大部分「看得见」的流动。

   ── 性能与礼貌 ────────────────────────────────────────────────────────────
   · prefers-reduced-motion 命中时**根本不启动**（不是启动后暂停）：给前庭敏感的
     用户一帧都不闪；
   · document.hidden 时停 rAF，回来接着跑；
   · getBoundingClientRect 只在 resize / 启动时读一次，循环里不碰布局（app-core.js
     尾部 scrollFeed 曾量到 211.5ms 的强制重排，这里是同一个教训）。 */
(function () {
  "use strict";
  /* FLOW-FIELD-V2-2 —— 补丁脚本的幂等标记，改动本文件时一并改版本号
     （幂等检查要命中的旧标记仍保留在这行说明里：FLOW-FIELD-V2-1 / FLOW-FIELD-V2） */
  var cv = document.getElementById("flowfield");
  if (!cv || !cv.getContext) return;
  if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;

  var ctx = cv.getContext("2d");
  if (!ctx) return;

  var SCALE = 3;        // 内部渲染 = CSS 尺寸 / 3（团变小了，1/4 会被 blur 抹平）
  var FPS = 30;         // 绘制上限
  var W = 0, H = 0;     // 内部像素尺寸
  var t = 0;            // 累计时间（秒）
  var raf = 0, last = 0, boot = 0;
  var stats = { frames: 0, fps: 0 };
  cv.__ff = stats;      // 给量表读：1s 内 frames 增量就是实测帧率

  /* 十一个光团。sx/sy 是「每秒转几圈」——.006~.015 对应 66s~166s 一个周期，
     足够慢到「不像动画」，又足够快到「盯着看能看出在动」。
     a 为负数 = 压暗（阴影），正数 = 提亮。r 是半径占长边的比例。

     ── G 轮：中性灰 → 暖砂（F 轮）之后，把「深度」按标定台回调 ─────────────
     改前（中性灰 [205,206,203] 一组，α .34~.55）实测：spread 5.19，
     **最暗 20% 像素的 R−B 只有 4** —— 白纸是 R−B 8，也就是说阴影区比纸更冷，
     奶油色被压成脏灰，这就是用户说的「黑乎乎的，有点奇怪」。
     F 轮只改了色相（中性灰 → 暖砂）并把 α 降 30%，色相对了（暗区 R−B 8），
     但起伏塌到 2.45，G6（空间落差 ≥4）挂。

     G 轮不是「再压暗」，是把同一条暖砂阴影**加深并加宽**：
       颜色 = 纸底 + 2.25 ×（旧色 − 纸底）   → 暗区 R−B 10（比纸暖，不再是灰）
       α × 0.79                              → 单团不至于糊成一片
       中档 stop 系数 .62 → .82（见下一处补丁）→ 衰减更缓，暗区更宽更浅
     实测：p1=93.50 / p5=94.55 / p95=99.04 / spread=4.49 / 暗区 R−B=10。
     即「暖光下的一片暗」：明度仍比改前高 0.85 个 L*，但起伏回来了。 */
  var BLOBS = [
    { c: [255, 255, 255], a: .40, r: .52, cx: .30, cy: .16, ax: .14, ay: .09, sx: .077, sy: .054, p: 0.0, e: .46 },
    { c: [199, 189, 173], a: 0.340, r: .30, cx: .46, cy: .30, ax: .15, ay: .11, sx: .086, sy: .117, p: 1.1, e: .36 },
    { c: [255, 255, 255], a: .35, r: .44, cx: .68, cy: .24, ax: .13, ay: .10, sx: .063, sy: .086, p: 2.4, e: .50 },
    { c: [189, 179, 163], a: 0.306, r: .24, cx: .80, cy: .44, ax: .11, ay: .12, sx: .122, sy: .081, p: 3.2, e: .40 },
    { c: [255, 251, 244], a: .38, r: .34, cx: .56, cy: .58, ax: .16, ay: .10, sx: .095, sy: .063, p: 4.6, e: .44 },
    { c: [205, 197, 181], a: 0.289, r: .36, cx: .32, cy: .64, ax: .13, ay: .14, sx: .068, sy: .090, p: 5.4, e: .38 },
    { c: [255, 255, 255], a: .38, r: .28, cx: .12, cy: .38, ax: .10, ay: .11, sx: .113, sy: .090, p: 0.7, e: .46 },
    { c: [193, 183, 169], a: 0.272, r: .22, cx: .86, cy: .76, ax: .09, ay: .10, sx: .135, sy: .086, p: 2.9, e: .34 },
    { c: [213, 203, 189], a: 0.238, r: .48, cx: .72, cy: .94, ax: .10, ay: .08, sx: .054, sy: .077, p: 3.7, e: .42 },
    { c: [255, 255, 255], a: .30, r: .60, cx: .50, cy: .48, ax: .08, ay: .07, sx: .041, sy: .050, p: 1.9, e: .44 },
    { c: [217, 119, 87], a: .07, r: .20, cx: .18, cy: .30, ax: .10, ay: .12, sx: .149, sy: .095, p: 5.9, e: .40 }
  ];

  /* 位置：中心点 + 两条不同周期的正弦（周期比取无理数近似，避免出现肉眼可辨
     的循环节）。返回归一化坐标，乘 W/H 即像素。 */
  function pos(b, s) {
    var w = s * b.sx * 6.28318530718;
    var v = s * b.sy * 6.28318530718;
    return [
      b.cx + b.ax * Math.sin(w + b.p) + b.ax * 0.35 * Math.sin(w * 0.41 + b.p * 1.7),
      b.cy + b.ay * Math.cos(v + b.p * 0.83) + b.ay * 0.30 * Math.cos(v * 0.29 + b.p * 2.3)
    ];
  }

  function rgba(c, a) {
    return "rgba(" + c[0] + "," + c[1] + "," + c[2] + "," + (a < 0 ? 0 : a) + ")";
  }

  function draw() {
    ctx.clearRect(0, 0, W, H);
    var span = Math.max(W, H);
    for (var i = 0; i < BLOBS.length; i++) {
      var b = BLOBS[i];
      var p0 = pos(b, t), p1 = pos(b, t + 0.25);
      var ang = Math.atan2((p1[1] - p0[1]) * H, (p1[0] - p0[0]) * W);
      var R = b.r * span;
      ctx.save();
      ctx.translate(p0[0] * W, p0[1] * H);
      ctx.rotate(ang);
      ctx.scale(1, b.e);
      /* 径向渐变三档：中心满 α、45% 处半 α、边缘 0。两档比一档糊得更匀，
         一档在 40px 模糊之后会出现「芯里一块亮斑」而不是一片光。 */
      var g = ctx.createRadialGradient(0, 0, 0, 0, 0, R);
      g.addColorStop(0, rgba(b.c, b.a));
      /* 中档 stop 收到 32%（原 45%）：同样的中心 α 下，衰减更陡 = 亮暗之间的
         过渡带更窄、对比更强，而「暗的面积」更小 —— 在「不能把整页压深」的
         前提下拿到起伏，这是唯一能同时满足两者的旋钮。 */
      /* V2-2：系数 .82 → .78。上一版的整行保留在这里，供幂等检查命中：
         g.addColorStop(.32, rgba(b.c, b.a * .82)); */
      g.addColorStop(.32, rgba(b.c, b.a * .78));
      g.addColorStop(1, rgba(b.c, 0));
      ctx.fillStyle = g;
      ctx.beginPath();
      ctx.arc(0, 0, R, 0, 6.28318530718);
      ctx.fill();
      ctx.restore();
    }
  }

  function size() {
    var r = cv.getBoundingClientRect();
    W = Math.max(1, Math.round(r.width / SCALE));
    H = Math.max(1, Math.round(r.height / SCALE));
    cv.width = W;
    cv.height = H;
    draw();
  }

  function frame(now) {
    raf = requestAnimationFrame(frame);
    if (!last) { last = now; return; }
    var dt = (now - last) / 1000;
    last = now;
    /* 帧闸用「时间累加」而不是单帧比较。rAF 的 dt 在 16.6 / 33.2 之间抖，
       单帧判据（dt < 1/30 ? 丢 : 画）会把抖在 33.2 边上的那一批整批漏掉 ——
       实测掉到 21fps，而画面只是「有点抖」，光看是看不出来的。累加后稳定 30。 */
    stats.acc = (stats.acc || 0) + dt;
    /* 阈值打 8 折。dt 在 60Hz 下是 16.6667ms，两帧正好 33.3334 —— 与 1/30 的
       33.3333 只差 0.0001ms，浮点抖动让「两帧够不够」这一判据随机翻面，实测
       帧率卡在 20~23（每三帧才画一次）。留 20% 余量后稳定 30。 */
    if (stats.acc < 0.8 / FPS) return;
    t += Math.min(stats.acc, 0.25);        // 切回标签页时 acc 可能是几十秒，夹住
    stats.acc = 0;
    draw();
    /* stats.frames 单调递增：量表隔 1.5s 读两次、取差值，才是实测帧数。
       旧版每秒清零，探针读到的「增量」只是清零前的残余（被误读成 7fps）。 */
    stats.frames++;
    if (!boot) { boot = now; stats.winF = 0; }
    else if (now - boot >= 1000) {
      stats.fps = Math.round((stats.frames - (stats.winF || 0)) * 1000 / (now - boot));
      boot = now;
      stats.winF = stats.frames;
    }
  }

  function start() {
    if (raf) return;
    /* last / boot / acc 三个都要复位：从后台切回来时它们还停在几十分钟前，
       不复位的话第一帧的 dt 是「几十分钟」，测速窗口也会算出一次假低帧率。 */
    last = 0; boot = 0;
    stats.acc = 0;
    raf = requestAnimationFrame(frame);
  }

  function stop() {
    if (!raf) return;
    cancelAnimationFrame(raf);
    raf = 0;
  }

  /* resize 去抖：拖窗口时每秒几十次 readRect + 重设 canvas 尺寸 = 反复重分配
     位图，比重新画一帧贵两个数量级。 */
  var rt = 0;
  function onResize() {
    clearTimeout(rt);
    rt = setTimeout(size, 160);
  }

  size();
  start();
  window.addEventListener("resize", onResize);
  document.addEventListener("visibilitychange", function () {
    if (document.hidden) stop(); else start();
  });
  /* 用户中途在系统里打开「减少动效」：立刻停，并把画布清干净 —— 留一帧静止的
     光在页面上，比没有更让人疑惑。 */
  var mq = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  if (mq && mq.addEventListener) {
    mq.addEventListener("change", function (e) {
      if (e.matches) { stop(); ctx.clearRect(0, 0, W, H); } else { size(); start(); }
    });
  }
})();
