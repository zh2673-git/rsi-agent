/* app-wordmark.js - 背景水印 V2（G4b，2026-12-01）
   【WORDMARK-V2】

   V1 的做法是「正中一个大字 + 一层整词探照光 + 小簇整体推开」，用户三条反馈全在
   这三处，所以 V2 是重写而不是调参：

   1. 大字去两侧。位置与字号都由**实测**决定，不写 vw 猜值：
      正文栏 rect（#feed）→ 左右空白栏宽 → 反解字号（先量 100px 整句宽度）。
      空白栏 < 96px 就不画大字，宁缺勿压正文。
   2. 放大镜雪花 = **逐字母**推开。每个字母有自己的基准中心、自己的抖动方向、
      自己的自转方向：位移按 (1-d/R)^2 衰减，越近推得越远，同时放大 1.30 倍、
      淡出到 .5 —— 放大是「镜片」，淡出+抖动是「雪花涣散」。整词而不是整块，
      所以没有「整体被选中/被照亮」的观感。
   3. 颜色交给 style.css 的 --wm-ink / --wm-ink-soft（暖陶土），本文件只按索引
      给字母写一条 alpha 斜坡，让整句有「从浓到淡」的呼吸，不是一块平色。

   性能纪律（照抄 app-gloss.js 的教训，别拆）：
     · pointermove 里不读布局、不写样式 —— 坐标先存，rAF 里一帧算一次；
     · 基准中心只在 layout() 里量一次（固定层不随页面滚动移动），事件回调里零
       getBoundingClientRect；
     · 只写 transform / opacity；离开热区的元素只在「上一帧还在」时才复位一次，
       不做每帧无脑覆写（40 个元素 × 60fps 的无谓写盘会让合成层抖动）。

   prefers-reduced-motion：不挂任何监听（水印静态存在，样式侧另有整套归零）。 */
(function () {
  "use strict";
  var reduced = window.matchMedia &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  var wm = document.getElementById("wordmark");
  if (!wm) return;

  var BIG_TEXT = "rsi-agent";
  var LET_CHARS = "rsiagent";
  /* G4f：26 → 34。散点现在会回到各自的小字母周围（见 rollScatter），每枚字
     摊到的尘少一点，字才不被糊掉；同时「散着」这一相的场上也更像一片字。 */
  var N_LET = 34;                 /* 单字母个数：左右各半 */
  var BIG_R = 190, BIG_PUSH = 30, BIG_SPIN = 13;
  var LET_R = 118, LET_PUSH = 26, LET_SPIN = 16;
  var GUTTER_MIN = 96;            /* 空白栏窄于此值 → 不画大字 */
  var LET_MIN = 56;               /* 空白栏窄于此值 → 不撒单字母 */

  var BIGS = [], LETS = [], ITEMS = [], LENS = null;
  var LR = { left: 0, top: 0 };
  var mx = -99999, my = -99999, queued = false;

  function clamp(v, a, b) { return v < a ? a : (v > b ? b : v); }
  function mk(tag, cls, txt) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (txt != null) e.textContent = txt;
    return e;
  }

  /* ── H1a：淡彩色盘 ─────────────────────────────────────────────────────
     粒子 sprite、大字渐变、小字母的色相都从这里读：--wm-tints（style.css H1a，
     竖线分隔的 RGB 三元组）。CSS 是唯一调色入口，JS 不写死颜色；变量缺失或
     写坏时用同值兜底（暖黑 + 淡蓝 + 淡紫 + 淡青）。 */
  var TINTS_FB = ["230,146,150", "234,172,126", "224,200,128", "150,199,158", "134,196,199", "146,172,219", "178,160,214"];
  var TINTS_OK = null;
  function readTints() {
    if (TINTS_OK) return TINTS_OK;
    try {
      var raw = (getComputedStyle(document.documentElement)
        .getPropertyValue("--wm-tints") || "").trim();
      var arr = raw ? raw.split("|").map(function (s) { return s.trim(); })
        .filter(function (s) { return /^\d+\s*,\s*\d+\s*,\s*\d+$/.test(s); }) : [];
      if (arr.length >= 2) TINTS_OK = arr;
    } catch (e) {}
    return TINTS_OK || TINTS_FB;
  }

  function colRect() {
    var el = document.getElementById("feed") || document.querySelector(".wrap");
    if (!el) return null;
    var r = el.getBoundingClientRect();
    return r.width >= 240 ? r : null;
  }
  /* 左沿边界：侧栏可见时用它右沿；折叠/抽屉态（占屏过半）视为 0 */
  function sideRight() {
    var sb = document.getElementById("sidebar");
    if (!sb) return 0;
    var r = sb.getBoundingClientRect();
    if (r.width < 40 || r.right > window.innerWidth * 0.55) return 0;
    return r.right;
  }

  /* ── 建 DOM（一次） ─────────────────────────────────────────────────── */
  function build() {
    var i, k, el, sp, it;
    for (i = 0; i < 2; i++) {
      el = mk("div", "wm-big");
      el.setAttribute("data-side", i ? "r" : "l");
      for (k = 0; k < BIG_TEXT.length; k++) {
        sp = mk("span", "");
        /* G4c：字符放进内层 i —— 外层 span 归指针逻辑（写 transform），内层 i 跑
           缓慢漂移的 keyframes。两层分开是硬约束：CSS 动画的优先级高于行内 style，
           动画若挂在外层，「放大镜推开」会在大字上整体失效（小字母一直是这么分层的）。 */
        var bn = mk("i", "", BIG_TEXT.charAt(k));
        sp.appendChild(bn);
        /* alpha 斜坡：.175 → .099，整句有方向感，不是一块平色。
           G4b2 已用 !important 把这段压平（配色统一）；这里保留原写法，让
           「压平 / 放开」只由 CSS 一处决定，不在 JS 里埋第二条真相。 */
        sp.style.color = "rgba(176, 92, 58, " + (0.175 - k * 0.0095).toFixed(3) + ")";
        /* 每个字母都有自己的周期 / 相位 / 起点高度 / 字距让位 / 歪斜，全部随机且
           互不同步 —— 这是「rsi-agent 不要一板一眼」的落点：静态就有 ±1.7px 的
           高低差、±1px 的字距差、±1.2° 的歪斜，不再是一排等距等高的模具字。
           量级刻意压小（见 style.css G4c 块），只在近距离看得出「不齐」。 */
        bn.style.setProperty("--bdur", (21 + Math.random() * 13).toFixed(1) + "s");
        bn.style.setProperty("--bdly", (-(Math.random() * 21)).toFixed(1) + "s");
        bn.style.setProperty("--bly", (Math.random() * 0.06 - 0.03).toFixed(4) + "em");
        bn.style.setProperty("--bdy", (0.010 + Math.random() * 0.018).toFixed(4) + "em");
        bn.style.setProperty("--brot", (Math.random() * 2.4 - 1.2).toFixed(2) + "deg");
        bn.style.setProperty("--bdr", (Math.random() * 0.6 - 0.3).toFixed(2) + "deg");
        bn.style.marginLeft = (Math.random() * 0.036 - 0.018).toFixed(3) + "em";
        /* H1a：聚成大字时每个字符从淡彩色盘随机取一色 —— 随机的是色相不是墨量，
           渐变形状（.008~.052）沿用 G4 的暖黑版；行内 background-image 覆盖
           CSS 那条暖黑渐变（普通规则 < 行内样式），text-fill-color: transparent
           仍在 CSS，绘制走的始终是这张背景图。 */
        var tts = readTints();
        var tc = tts[(Math.random() * tts.length) | 0];
        bn.style.backgroundImage = "linear-gradient(180deg," +
          " rgba(" + tc + ", .008) 0%, rgba(" + tc + ", .046) 30%," +
          " rgba(" + tc + ", .052) 52%, rgba(" + tc + ", .034) 78%," +
          " rgba(" + tc + ", .006) 100%)";
        el.appendChild(sp);
        it = { el: sp, r: BIG_R, push: BIG_PUSH, spin: BIG_SPIN,
               let: false, big: el,
               jit: Math.random() * 1.5 - 0.75,
               dir: Math.random() < 0.5 ? -1 : 1, baseOp: "", on: false };
        sp.__wm = it;
        ITEMS.push(it);
      }
      /* G4d 粒子层：大字由一堆小字母错落堆出来。挂在 .wm-big 内部，所以跟着父层的
         缓漂一起走，不用第二条动画；absolute 定位不参与 inline 排版，layout() 里
         「量 100px 句宽再反解字号」完全不受影响。 */
      el.appendChild(mk("canvas", "wm-dots"));
      wm.appendChild(el);
      BIGS.push(el);
    }
    /* 【G4f】单字母不再是一层「一直在」的装饰 —— 它们是**散开态的具形**：
       大字散掉之后屏幕上那些小字就是它们，聚拢时就是它们被吸走。
       所以必须挂进 .wm-big 内部：①跟着大字一起漂、一起换带，散点的聚簇中心与字母的
       版面位置同源，不用第二条补偿 transform；②大字被 display:none 掉时它们一起消失。
       元素用 <b> 而不是 <span>：`#wordmark .wm-big > span` 是底字那一排的规则
       （渐变裁切 + text-fill-color: transparent），小字母吃进去就看不见了。 */
    for (i = 0; i < N_LET; i++) {
      var bpar = BIGS[i % 2];
      el = mk("b", "wm-let");
      var li = mk("i", "", LET_CHARS.charAt(i % LET_CHARS.length));
      /* H1a：小字母同样吃淡彩色盘；墨量走 CSS 变量 --wm-let-ta（缺省 .26），
         JS 只写 RGB —— 调墨量仍然只改 style.css。行内 color 写在内层 i 上：
         G4b2 的 .wm-let color 规则不命中子元素，行内值直接生效。 */
      li.style.color = "rgba(" + readTints()[(Math.random() * readTints().length) | 0] +
        ", var(--wm-let-ta, .26))";
      el.appendChild(li);
      bpar.appendChild(el);
      if (!bpar.__lets) bpar.__lets = [];
      bpar.__lets.push(el);
      LETS.push(el);
      it = { el: el, r: LET_R, push: LET_PUSH, spin: LET_SPIN,
             let: true, big: null, bpar: bpar,
             jit: Math.random() * 1.5 - 0.75,
             dir: Math.random() < 0.5 ? -1 : 1, baseOp: "", on: false, hid: false };
      el.__wm = it;
      ITEMS.push(it);
    }
    LENS = mk("div", "wm-lens");
    wm.appendChild(LENS);
  }

  /* ── 大字粒子化：字形 → 点阵 → 一堆小字母 ─────────────────────────────────
     【G4e】从「一次画死的静态位图」改成「活着的一堆粒子」：采样部分沿用 G4d（真实
     排版做掩膜），每个点额外记住**自己属于哪个字形**（按 span 中心 x 就近归属）、
     自己的字号桶 / 字符 / 初相 / 散点 —— 于是「第 3 个字母先聚、第 1 个字母后聚」
     成立，「散掉再来一次」也成立。

     为什么仍是 canvas 而不是 DOM：两枚共 14 个字形按 ~7px 采样是 400~500 个点，每个
     点一个 <span> 就是 500 个参与样式计算与动画的对象。这里预先按 4 个字号桶把 7 个
     字符各烤一张小图（共 28 张），每帧只是一次 setTransform + 一次 drawImage —— 热
     路径上没有 font 字符串解析（那是 canvas 里最贵的一步）。

     采样：逐 span 取 rect（此刻 transform 全是 none），按 rect 把该字符 fillText 到
     同尺寸离屏画布，再读 alpha 取点。字距让位、基线错落、负 letter-spacing 自动对上，
     不用自己算字体度量。基线用 fontBoundingBoxAscent 反推。

     纵向 alpha 斜坡改成以**字形包围盒**为基准：G4e 把画布外扩到 ±0.88em / ±1.05em
     给散点留地方，若还拿画布高度当基准，字本身只占中间一半，两端就再也化不出去了
     —— 那正是「没构成的地方渐变进纸色」这条反馈的唯一落点。

     返回 state 给 cycleAttach()；reduce 下只画一张静态帧并返回 null（那里不要动画）。 */
  function paintDots(big, cv, F) {
    if (!F) return null;
    var cs = getComputedStyle(big);
    var dpr = Math.min(window.devicePixelRatio || 1, 2);
    var cr = cv.getBoundingClientRect();
    var bw = Math.max(1, Math.round(cr.width));
    var bh = Math.max(1, Math.round(cr.height));
    cv.width = Math.round(bw * dpr);
    cv.height = Math.round(bh * dpr);
    var ctx = cv.getContext("2d");
    if (!ctx) return null;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, bw, bh);

    var mask = document.createElement("canvas");
    mask.width = cv.width;
    mask.height = cv.height;
    var mc = mask.getContext("2d");
    if (!mc) return null;
    mc.setTransform(dpr, 0, 0, dpr, 0, 0);
    mc.fillStyle = "#000";
    mc.textBaseline = "alphabetic";
    var ff = cs.fontWeight + " " + cs.fontSize + " " + cs.fontFamily;
    mc.font = ff;
    var m = mc.measureText("Hx");
    var asc = m.fontBoundingBoxAscent, dsc = m.fontBoundingBoxDescent;
    var base;
    if (asc > 0 && dsc >= 0) base = (F - asc - dsc) / 2 + asc;
    else base = F * 0.78;
    var spans = big.querySelectorAll("span"), i, r;
    var cxs = [], by0 = 1e9, by1 = -1e9;
    for (i = 0; i < spans.length; i++) {
      r = spans[i].getBoundingClientRect();
      mc.fillText(spans[i].textContent.charAt(0), r.left - cr.left, r.top - cr.top + base);
      cxs.push(r.left - cr.left + r.width * 0.5);
      if (r.top - cr.top < by0) by0 = r.top - cr.top;
      if (r.bottom - cr.top > by1) by1 = r.bottom - cr.top;
    }
    if (!(by1 > by0)) { by0 = 0; by1 = bh; }

    /* 取点：网格 stride 跟着字号走，字号小点阵才不至于糊成一片 */
    var img = mc.getImageData(0, 0, cv.width, cv.height).data;
    var stride = Math.max(3.4, F * 0.072);
    var step = Math.max(2, Math.round(stride * dpr));
    var x, y, a3, pts = [], wpx = cv.width;
    for (y = 0; y < cv.height; y += step) {
      for (x = 0; x < wpx; x += step) {
        a3 = (y * wpx + x) * 4 + 3;
        if (img[a3] > 128 && Math.random() > 0.12) pts.push(x / dpr, y / dpr);
      }
    }
    if (!pts.length) return null;

    var ink = (getComputedStyle(document.documentElement)
      .getPropertyValue("--wm-dot-ink") || "38,37,30").trim() || "38,37,30";
    var q, tx, ty, tt, al, bi, bd, d2;
    var dots = [];
    var TT = readTints().length;   /* H1a：淡彩色盘份数（sprite 索引的第三维） */
    for (i = 0; i < pts.length; i += 2) {
      tx = pts[i] + (Math.random() - 0.5) * stride * 0.8;
      ty = pts[i + 1] + (Math.random() - 0.5) * stride * 0.8;
      tt = clamp((ty - by0) / (by1 - by0), 0, 1);
      /* 两端淡中间实：字形上下沿化进纸色。系数与 G4d 同量级（.15~.35），
         只是基准从「画布高」换成「字形高」。 */
      /* G4e-4：0.24/0.86 → 0.26/1.05。G4d 的斜坡拿画布高当基准（字只占中间三成，
         sin 均值 ≈0.95），换成以字形包围盒为基准后均值只有 2/π≈0.64 —— 梯度形状是
         用户要的，但总墨不该跟着掉三成，这里把幅度补回来（均值 0.93，约 +18%）。 */
      al = (0.15 + Math.random() * 0.20) * (0.26 + 1.05 * Math.sin(Math.PI * tt));
      bi = 0; bd = 1e9;
      for (q = 0; q < cxs.length; q++) {
        d2 = Math.abs(cxs[q] - pts[i]);
        if (d2 < bd) { bd = d2; bi = q; }
      }
      dots.push({
        tx: tx, ty: ty, gi: bi, al: al,
        b: (Math.random() * 4) | 0,
        ci: (Math.random() * 7) | 0,
        ti: (Math.random() * TT) | 0,
        rotT: (Math.random() - 0.5) * 0.8,
        rotS: 0,
        ph: Math.random() * 6.283,
        dp: Math.random() * 450,
        sx: tx, sy: ty, x: tx, y: ty, a: al, rot: 0
      });
    }

    var st = {
      big: big, cv: cv, ctx: ctx, dpr: dpr, w: bw, h: bh, F: F,
      ink: ink, fam: cs.fontFamily, dots: dots, spans: spans,
      sprites: null, rank: [], rdp: [], rev: [], phase: "", fixed: null,
      bb: null
    };
    st.tn = readTints().length;   /* H1a：sprite 索引的 tint 维度，blit 用 */
    st.sprites = makeSprites(F, dpr, cs.fontFamily);
    if (reduced) { blitStatic(st); return null; }
    return st;
  }

  /* H1a：4 个字号桶 × 7 个字符 × N 个淡彩 tint = 28N 张小图。
     桶的意义不变：每帧只换 globalAlpha 与矩阵，不逐粒子解析 font 字符串；
     tint 是索引的第三维（blit 里 (b*7+ci)*TN+ti），不是每帧换 fillStyle ——
     那样会打断 canvas 状态机，28N 张图仍是纯 drawImage。 */
  function makeSprites(F, dpr, fam) {
    var CH = "rsiagent", base = Math.min(7, Math.max(3.2, F * 0.095));
    var tints = readTints(), TN = tints.length;
    var out = [], b, c, t, sz, w, h, cn, g;
    for (b = 0; b < 4; b++) {
      sz = base * (0.74 + b * 0.21) * dpr;
      for (c = 0; c < 7; c++) {
        for (t = 0; t < TN; t++) {
          w = Math.ceil(sz * 1.15 + 6 * dpr);
          h = Math.ceil(sz * 1.45 + 6 * dpr);
          cn = document.createElement("canvas");
          cn.width = w; cn.height = h;
          g = cn.getContext("2d");
          if (!g) { out.push(null); continue; }
          g.font = "650 " + sz.toFixed(1) + "px " + fam;
          g.textAlign = "center";
          g.textBaseline = "middle";
          g.fillStyle = "rgba(" + tints[t] + ",1)";
          g.fillText(CH.charAt(c), w / 2, h / 2);
          out.push({ cv: cn, w: w, h: h });
        }
      }
    }
    return out;
  }

  function blitStatic(st) {
    for (var i = 0; i < st.dots.length; i++) {
      var p = st.dots[i];
      p.x = p.tx; p.y = p.ty; p.a = p.al; p.rot = p.rotT;
    }
    blit(st);
  }

  /* 画一帧。只擦「上一帧与这一帧的并集包围盒」而不是整块画布 —— 聚合成完整字形时
     粒子的实际占位只有画布的 1/3，整块擦（994×590 设备像素 ×2 枚 ×55fps）是这里
     唯一可能变成瓶颈的地方。 */
  function blit(st) {
    var ctx = st.ctx, dpr = st.dpr, i, p, sp, co, si;
    var x0 = 1e9, y0 = 1e9, x1 = -1e9, y1 = -1e9;
    for (i = 0; i < st.dots.length; i++) {
      p = st.dots[i];
      if (p.a <= 0.004) continue;
      if (p.x < x0) x0 = p.x;
      if (p.x > x1) x1 = p.x;
      if (p.y < y0) y0 = p.y;
      if (p.y > y1) y1 = p.y;
    }
    var b = st.bb;
    if (b) {
      if (b.x0 < x0) x0 = b.x0;
      if (b.y0 < y0) y0 = b.y0;
      if (b.x1 > x1) x1 = b.x1;
      if (b.y1 > y1) y1 = b.y1;
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    if (x1 >= x0 && y1 >= y0) {
      ctx.clearRect((x0 - 14) * dpr, (y0 - 14) * dpr,
                    (x1 - x0 + 28) * dpr, (y1 - y0 + 28) * dpr);
    }
    for (i = 0; i < st.dots.length; i++) {
      p = st.dots[i];
      if (p.a > 0.004) {
        sp = st.sprites[(p.b * 7 + p.ci) * st.tn + p.ti];
        if (sp) {
          co = Math.cos(p.rot); si = Math.sin(p.rot);
          ctx.globalAlpha = p.a > 1 ? 1 : p.a;
          ctx.setTransform(co, si, -si, co, p.x * dpr, p.y * dpr);
          ctx.drawImage(sp.cv, -sp.w * 0.5, -sp.h * 0.5);
        }
      }
    }
    ctx.globalAlpha = 1;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    st.bb = (x1 >= x0 && y1 >= y0) ? { x0: x0, y0: y0, x1: x1, y1: y1 } : null;
  }

  /* ── 排版（resize / 首次） ───────────────────────────────────────────── */
  function layout() {
    if (wm.clientWidth < 40) return;
    LR = wm.getBoundingClientRect();
    var col = colRect(), i, k, el, it, r, w, F, sbR, gl, gr, g, bigOn, cv;

    if (!col) {
      for (i = 0; i < ITEMS.length; i++) ITEMS[i].skip = true;
      if (LENS) LENS.classList.remove("on");
      return;
    }
    sbR = sideRight();
    gl = col.left - sbR;                       /* 左空白栏宽 */
    gr = window.innerWidth - col.right;        /* 右空白栏宽 */
    g = Math.min(gl, gr);
    bigOn = g >= GUTTER_MIN;

    for (i = 0; i < 2; i++) {
      el = BIGS[i];
      /* G4d：.wm-big 里现在还有粒子 canvas（没有 __wm），不能无脑取 .skip */
      for (k = 0; k < el.children.length; k++) {
        if (el.children[k].__wm) el.children[k].__wm.skip = !bigOn;
      }
      if (!bigOn) { el.style.display = "none"; continue; }
      el.style.display = "block";
      /* 先量基准句宽，再反解字号 —— 不猜字符宽度系数。
         目标宽度恒 ≤ (空栏宽 - 空档)，所以大字**不会**溢到侧栏底下或正文栏上：
         上一版用「可借正文栏 28px 内边距」的结果是左侧多出 17px 钻到侧栏半透明
         玻璃后面，看着像被裁了一半（实测 left 275 / 侧栏右沿 300）。 */
      var gap = Math.max(4, g * 0.03);
      var wTarget = Math.max(48, g - gap * 2);
      el.style.fontSize = "100px";
      w = el.getBoundingClientRect().width || 1;
      F = clamp(wTarget * 100 / w, 20, Math.min(150, window.innerHeight * 0.19));
      el.style.fontSize = F.toFixed(1) + "px";
      w = el.getBoundingClientRect().width;
      /* 贴着正文栏外沿：左枚右对齐、右枚左对齐，垂直一上一下 */
      var xv = i ? (col.right + gap) : (col.left - gap - w);
      el.style.left = (xv - LR.left).toFixed(1) + "px";
      /* G4e：竖排位置改成每轮可重掷的 __ty（首帧仍取原来的 0.19 / 0.60） */
      el.__y0 = -LR.top;
      /* G4g：首帧也随机 —— 原来左 0.19 / 右 0.60 是写死的，一眼就看得出是「上下一对」。 */
      if (el.__ty == null) el.__ty = pickBand(F);
      el.style.top = (window.innerHeight * el.__ty - F * 0.5 + el.__y0).toFixed(1) + "px";
      el.__f = F;                     /* 粒子和字号同一趟拿到，paintDots 不必重量 */
    }

    /* 【G4f】小字母撒在**画布的坐标系**里：它们的中心就是散点回落的聚簇中心，
       所以「散掉的小字」和「聚拢的粒子」是同一位置上的同一件事，不必二次对齐。
       字号 13~19（原来 9~15，读不出是字母）；墨量走 --wm-let-ink，不再写 inline
       color（那一行早被 G4b2 的 !important 压掉了，是死代码）。
       两枚画布的 rect 先一次性读完再写样式 —— 循环里读一次写一次会每轮强制回流。 */
    var boxR = [], cvsR = [];
    for (i = 0; i < 2; i++) {
      cv = BIGS[i].querySelector(".wm-dots");
      boxR[i] = (BIGS[i].style.display === "none" || !cv) ? null
        : BIGS[i].getBoundingClientRect();
      cvsR[i] = boxR[i] ? cv.getBoundingClientRect() : null;
    }
    for (i = 0; i < LETS.length; i++) {
      el = LETS[i];
      it = el.__wm;
      var sd2 = i % 2, brr = boxR[sd2], crr = cvsR[sd2];
      if (!brr || !crr) { el.style.display = "none"; it.skip = true; continue; }
      el.style.display = "block";
      it.skip = false;
      var lox = crr.left - brr.left, loy = crr.top - brr.top;
      var lww = Math.max(1, crr.width), lhh = Math.max(1, crr.height);
      /* 画布两侧各有 1.35em 的外扩带，靠正文那侧的那条**不许用**（压到正文栏上
         是用户最早那条反馈）。H5 起这条口径和 placeLets 一致：可用带按 side 单边
         算 —— 左枚让开右带、右枚让开左带，这样「画布外扩」才真的变成「小字母
         和尘能铺得更开」。两端仍各内缩 26px（一枚字 + 一圈尘的半径）。 */
      var inL = Math.max(0, brr.left - crr.left);
      var inR = Math.max(0, crr.right - brr.right);
      var px0 = (sd2 ? inL : 0) + 26, px1 = lww - (sd2 ? 0 : inR) - 26;
      if (px1 <= px0 + 20) { px0 = 26; px1 = lww - 26; }
      BIGS[sd2].__inL = inL;
      BIGS[sd2].__inR = inR;
      el.style.fontSize = (13 + Math.random() * 6).toFixed(1) + "px";
      el.style.left = (lox + px0 + Math.random() * (px1 - px0)).toFixed(1) + "px";
      el.style.top = (loy + midY() * lhh).toFixed(1) + "px";
      var inn = el.firstChild;
      inn.style.setProperty("--dur", (9 + Math.random() * 7).toFixed(1) + "s");
      inn.style.setProperty("--dly", (-(Math.random() * 9)).toFixed(1) + "s");
      inn.style.setProperty("--dx", (Math.random() * 6 - 3).toFixed(1) + "px");
      inn.style.setProperty("--dy", (Math.random() * 8 - 4).toFixed(1) + "px");
      inn.style.setProperty("--r0", (Math.random() * 16 - 8).toFixed(1) + "deg");
    }

    /* 清位移 → 强制回流 → 量基准中心 → 恢复过渡。
       不清就量到的是过渡中间值，热区会偏几十像素（V1 的探照光就在这里飘）。 */
    for (i = 0; i < ITEMS.length; i++) {
      ITEMS[i].el.style.transition = "none";
      ITEMS[i].el.style.transform = "none";
    }
    void wm.offsetWidth;
    for (i = 0; i < ITEMS.length; i++) {
      it = ITEMS[i];
      if (it.skip) { it.cx = it.cy = -99999; it.on = false; continue; }
      r = it.el.getBoundingClientRect();
      it.cx = r.left + r.width * 0.5;
      it.cy = r.top + r.height * 0.5;
      it.on = false;
    }
    for (i = 0; i < ITEMS.length; i++) ITEMS[i].el.style.transition = "";

    /* G4d 粒子：放在最后画 —— 此刻所有 span 的 transform 都是 none，掩膜取到的
       是真实排版位置。只在 resize/首次时画一次，指针移动不重画。 */
    for (i = 0; i < 2; i++) {
      cv = BIGS[i].querySelector(".wm-dots");
      if (!cv) continue;
      if (BIGS[i].style.display === "none") { cv.style.display = "none"; continue; }
      cv.style.display = "block";
      BIGS[i].__cyc = paintDots(BIGS[i], cv, BIGS[i].__f);
      if (BIGS[i].__cyc) cycleAttach(BIGS[i], i, BIGS[i].__cyc);
    }
  }

  /* ── 聚散时间轴（G4e）────────────────────────────────────────────────────
     用户要的不再是「一直在的粒子云」，而是一次小演出：

       小字母散在各处 → 各自慢慢聚成大字母（一个字母一个字母地成型，顺序随机）
       → 七个字母都到齐，整词完整 → 停一下，其间一道纸白光斜着扫过
       → 再散掉 → 换一处竖排位置、换一个成型顺序，重来

     为什么写在 app-wordmark.js 里而不是再加一个 vendor 脚本：字号反解、掩膜采样、
     热区中心、reduce 归零都在这个文件里，另起一份就是抄第二遍，两份必然漂。

     时间轴（局部时间 ms；P 由 CSS 的 --wm-cycle 决定，默认 15s）：

          0 ─ 1700        散着（极淡，慢慢飘）
       1700 ─ 5400        聚：7 个字母各占 400ms 起跑，每个飞 1300ms
       5400 ─ 5550        收尾
       5550 ─ 8250        完整（停一下）；5700 ─ 6950 一道光斜扫
       8250 ─ 10000       散掉（每粒子带 0~450ms 随机延迟）
      10000 ─ P          空场
      右枚整体错开 P/2：一左一右轮流成形，不会同进同出（与 G4d 的「左右同相缓浮」
      不冲突 —— 那是 44s 的慢漂，这是 15s 的一次成型）。

     位置：每轮「开始聚」的那一帧重掷竖排位置（左右各自在上下两个带里随机，并且
     随机哪一侧在上），所以每次出现的位置都不一样。横向不掷 —— 横向一偏就会压到
     正文栏，那是用户最早那条反馈。

     性能：每帧只有一次并集包围盒的 clearRect + 400~500 次 setTransform/drawImage，
     没有 font 解析、没有 getBoundingClientRect；帧率按 ~55fps 限流，文档隐藏时
     让出 rAF。 */
  var CYCLE = 15000;
  var T_REST_END = 1700, T_STAGGER = 400, T_FLY = 1300, T_GLOSS_DUR = 1250;
  /* G4e-1：这几个时刻**不能写死**。第一版 T_HOLD_START 写成 5550，而 BIG_TEXT 是 9 个
     字形（r s i - a g e n t）—— 最后一个字母 4900 才起跑、6200 才到位，hold 一来它就
     被强行吸到终点，屏幕上是一眼的跳变。改成由字母数反解：最后一个飞完再留 200ms。 */
  var T_HOLD_START = T_REST_END + (BIG_TEXT.length - 1) * T_STAGGER + T_FLY + 200;
  var T_GLOSS_START = T_HOLD_START + 200;
  var T_HOLD_END = T_GLOSS_START + T_GLOSS_DUR + 1500;
  var T_REST2 = T_HOLD_END + 1750;
  /* ── H6 散点成型：时间窗 ────────────────────────────────────────────────
     散开（9350→11100）后面那段原来是空场，现在不空了：点在这里收成一个图形。
     窗口按 CYCLE 反解 —— CYCLE 会被 --wm-cycle 覆盖（在 cycleAttach 里），把
     绝对值写死的话，改周期就会溢出到下一拍的聚拢里：
       t0 → t0+fly   带 0~420ms 起跑抖动，各自飞向自己的落点
       …  → t1       成形保持一拍
       t1 → t2       松手，回到散点
       t2 → CYCLE    散着，正好接上周期绕回 t=0 的「散着」—— 换圈无接缝
     */
  function formWin() {
    var win = Math.max(1200, CYCLE - T_REST2);
    var t0 = T_REST2 + win * 0.22;
    var fly = Math.max(420, Math.min(1150, win * 0.30));
    var t2 = CYCLE - Math.max(200, win * 0.07);
    var t1 = Math.min(t2 - 560, t0 + fly + 420 + 520);
    return { t0: t0, fly: fly, t1: t1, t2: t2 };
  }
  var CYCLES = [null, null], cycRaf = 0, cycShift = 0, cycPause = 0, cycLastDraw = 0;

  /* ── H7 低频触发 ─────────────────────────────────────────────────────────
     这块原来是一条 24/7 常驻的 rAF：聚散一轮 15s 演完，之后每帧还在为一个
     亚像素抖动跑 400~500 次 drawImage。改成「演一轮、停一段」：

       awake  = 一个整周期 CYCLE + SLEEP_AT 的落点余量
       asleep = IDLE_MS（CSS 的 --wm-rest，默认 45s）

     停的那段：rAF 撤掉、三族常驻 CSS 动画 pause（style.css H7）、#wordmark
     整块静止 —— 观感上是「一张静态水印」，不是消失；指针推开与光圈照旧能用，
     因为它们走的是行内 transform，不在这三族动画里。

     时钟用 cycClock（只累加 awake 的毫秒）而不是 rAF 的 ts：停了再开，相位
     从原处接着走，不会跳一段。SLEEP_AT=900 是按默认 15s 周期挑的落点（见
     cycTick 里的注释），改 --wm-cycle 要回来核一眼。 */
  /* H8（2026-12-07）：把「用户手不在键鼠上」也当空闲。原来的睡眠只看
     cycClock 到点 + safePhase()，指针一动立刻醒 —— 但现实是「一边读一边
     微动鼠标」，于是整套聚散循环 24/7 都在跑。实测这台机器上它的成本
     是「常驻 78% 单核 vs reduce 15%」那 60 个点里的一部分。
     现在多一个条件：连续 WM_IDLE_MS 没有任何输入事件，再允许 goSleep()。 */
  var IDLE_MS = 0, SLEEP_AT = 900;
  var WM_IDLE_MS = 20000, wmIdleAt = 0, wmLastInput = 0;
  var cycClock = 0, cycLastTs = 0, sleepAt = 0;
  var asleep = false, sleepTimer = 0, pinned = 0;

  function readCycleMs() {
    var v = getComputedStyle(document.documentElement).getPropertyValue("--wm-cycle");
    var n = parseFloat(v);
    if (!n || !isFinite(n)) return 15000;
    return v.indexOf("ms") > 0 ? n : n * 1000;
  }

  /* 成型顺序：Fisher-Yates。rank[gi] = 这个字形第几个飞进来。 */
  function rollOrder(st) {
    var n = st.spans.length, a = [], i, j, t;
    for (i = 0; i < n; i++) a.push(i);
    for (i = n - 1; i > 0; i--) {
      j = (Math.random() * (i + 1)) | 0;
      t = a[i]; a[i] = a[j]; a[j] = t;
    }
    for (i = 0; i < n; i++) { st.rank[a[i]] = i; st.rdp[i] = Math.random() * 300; }
  }

  /* ── H6 散点成型：把「四散的尘」收成一个有形状的东西 ───────────────────
     反馈：「大字消散成小字母后可以不用完全乱码，可以组合成一个随机的图形，
     比如圆形、星星、三角形，或者随机组成 rsiagent 里某一个大的字母」。

     所以「散」之后还要「成」：散开照旧（那是消散的因果，不能省），散完的空场里
     这些点各自认领图形上的一个落点，收拢成形，停一拍再松开，然后换一轮。落点三类：
       ring 正圆环   star 五角星   tri 正三角形   dia 菱形（四角）
       letX rsiagent 里的一枚字母（fillText 画到离屏 canvas，按墨采样）
     图形按方位角配对落点（收拢是「一个圈在收」，不是一堆点互相穿过）；字母按 x
     配对（横平竖直更像在写字）。两类落点都是点自己在挪，不新增第二层装饰。 */
  function ringPts(cx, cy, R, k) {
    var out = [], i, a;
    for (i = 0; i < k; i++) {
      a = i / k * 6.28318;
      out.push([cx + Math.cos(a) * R, cy + Math.sin(a) * R]);
    }
    return out;
  }
  /* 沿多边形周长等分取 k 点（顶点按序给出） */
  function polyPts(vx, k) {
    var n = vx.length, L = [], tot = 0, out = [], i, j, a, b, d, s, acc, u;
    for (i = 0; i < n; i++) {
      a = vx[i]; b = vx[(i + 1) % n];
      d = Math.sqrt((b[0] - a[0]) * (b[0] - a[0]) + (b[1] - a[1]) * (b[1] - a[1]));
      L.push(d); tot += d;
    }
    for (j = 0; j < k; j++) {
      s = (j + 0.5) / k * tot; acc = 0;
      for (i = 0; i < n; i++) {
        if (s <= acc + L[i] || i === n - 1) {
          a = vx[i]; b = vx[(i + 1) % n];
          u = L[i] > 0 ? (s - acc) / L[i] : 0;
          out.push([a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u]);
          break;
        }
        acc += L[i];
      }
    }
    return out;
  }
  /* 一枚字母的落点：把笔画细化成 1px 中线，再沿中线等距落点。
     这一条是被实测逼出来的：260 枚点铺在「面」上（不管点阵还是按墨抽稀）都只是
     8px 一撮的散砂，读不出字；沿 1px 中线走，点距掉到 2~3px，和圆环同一档，
     字立刻读得出来 —— 和「一圈尘勾出一个字」是同一个道理。
     尺寸也不吃字体度量：先量墨的包围盒，再等比铺满目标框（居中、不拉伸），
     所以 a（x 高）和 g（带下伸）一样大，同一拍里换字母不会忽大忽小。 */
  function letterPts(ch, bx0, bx1, by0, by1, n, fam) {
    var S = 432, F = 240, cv2, c2, d, x, y, i, m, sk = [], m2, p, sc, ox, oy, out = [];
    var b0x = 1e9, b0y = 1e9, b1x = -1e9, b1y = -1e9, W, H, g, gx, gy, changed, guard, step, del;
    var p2, p3, p4, p5, p6, p7, p8, p9, B, A;
    cv2 = document.createElement("canvas");
    cv2.width = S; cv2.height = S;
    c2 = cv2.getContext("2d");
    if (!c2) return [];
    c2.fillStyle = "#000";
    c2.textAlign = "center";
    c2.textBaseline = "middle";
    c2.font = "600 " + F + "px " + fam;
    c2.fillText(ch, S * 0.5, S * 0.5);
    d = c2.getImageData(0, 0, S, S).data;
    m = new Uint8Array(S * S);
    for (i = 0; i < S * S; i++) m[i] = d[i * 4 + 3] > 128 ? 1 : 0;
    for (y = 0; y < S; y++) {
      for (x = 0; x < S; x++) {
        if (!m[y * S + x]) continue;
        if (x < b0x) b0x = x;
        if (x > b1x) b1x = x;
        if (y < b0y) b0y = y;
        if (y > b1y) b1y = y;
      }
    }
    if (!(b1x > b0x) || !(b1y > b0y)) return [];
    if (b0x < 1 || b0y < 1 || b1x > S - 2 || b1y > S - 2) return [];
    /* 只在墨的包围盒里细化（四周留 1px 零边）：整幅细化是几十万像素的无用工。 */
    W = b1x - b0x + 3; H = b1y - b0y + 3;
    g = new Uint8Array(W * H);
    for (gy = 1; gy < H - 1; gy++) {
      for (gx = 1; gx < W - 1; gx++) {
        g[gy * W + gx] = m[(gy - 1 + b0y) * S + (gx - 1 + b0x)];
      }
    }
    /* Zhang-Suen 细化（两遍一轮，直到不再删点） */
    changed = true; guard = 0;
    while (changed && guard++ < 40) {
      changed = false;
      for (step = 0; step < 2; step++) {
        del = [];
        for (gy = 1; gy < H - 1; gy++) {
          for (gx = 1; gx < W - 1; gx++) {
            if (!g[gy * W + gx]) continue;
            p2 = g[(gy - 1) * W + gx]; p3 = g[(gy - 1) * W + gx + 1];
            p4 = g[gy * W + gx + 1]; p5 = g[(gy + 1) * W + gx + 1];
            p6 = g[(gy + 1) * W + gx]; p7 = g[(gy + 1) * W + gx - 1];
            p8 = g[gy * W + gx - 1]; p9 = g[(gy - 1) * W + gx - 1];
            B = p2 + p3 + p4 + p5 + p6 + p7 + p8 + p9;
            if (B < 2 || B > 6) continue;
            A = (!p2 && p3) + (!p3 && p4) + (!p4 && p5) + (!p5 && p6) +
                (!p6 && p7) + (!p7 && p8) + (!p8 && p9) + (!p9 && p2);
            if (A !== 1) continue;
            if (step === 0) {
              if (p2 && p4 && p6) continue;
              if (p4 && p6 && p8) continue;
            } else {
              if (p2 && p4 && p8) continue;
              if (p2 && p6 && p8) continue;
            }
            del.push(gy * W + gx);
          }
        }
        for (i = 0; i < del.length; i++) g[del[i]] = 0;
        if (del.length) changed = true;
      }
    }
    for (gy = 1; gy < H - 1; gy++) {
      for (gx = 1; gx < W - 1; gx++) {
        if (g[gy * W + gx]) sk.push([gx - 1 + b0x, gy - 1 + b0y]);
      }
    }
    if (sk.length < 8) return [];
    /* 等比铺满目标框（取小的那个比例，居中；不拉伸） */
    sc = Math.min((bx1 - bx0) / (b1x - b0x + 1), (by1 - by0) / (b1y - b0y + 1));
    ox = (bx0 + bx1) * 0.5 - (b0x + b1x + 1) * 0.5 * sc;
    oy = (by0 + by1) * 0.5 - (b0y + b1y + 1) * 0.5 * sc;
    m2 = sk.length / n;
    for (i = 0; i < n; i++) {
      p = sk[Math.min(sk.length - 1, Math.floor(i * m2))];
      out.push([ox + (p[0] + 0.5) * sc + (Math.random() - 0.5) * 1.6,
                oy + (p[1] + 0.5) * sc + (Math.random() - 0.5) * 1.6]);
    }
    return out;
  }
  /* 掷这一拍成什么：一半图形、一半字母。图形四等权，字母在 rsiagent 里等权。
     落点数量按点数放大 1.6 倍（够铺满周长，又不至于都挤在一条线上）。
     先把每枚点的 fx/fy 落成「保持原散点」，后面任何提前返回都不会让 draw 拿到
     undefined —— rest 相里 (undefined - sx) * 0 = NaN，点会整片消失。 */
  function rollForm(st, side) {
    st.form = null;
    var n = st.dots.length, i, p;
    if (!n) return;
    for (i = 0; i < n; i++) {
      p = st.dots[i];
      p.fx = p.sx; p.fy = p.sy; p.fd = 0;
    }
    var x0 = (side ? (st.big.__inL || 0) : 0) + 4;
    var x1 = st.w - (side ? 0 : (st.big.__inR || 0)) - 4;
    if (x1 <= x0 + 24) { x0 = 4; x1 = Math.max(28, st.w - 4); }
    var cx = (x0 + x1) * 0.5, cy = st.h * 0.5;
    var R = Math.min((x1 - x0) * 0.40, st.h * 0.30);
    if (!(R > 12)) return;
    var isLet = Math.random() < 0.5;
    var kind, ch = "", pts = [], k = Math.max(180, Math.round(n * 1.6)), q, a, rr, vx = [];
    if (isLet) {
      ch = "rsiagent".charAt((Math.random() * 8) | 0);
      kind = "let" + ch;
            /* 字母落点铺满「远离正文栏」的那半个画布：宽 90%、高 80%，
         再按画布高度封顶 —— 让「一个大字母」真的有大字母的体量。 */
      var bw = Math.min((x1 - x0) * 0.90, st.h * 0.92), bh = st.h * 0.80;
      pts = letterPts(ch, cx - bw * 0.5, cx + bw * 0.5, cy - bh * 0.5, cy + bh * 0.5, n, st.fam);

    } else {
      kind = ["ring", "star", "tri", "dia"][(Math.random() * 4) | 0];
      if (kind === "ring") pts = ringPts(cx, cy, R, k);
      else if (kind === "tri") {
        for (q = 0; q < 3; q++) {
          a = -1.5708 + q * 2.0944;
          vx.push([cx + Math.cos(a) * R, cy + Math.sin(a) * R]);
        }
        pts = polyPts(vx, k);
      } else if (kind === "star") {
        for (q = 0; q < 10; q++) {
          a = -1.5708 + q * 0.62832; rr = (q % 2) ? R * 0.42 : R;
          vx.push([cx + Math.cos(a) * rr, cy + Math.sin(a) * rr]);
        }
        pts = polyPts(vx, k);
      } else {
        vx = [[cx, cy - R], [cx + R * 0.86, cy], [cx, cy + R], [cx - R * 0.86, cy]];
        pts = polyPts(vx, k);
      }
    }
    if (pts.length < 8) return;
    /* 配对：点和落点各按同一个 key 排序，再按比例分配 */
    var ord = [], tg = [], tp;
    for (i = 0; i < n; i++) {
      p = st.dots[i];
      ord.push([isLet ? p.sx : Math.atan2(p.sy - cy, p.sx - cx), i]);
    }
    for (i = 0; i < pts.length; i++) {
      tp = pts[i];
      tg.push([isLet ? tp[0] : Math.atan2(tp[1] - cy, tp[0] - cx), i]);
    }
    ord.sort(function (o1, o2) { return o1[0] - o2[0]; });
    tg.sort(function (o1, o2) { return o1[0] - o2[0]; });
    for (i = 0; i < n; i++) {
      p = st.dots[ord[i][1]];
      tp = pts[tg[((i * tg.length) / n) | 0][1]];
      p.fx = clamp(tp[0], 2, st.w - 2);
      p.fy = clamp(tp[1], 2, st.h - 2);
      p.fd = Math.random() * 420;
    }
    var w = formWin();
    st.form = { kind: kind, let: isLet, t0: w.t0, fly: w.fly, t1: w.t1, t2: w.t2,
                R: R, cx: cx, cy: cy };
  }
  /* 散点：只在「远离正文栏」的那半块里撒。画布左右各外扩 .88em，靠正文那侧的
     留白不用 —— 否则粒子会出现压着正文飞，那比不散还难看。 */
  /* 散点 = 回到**自己那枚小字母**身边。这是 G4f 的因果落点：散开不是「字淡成灰」，
     而是「这些点各自聚到一枚小字母周围，那枚字母显形」——于是屏幕上的小字不是另一层
     装饰，就是主体摊开的样子。每个点按序号轮流认领自己那侧的一枚小字母（i % n），
     落点半径 0.35~1.40 倍字高：一部分压在笔画上，更多浮在周围，读起来是「一枚小字，
     外面一圈细尘」。 */
  function rollScatter(st, side) {
    var lets = st.big.__lets || [], n = lets.length, i, p, L, a, rr, r, cs = [];
    var cr = st.cv.getBoundingClientRect();
    for (i = 0; i < n; i++) {
      r = lets[i].getBoundingClientRect();
      if (!r.width || !r.height) continue;
      cs.push({ x: r.left - cr.left + r.width * 0.5,
                y: r.top - cr.top + r.height * 0.5,
                r: Math.max(10, r.height * 0.80) });
    }
    if (!cs.length) {
      /* 兜底（没有小字母：极窄窗口）：还是撒在远离正文栏的那半块里 */
      var pad = st.F * 1.35;
      var x0 = side ? pad + 2 : 2;
      var x1 = side ? st.w - 2 : st.w - pad - 2;
      if (x1 <= x0) { x0 = 2; x1 = st.w - 2; }
      for (i = 0; i < st.dots.length; i++) {
        p = st.dots[i];
        p.sx = x0 + Math.random() * (x1 - x0);
        p.sy = 2 + Math.random() * Math.max(1, st.h - 4);
        p.sa = 0.050 + Math.random() * 0.034;
      }
      return;
    }
    for (i = 0; i < st.dots.length; i++) {
      p = st.dots[i];
      L = cs[i % cs.length];
      a = Math.random() * 6.28318;
      /* H5：55% 近环（0.30~1.20 倍字高，压在笔画上勾出字形）+ 45% 远环
         （1.20~4.00 倍，铺到半块画布上）。原来单一 0.35~1.40 只有「一圈毛边」，
         散开那几秒屏幕上几乎看不出范围变化。 */
      rr = L.r * (Math.random() < 0.55
        ? 0.30 + Math.random() * 0.90
        : 1.20 + Math.random() * 2.80);
      /* x 夹在「不带两侧外扩带」的中间带里（与 layout() 同一份 inL/inR）：
         光挪小字母不夹落点的话，尘仍会飘到正文栏上。 */
      /* H5：外扩带按 side 单边放行（side 0 = 左枚，正文栏在它右边；side 1 反之）。
         原来两侧外扩带都被让开，画布放大等于白放 —— 粒子只能在字盒里打转。 */
      var ok0 = (side ? (st.big.__inL || 0) : 0) + 2;
      var ok1 = st.w - (side ? 0 : (st.big.__inR || 0)) - 2;
      if (ok1 <= ok0 + 1) { ok0 = 2; ok1 = Math.max(3, st.w - 2); }
      var rx = L.x + Math.cos(a) * rr, ry = L.y + Math.sin(a) * rr;
      /* 越界不硬夹：夹出来的点会在边界上排成一条直线（半径一大就看得出来）。
         镜像折回：分布不变，边界不堆。 */
      if (rx < ok0) rx = ok0 + (ok0 - rx);
      else if (rx > ok1) rx = ok1 - (rx - ok1);
      p.sx = clamp(rx, ok0, ok1);
      p.sy = clamp(ry, 2, st.h - 2);
      p.b = (Math.random() * 4) | 0;
      p.ci = (Math.random() * 7) | 0;
      p.rotS = (Math.random() - 0.5) * 1.4;
      /* 散着的那份墨：字形由 DOM 真字出，粒子只当周围那圈细尘 —— 墨量压到
         0.045~0.075，落在笔画上也不会把小字糊成一团。 */
      p.sa = 0.050 + Math.random() * 0.034;
    }
  }

  /* G4e-6：换位置不能赋值了事。
     .wm-dots 是 .wm-big 的子元素 —— 元素一换带，整块画布连同里面的点一起瞬移，屏幕上
     就是「散落的小字母整体跳了一下」，那和凭空出现没区别。所以换带放在**散着的那几秒**
     里，让云自己飘过去：云和画布一起走，谁也不用做坐标补偿，也不会被画布边缘裁掉。 */
  /* G4g：位置不再只有「上带 / 下带」两档。用户看到的是「大字永远在上边或下边、
     中间空」—— 那就是两档造成的规律感。现在整条竖轴均匀随机，两端按字号各留 10px，
     字不会被视口切掉。 */
  /* 0..1 的中部重心分布：三段均匀取均值 → 均值 .5、σ≈.17 的三角分布。
     k 是**放大**偏离量：k>1 更散、k<1 更集中（这条注释第一版写反了）—— */
  function midU(k) {
    var m = (Math.random() + Math.random() + Math.random()) / 3;
    return 0.5 + (m - 0.5) * (k || 1);
  }

  function pickBand(F) {
    var H = window.innerHeight || 800, half = (F || 100) * 0.5;
    /* 两端除了字号安全边，再加一道 8% / 92% 的观感边：实测 8 轮里出现过
       cyRatio 0.962（字底离视口底 9px），数学上没出屏但看着是「贴着边」。
       H5：均匀 → 三角（k=1.05，比纯三角略宽一点）。均值仍是 .5，但概率往中间堆：
       落在 0.3~0.7 的比例从均匀的 .43 抬到 .83，两端只是偶发。 */
    var lo = Math.max(0.08, (half + 10) / H);
    var hi = Math.min(0.92, (H - half - 10) / H);
    if (hi <= lo) return 0.5;
    return clamp(lo + (hi - lo) * midU(1.05), lo, hi);
  }

  /* H5：小字母的竖轴落点。用户要「位置大致以中部为中心」，而不是「上、中、下
     三档一样多」。这里必须**收紧**：midU 的 k=0.9（σ .15），实测 0.3~0.7 的占比
     从基线的 .48 抬到 .82，两端仍会偶尔出现 —— 收紧不是改成两档。 */
  function midY() {
    return clamp(midU(0.9), 0.03, 0.97);
  }

  /* ty → 相对 #wordmark 的 top（让字形竖直中心落在屏幕 H*ty）。 */
  function topFor(st, ty) {
    return (window.innerHeight || 800) * ty - st.F * 0.5 + (st.big.__y0 || 0);
  }

  /* 小字母重掷：每轮散开前把 17 枚字连同字号一起换新位置，所以「散开的小字」每轮
     长得都不一样 —— 用户要的「小字位置不要那么规律」。x 仍夹在安全带里（压正文
     栏是最早那条反馈），y 走 midY()（中间多、两端偶发）。 */
  function placeLets(st) {
    var big = st.big, cv = st.cv, lz = big.__lets || [], i, el, rr, inn;
    if (!lz.length || !cv) return;
    var brr = big.getBoundingClientRect(), crr = cv.getBoundingClientRect();
    /* 画布没量到（display:none / 还没排版）就什么都别做：拿 0×0 的 rect 去算，
       17 枚字会被扔到盒子左上角外面 —— 探针里已经这么翻过一次车。 */
    if (crr.width < 20 || crr.height < 20) return;
    var lox = crr.left - brr.left, loy = crr.top - brr.top;
    var lww = Math.max(1, crr.width), lhh = Math.max(1, crr.height);
    /* H5：x 带按 side 单边放行（sd 0 = 左枚，正文栏在它右边）。原来两侧外扩带
       都让开，「画布放大」对小字铺开就完全没有作用 —— 和 rollScatter 同一口径。 */
    var sd = BIGS.indexOf(big);
    var inL = sd ? Math.max(0, brr.left - crr.left) : 0;
    var inR = sd ? 0 : Math.max(0, brr.right - crr.right);
    var px0 = inL + 26, px1 = lww - inR - 26;
    if (px1 <= px0 + 20) { px0 = 26; px1 = lww - 26; }
    for (i = 0; i < lz.length; i++) {
      el = lz[i];
      el.style.fontSize = (13 + Math.random() * 6).toFixed(1) + "px";
      el.style.left = (lox + px0 + Math.random() * (px1 - px0)).toFixed(1) + "px";
      el.style.top = (loy + midY() * lhh).toFixed(1) + "px";
      inn = el.firstChild;
      if (inn) {
        inn.style.setProperty("--dur", (9 + Math.random() * 7).toFixed(1) + "s");
        inn.style.setProperty("--dly", (-(Math.random() * 9)).toFixed(1) + "s");
        inn.style.setProperty("--dx", (Math.random() * 6 - 3).toFixed(1) + "px");
        inn.style.setProperty("--dy", (Math.random() * 8 - 4).toFixed(1) + "px");
        inn.style.setProperty("--r0", (Math.random() * 16 - 8).toFixed(1) + "deg");
      }
      /* 热区中心跟着走：放大镜推开与光圈都按 cx/cy 算，字挪了不重量就会吸在旧址。 */
      rr = el.getBoundingClientRect();
      if (el.__wm) {
        el.__wm.cx = rr.left + rr.width * 0.5;
        el.__wm.cy = rr.top + rr.height * 0.5;
      }
    }
  }

  /* G4g：换位置从「整块缓慢平移」改成「看不见的那一帧一次性重排」。
     G4e-6 的 migrate() 每帧写 .wm-big 的 top —— 小字和尘都挂在这个盒子里，于是用户
     看到的是「小字母形成之后整片一起漂走」，正是这一轮反馈里的「整体偏移」。
     现在的时机卡在三样都看不见的接缝上：大字此刻 opacity 0、小字 lop 0、尘只剩 5%
     墨，跳一下没人看得出；而每轮的落点、字号、成型位置全是新的。 */
  function swap(st, side) {
    st.big.__ty = pickBand(st.F);
    st.big.style.top = topFor(st, st.big.__ty).toFixed(1) + "px";
    st.band = null;
    placeLets(st);
    remeasure(st);
    rollScatter(st, side);
  }


  /* 位置一动，热区中心就旧了 —— 不清掉的话「放大镜推开」和光圈会吸在老位置。 */
  function remeasure(st) {
    var spans = st.spans, i, r;
    for (i = 0; i < spans.length; i++) {
      r = spans[i].getBoundingClientRect();
      if (spans[i].__wm) {
        spans[i].__wm.cx = r.left + r.width * 0.5;
        spans[i].__wm.cy = r.top + r.height * 0.5;
      }
    }
  }

  /* 一道纸白的光斜着扫过：source-atop 只给「已经有墨」的像素上色，所以光带是
     顺着粒子走的，不会在空白处糊出一条亮带（那是最像「滤镜」的失败形态）。 */
  function gloss(st, p) {
    var ctx = st.ctx, W = st.w, H = st.h;
    var ang = -0.34;
    var dx = Math.cos(ang), dy = Math.sin(ang);
    var band = W * 0.55;
    var cx = -band * 0.6 + p * (W + band * 1.2);
    var cy = H * 0.5;
    var g = ctx.createLinearGradient(
      cx - dx * band * 0.5, cy - dy * band * 0.5,
      cx + dx * band * 0.5, cy + dy * band * 0.5);
    /* G4e-2：source-atop 只换颜色、**不改 alpha**（αo = αd），所以「光的强度」只能靠
       stops 的 alpha 表达。第一版用 .86 —— 实测那一段等于把字擦成纸色（「光走过的地方
       字没了」），太狠；收到 .58：光芯处字淡到 58% 纸色，扫过去看得见一道亮，但字始终在。
       光带也从 W*.40 加到 W*.55，核 ~60px 宽（约半个字母），不是一条激光。 */
    g.addColorStop(0, "rgba(250,249,244,0)");
    g.addColorStop(0.32, "rgba(250,249,244,0)");
    g.addColorStop(0.50, "rgba(250,249,244,.58)");
    g.addColorStop(0.68, "rgba(250,249,244,.14)");
    g.addColorStop(1, "rgba(250,249,244,0)");
    ctx.save();
    ctx.globalCompositeOperation = "source-atop";
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, W, H);
    ctx.restore();
  }

  function easeOut3(u) { return 1 - (1 - u) * (1 - u) * (1 - u); }

  function stepSide(st, side, ts) {
    if (!st || !st.dots.length) return;
    if (st.big.style.display === "none") return;
    var P = CYCLE;
    var t = st.fixed != null ? st.fixed
      : ((ts - cycShift + (side ? P * 0.5 : 0)) % P + P) % P;
    var ph = t < T_REST_END ? "rest"
      : (t < T_HOLD_START ? "gather"
      : (t < T_HOLD_END ? "hold"
      : (t < T_REST2 ? "disperse" : "rest")));

    if (ph !== st.phase) {
      if (ph === "gather") { rollOrder(st); remeasure(st); }
      if (ph === "disperse") { rollScatter(st, side); rollForm(st, side); }
      if (ph === "rest") {
        /* 第一轮不动（layout 已经把位置排好了）；之后每散完一次就重排一次：
           换竖排位置 + 17 枚小字母换新位 + 尘换新聚簇，三件事在同一帧做完。 */
        if (st.bandN) swap(st, side);
        st.bandN = (st.bandN || 0) + 1;
      }
      st.phase = ph;
    } else if (st.fixed == null && ts - (st.lastDraw || 0) <
               ((ph === "gather" || ph === "disperse" ||
                 (ph === "hold" && t >= T_GLOSS_START &&
                  t <= T_GLOSS_START + T_GLOSS_DUR)) ? 16 : 60)) {
      /* G4e-3 帧率分档：只有 gather / disperse 和「光泽扫过」需要 60fps。其余相位里
         粒子的运动是亚像素级的（rest 3px/s、hold 抖动 ±.55px），16fps 与 60fps 肉眼
         无差 —— 而这是一块 24/7 常驻的壁纸画布，差 3.7 倍的电。相位切换那一帧不节流，
         免得相位迟到。seek（fixed）状态下不节流，否则探针帧会被吞掉。 */
      return;
    }
    st.lastDraw = ts;
    st.tlocal = t;                         /* H7：safePhase 读它判「光扫完没」，不重算 */

    /* G4g：这里原来是 migrate(st, t) —— 散着的那几秒把整块画布慢慢挪到下一处，
       也就是用户说的「小字母形成之后整体偏移」。换位置现在由 swap() 在进 rest 的
       那一帧一次做完，可见窗口里这块盒子一动不动。 */

    /* G4g：换位置（swap）发生在进 rest 的那一帧 —— 那 400 多颗点必须在那一瞬间
       不存在，否则「5% 墨的一整片点在屏幕上整体换位」还是会闪一下（实测：
       swap 前后差分 cov8 .0182 / max 31，同条件两帧噪声只有 cov8 .0047，
       相差 4 倍 = 看得出来）。散开末 260ms 淡到 0、rest 开头 300ms 淡回来，
       与小字母的淡入同步；周期绕回来的那一段 rest（t < T_REST_END）给 1。 */
    var senv = 1;
    if (ph === "disperse") senv = clamp((T_REST2 - t) / 260, 0, 1);
    else if (ph === "rest" && t > T_REST_END) senv = clamp((t - T_REST2) / 300, 0, 1);

    /* H6：这一拍走不走「成形」，以及松手走到哪一步。t0/fly/t1/t2 是 rollForm
       按 CYCLE 反解出来的（不是常量），所以 --wm-cycle 改了也不会串相位。 */
    var fmp = st.form, fw = 0, fr = 0;
    if (ph === "rest" && fmp) {
      if (t >= fmp.t0 && t < fmp.t2 + 300) fw = 1;
      fr = clamp((t - fmp.t1) / Math.max(1, fmp.t2 - fmp.t1), 0, 1);
    }

    var i, p, u, e, dxp, dyp, len, arc, on, k;
    for (i = 0; i < st.dots.length; i++) {
      p = st.dots[i];
      if (ph === "gather") {
        u = clamp((t - T_REST_END - st.rank[p.gi] * T_STAGGER) / T_FLY, 0, 1);
        /* G4e-6：这里是「被吸过去」，不是「弹出去」—— 起步慢、中段加速、末端收住。 */
        e = u * u * (3 - 2 * u);
        dxp = p.tx - p.sx; dyp = p.ty - p.sy;
        len = Math.sqrt(dxp * dxp + dyp * dyp) || 1;
        arc = Math.sin(Math.PI * u) * (10 + len * 0.10);
        p.x = p.sx + dxp * e + (-dyp / len) * arc;
        p.y = p.sy + dyp * e + (dxp / len) * arc;
        /* 从「散着的那份墨」长到「字的那份墨」。起点不能是 0 —— 从 0 起步
           等于这些点是在半空凭空出现的，那就没有「被吸过去」这回事了。 */
        p.a = p.sa + (p.al - p.sa) * easeOut3(Math.min(1, u * 1.35));
        p.rot = p.rotS + (p.rotT - p.rotS) * e;
      } else if (ph === "hold") {
        p.x = p.tx + Math.sin(ts / 1300 + p.ph) * 0.55;
        p.y = p.ty + Math.cos(ts / 1700 + p.ph) * 0.55;
        p.a = p.al;
        p.rot = p.rotT;
      } else if (ph === "disperse") {
        u = clamp((t - T_HOLD_END - p.dp) / (T_REST2 - T_HOLD_END - 450), 0, 1);
        e = u * u;
        p.x = p.tx + (p.sx - p.tx) * e + Math.sin(Math.PI * u) * 6;
        p.y = p.ty + (p.sy - p.ty) * e;
        /* 散开是「字散成那些小字」，不是「字淡成零」—— 落到 sa 收住。 */
        p.a = (p.al + (p.sa - p.al) * e) * senv;
        p.rot = p.rotT + (p.rotS - p.rotT) * e + u * 0.6;
      } else {
        /* H6：散着的那一段的后半程，点自己挪到图形/字母的落点上。iw 是这枚点
           的收敛进度（起跑带 0~420ms 抖动），乘 (1-fr) 就是在 t1 之后松手回散点。
           抖动随 iw 一起收掉 —— 成形时还在原位抖 5px，这个形就白成了。 */
        var iw = 0;
        if (fw) {
          iw = clamp((t - fmp.t0 - p.fd) / fmp.fly, 0, 1);
          iw = iw * iw * (3 - 2 * iw) * (1 - fr);
        }
        p.x = p.sx + (p.fx - p.sx) * iw + Math.sin(ts / 3100 + p.ph) * 5.5 * (1 - iw);
        p.y = p.sy + (p.fy - p.sy) * iw + Math.cos(ts / 2600 + p.ph) * 6.5 * (1 - iw);
        /* 成形那几秒提一点墨：散着时是细尘，成形成功才该看见线条 */
        p.a = p.sa * (0.97 + 0.03 * Math.sin(ts / 2100 + p.ph)) * senv * (1 + 0.85 * iw);
        p.rot = p.rotS + Math.sin(ts / 4300 + p.ph) * 0.10 * (1 - iw);
      }
    }

    /* 底字跟着自己那一枚「成型」的进度显隐：--rev 只写 0/1，过渡交给 CSS。
       这样 flush() 里那两行行内 opacity（指针推开）一行都不用改，两者相乘。 */
    for (k = 0; k < st.spans.length; k++) {
      if (ph === "hold") on = 1;
      else if (ph === "gather") on = t > T_REST_END + st.rank[k] * T_STAGGER + T_FLY * 0.62 ? 1 : 0;
      else if (ph === "disperse") on = t < T_HOLD_END + st.rdp[k] ? 1 : 0;
      else on = 0;
      if (st.rev[k] !== on) {
        st.rev[k] = on;
        if (st.spans[k].firstChild) {
          st.spans[k].firstChild.style.setProperty("--rev", on ? "1" : "0");
        }
      }
    }

    /* 【G4f】小字母只在「散着」的那段时间存在：散开末段淡入（粒子刚落位）、
       聚拢一开始就淡出（被吸走）、成型期间恒 0。所以「大字成型的时候屏幕上没有
       小字」是状态机的硬约束，不是配色问题。CSS 给了 .34s 过渡，这里只写 0/1。 */
    /* G4g：淡入挪到 rest 开头 —— swap() 正好在进 rest 的那一帧换位，字必须等
       它换完再显形（原来的 disperse 末 700ms 会让字跟着盒子跳）。rest 相里
       t < T_REST_END 那一段是周期绕回来的同一个相位，也要给 1。 */
    /* H6：成的是**字母**时，17 枚小字先退场 —— 一枚淡字母加一圈淡小字叠在
       一起只会读成噪点。图形（圆/星/三角/菱形）不动小字。 */
    var lop = (ph === "rest" && (t > T_REST2 + 300 || t < T_REST_END)
      && !(fmp && fmp.let && fw && fr < 0.55)) ? 1 : 0;
    if (st.lop !== lop) {
      st.lop = lop;
      var lz = st.big.__lets || [];
      for (k = 0; k < lz.length; k++) {
        lz[k].style.opacity = lop ? "1" : "0";
        if (lz[k].__wm) { lz[k].__wm.baseOp = lop ? "1" : "0"; lz[k].__wm.hid = !lop; }
      }
    }

    /* 【G4f】小字母只在「散着」的那段时间存在：散开末段淡入（粒子刚落位）、
       聚拢一开始就淡出（被吸走）、成型期间恒 0。所以「大字成型的时候屏幕上没有
       小字」是状态机的硬约束，不是配色问题。CSS 给了 .34s 过渡，这里只写 0/1。 */
    /* G4g：淡入挪到 rest 开头 —— swap() 正好在进 rest 的那一帧换位，字必须等
       它换完再显形（原来的 disperse 末 700ms 会让字跟着盒子跳）。rest 相里
       t < T_REST_END 那一段是周期绕回来的同一个相位，也要给 1。 */
    var lop = (ph === "rest" && (t > T_REST2 + 240 || t < T_REST_END)) ? 1 : 0;
    if (st.lop !== lop) {
      st.lop = lop;
      var lz = st.big.__lets || [];
      for (k = 0; k < lz.length; k++) {
        lz[k].style.opacity = lop ? "1" : "0";
        if (lz[k].__wm) { lz[k].__wm.baseOp = lop ? "1" : "0"; lz[k].__wm.hid = !lop; }
      }
    }

    blit(st);
    if (ph === "hold" && t >= T_GLOSS_START && t <= T_GLOSS_START + T_GLOSS_DUR) {
      gloss(st, (t - T_GLOSS_START) / T_GLOSS_DUR);
    }
  }

  function cycTick(ts) {
    cycRaf = 0;
    if (asleep) return;
    cycRaf = requestAnimationFrame(cycTick);
    if (cycLastTs) {
      var d = ts - cycLastTs;
      if (d < 0 || d > 500) d = 16;       /* 掉帧/挂起：别把墙钟的空档算进相位 */
      cycClock += d;
    }
    cycLastTs = ts;
    if (document.hidden) return;
    /* 到点收工。sleepAt 只保证「至少演完一整轮」，真睡下去还要等 safePhase()：
       两侧都得是静物（散着 / 完整成形且光已扫过），否则冻出来的是半成品字形，
       或者一道白光定格在字面上。默认 15s 周期下这个窗口是 t∈[350,1700)，
       约 1.35s 宽 —— 17ms 的节流 tick 命中它没问题。 */
    var wmIdle = (Date.now() - wmLastInput) > WM_IDLE_MS;
    if (pinned !== 1 && IDLE_MS > 0 && cycClock >= sleepAt && safePhase() && wmIdle) { goSleep(); return; }
    if (cycClock - cycLastDraw < 17) return;
    cycLastDraw = cycClock;
    for (var i = 0; i < CYCLES.length; i++) if (CYCLES[i]) stepSide(CYCLES[i], i, cycClock);
  }

  function cycleAttach(big, idx, st) {
    if (!st) return;                       /* reduce：不挂引擎，静态帧已画好 */
    CYCLE = Math.max(T_REST2 + 1200, readCycleMs());
    CYCLES[idx] = st;
    rollOrder(st);
    rollScatter(st, idx);
    st.phase = "";
    /* H7：睡眠预算在这里起算。每挂上一侧就重算一次落点 —— 此时 cycClock 还是 0，
       两次算出来同值；不归零是关键，重排（resize）不能让相位从头再来。 */
    IDLE_MS = readIdleMs();
    sleepAt = cycClock - (cycClock % CYCLE) + CYCLE + SLEEP_AT;
    startCycles();
  }

  function startCycles() {
    if (reduced || cycRaf || asleep) return;
    cycLastTs = 0;                         /* 别把停机那段当成「一帧的间隔」 */
    cycRaf = requestAnimationFrame(cycTick);
  }

  /* 这一帧冻下去，画面上是不是一张干净静物？
     右枚相对左枚错开半个周期，所以「两侧都散着」永远不成立（数学上无交集）——
     能同时干净的就只有「左枚散着 + 右枚成型完成」。这里只做排除法，不指定谁该
     在哪个相位，--wm-cycle 改成多少都自己找得到窗口。 */
  function safePhase() {
    for (var i = 0; i < 2; i++) {
      var st = CYCLES[i];
      if (!st) continue;
      if (st.big.style.display === "none") continue;   /* 窄屏没大字，不参与 */
      if (st.phase === "rest") continue;
      if (st.phase === "hold" && st.tlocal != null &&
          st.tlocal > T_GLOSS_START + T_GLOSS_DUR) continue;
      return false;
    }
    return true;
  }

  function readIdleMs() {
    var v = getComputedStyle(document.documentElement).getPropertyValue("--wm-rest");
    if (!v || v.replace(/\s/g, "") === "") return 45000;   /* 变量缺失：按默认 45s */
    var n = parseFloat(v);
    if (isNaN(n) || !isFinite(n)) return 45000;          /* 写坏（NaN/Infinity）：同上，不静默退回常驻 */
    if (n === 0) return 0;                               /* 显式写 0 = 关掉低频触发，回到常驻（IDLE_MS>0 才睡） */
    return v.indexOf("ms") > 0 ? n : n * 1000;
  }

  function wmZ(on) {
    if (on) wm.setAttribute("data-wm-z", "1");
    else wm.removeAttribute("data-wm-z");
  }

  function goSleep(noTimer) {
    /* 不写 if (asleep) return —— 标记是幂等的事实声明，重复调用也得把它写回：
       探针/外部若在睡的时候把属性摘掉，再一次 goSleep 必须能纠正回来。 */
    asleep = true;
    if (cycRaf) { cancelAnimationFrame(cycRaf); cycRaf = 0; }
    wmZ(true);
    if (sleepTimer) { clearTimeout(sleepTimer); sleepTimer = 0; }
    if (!noTimer && IDLE_MS > 0) sleepTimer = setTimeout(wake, IDLE_MS);
  }

  function wake() {
    sleepTimer = 0;
    if (!asleep) return;
    asleep = false;
    wmZ(false);
    /* 醒来先把下一次落点重算：不算的话 sleepAt 还停在刚才那一点，下一帧又被收走。 */
    sleepAt = cycClock - (cycClock % CYCLE) + CYCLE + SLEEP_AT;
    if (document.hidden) return;           /* 后台不跑，等 visibilitychange 再起 */
    startCycles();
  }

  /* 切到后台：立刻睡（rAF 在后台本来就不发，但账要记对 —— cycClock 只认
     awake 的毫秒）。切回来：本来就在睡就直接醒，不必再等满 IDLE_MS。 */
  document.addEventListener("visibilitychange", function () {
    if (document.hidden) { goSleep(); return; }
    if (asleep) {
      if (sleepTimer) { clearTimeout(sleepTimer); sleepTimer = 0; }
      wake();
    } else startCycles();
  });

  /* 探针入口：把一侧钉在某个局部时刻，截图才可能是确定性的（不是 UI 用途）。 */
  window.__wm2cycle = {
    seek: function (side, ms) {
      var st = CYCLES[side];
      if (!st) return null;
      st.fixed = ms;
      st.phase = "";
      stepSide(st, side, 0);
      return { phase: st.phase, dots: st.dots.length, w: st.w, h: st.h,
               F: Math.round(st.F), cycle: CYCLE };
    },
    /* 每枚点当前的真实画布坐标（探针用：验「点有没有落到图形上」） */
    dots: function (side) {
      var st = CYCLES[side];
      if (!st) return [];
      return st.dots.map(function (p) {
        return [Math.round(p.x * 10) / 10, Math.round(p.y * 10) / 10, p.a,
                Math.round(p.fx * 10) / 10, Math.round(p.fy * 10) / 10,
                Math.round(p.sx * 10) / 10, Math.round(p.sy * 10) / 10];
      });
    },
    resume: function (side) {
      var st = CYCLES[side];
      if (st) { st.fixed = null; st.phase = ""; }
    },
    info: function () {
      return CYCLES.map(function (s) {
        return s ? { dots: s.dots.length, w: s.w, h: s.h, F: Math.round(s.F),
                     phase: s.phase, top: s.big.style.top,
                     form: (s.form ? s.form.kind : ""),
                     formR: (s.form ? Math.round(s.form.R) : 0),
                     formT: (s.form ? Math.round(s.form.t0) + "/" + Math.round(s.form.t1) +
                             "/" + Math.round(s.form.t2) : ""),
                     fw: (s.form ? 1 : 0),
                     lets: (s.big.__lets || []).length, lop: s.lop,
                     rev: (s.rev || []).join("") } : null;
      });
    }
  };
  /* ── 指针：一帧一次 ─────────────────────────────────────────────────── */
  function flush() {
    queued = false;
    var i, it, dx, dy, d, f, ang, push, near = 1e9, nearLet = false, nearBig = null;
    var bigBest = 1e9, bigNear = null;
    for (i = 0; i < ITEMS.length; i++) {
      it = ITEMS[i];
      /* G4f：小字母在成型期间是 opacity 0，还参与热区的话光圈会吸到看不见的
         字上 —— 隐身即退出。 */
      if (it.skip || (it.hid && !it.on)) continue;
      dx = it.cx - mx;
      dy = it.cy - my;
      d = Math.sqrt(dx * dx + dy * dy);
      if (d < it.r) {
        if (d < near) { near = d; nearLet = !!it.let; nearBig = it.big || null; }
        /* G4e-5：小字母会游到大字上方，「圆心更近」不等于「压在谁身上」。 */
        if (it.big && d < bigBest) { bigBest = d; bigNear = it.big; }
        f = 1 - d / it.r;
        f = f * f;                              /* 近处陡、远处平：镜片边缘不硬 */
        ang = Math.atan2(dy, dx) + it.jit;
        push = it.push * f;
        it.el.style.transform =
          "translate3d(" + (Math.cos(ang) * push).toFixed(1) + "px," +
          (Math.sin(ang) * push).toFixed(1) + "px,0) rotate(" +
          (it.spin * f * it.dir).toFixed(1) + "deg) scale(" + (1 + 0.3 * f).toFixed(3) + ")";
        it.el.style.opacity = (1 - 0.5 * f).toFixed(2);
        it.on = true;
      } else if (it.on) {
        it.el.style.transform = "none";
        it.el.style.opacity = it.baseOp;
        it.on = false;
      }
    }
    /* G4e-5：指针进到某枚大字的字身范围（0.42×热区半径 ≈ 1.4 倍字高）时，光圈
       一律按大字走。否则一颗游过字面的小字母会把大圈抢成小圈 —— 那一眼很荒谬。 */
    if (bigNear && bigBest < BIG_R * 0.42) { nearBig = bigNear; nearLet = false; }
    /* 粒子层：大字被推开时整层淡下去（原地不动会露馅），只改一个 class */
    for (i = 0; i < BIGS.length; i++) {
      BIGS[i].classList.toggle("hot", BIGS[i] === nearBig);
    }
    if (LENS) {
      var show = near < 230;
      if (show) {
        LENS.style.left = (mx - LR.left).toFixed(0) + "px";
        LENS.style.top = (my - LR.top).toFixed(0) + "px";
      }
      LENS.classList.toggle("on", show);
      /* G4d：光圈跟着最近元素的体量走 —— 大字母 132px，小字母 74px（.on-sm 乘 .56） */
      LENS.classList.toggle("on-sm", show && nearLet);
    }
  }

  function onMove(e) {
    mx = e.clientX;
    my = e.clientY;
    if (!queued) { queued = true; requestAnimationFrame(flush); }
  }

  function resetAll() {
    mx = my = -99999;
    for (var i = 0; i < ITEMS.length; i++) {
      var it = ITEMS[i];
      if (!it.on) continue;
      it.el.style.transform = "none";
      it.el.style.opacity = it.baseOp;
      it.on = false;
    }
    for (i = 0; i < BIGS.length; i++) BIGS[i].classList.remove("hot");
    if (LENS) { LENS.classList.remove("on"); LENS.classList.remove("on-sm"); }
  }

  var rzTimer = null;
  function onResize() {
    if (rzTimer) clearTimeout(rzTimer);
    rzTimer = setTimeout(function () { rzTimer = null; layout(); }, 150);
  }

  build();
  layout();
  /* 首帧字体可能还没落定（Segoe UI 兜底），400ms 后按真实句宽再排一次 */
  setTimeout(layout, 400);

  if (!reduced) {
    document.addEventListener("pointermove", onMove, { passive: true });
    /* H8：任何输入都把「静止计时」推后，并向已睡的本体叫醒 */
    ["pointermove", "pointerdown", "keydown", "wheel", "touchstart"].forEach(function (ev) {
      window.addEventListener(ev, function () {
        wmLastInput = Date.now();
        if (asleep) wake();
      }, { passive: true });
    });
    window.addEventListener("resize", onResize);
    window.addEventListener("blur", resetAll);
    document.addEventListener("mouseleave", resetAll);
  }

  /* 自检入口（无 UI 用途，供探针/回归脚本读状态） */
  window.__wm2 = {
    layout: layout,
    /* G4f：散点在画布坐标系里的实时位置（探针用：验证它们是不是聚在小字母周围）。 */
    dots: function (side) {
      var st = CYCLES[side];
      if (!st) return null;
      return st.dots.map(function (p) { return [p.x, p.y]; });
    },
    items: function () { return ITEMS; },
    probe: function (x, y) { mx = x; my = y; flush(); },
    geo: function () {
      var c = colRect();
      return { col: c ? { left: c.left, right: c.right, width: c.width } : null,
               sb: sideRight(), big: BIGS.map(function (b) {
                 var r = b.getBoundingClientRect();
                 return { disp: b.style.display, fs: b.style.fontSize,
                          left: Math.round(r.left), right: Math.round(r.right),
                          top: Math.round(r.top) };
               }) };
    }
  };
  /* H7 自检/探针入口：钉住醒或睡，做交错 A/B（UI 不用）。 */
  window.__wmsleep = {
    info: function () {
      return { asleep: asleep, clock: Math.round(cycClock), sleepAt: Math.round(sleepAt),
               idle: Math.round(IDLE_MS), pinned: pinned,
               css: wm.getAttribute("data-wm-z") === "1",
               raf: cycRaf ? 1 : 0 };
    },
    pin: function (v) {
      pinned = v || 0;
      if (pinned === 1) {
        if (sleepTimer) { clearTimeout(sleepTimer); sleepTimer = 0; }
        asleep = false; wmZ(false);
        if (cycClock >= sleepAt) sleepAt = 1e15;   /* 钉醒：别被闸门收走 */
        startCycles();
      } else if (pinned === -1 || pinned === -2) {
        goSleep(true);                             /* 钉睡：不设闹钟 */
        /* -2 = 只停 JS，留着 CSS 三族跑：用来把「省在 JS 上」和「省在 CSS 上」
           两笔账分开。不写这臂，两笔混在一起说不清是哪一笔。 */
        if (pinned === -2) wm.removeAttribute("data-wm-z");
      } else {
        asleep = false; wmZ(false);
        sleepAt = cycClock - (cycClock % CYCLE) + CYCLE + SLEEP_AT;
        startCycles();
      }
      return this.info();
    }
  };
})();
