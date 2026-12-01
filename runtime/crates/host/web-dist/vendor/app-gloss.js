/* app-gloss.js - 跟随指针的「镜头光」（V 轮，2026-12-01）

   用户要的是「鼠标移到具体位置后，有 deepseek 官网那种镜头感」：不是整块发光，
   而是光点跟着指针走、边缘自然衰减。做法是纯 CSS 的 radial-gradient + 两个变量
   (--mx / --my)，本文件只负责把指针位置写进变量 —— 视觉本体留在样式表里，于是
   prefers-reduced-motion 能一次性关掉它，本文件挂掉也只是「没有光」，不会白屏。

   两条性能约束（照 app-core.js 尾部 scrollFeed 的教训写的，那里量到过 211.5ms 的
   强制重排）：
     1. pointermove 里不直接写 style —— 用 requestAnimationFrame 合并，一帧最多写
        一次；getBoundingClientRect 也放进 rAF，避免在事件回调里同步读布局。
     2. 监听器只有 document 上一个（passive），靠 closest 找目标。不逐个元素绑定：
        流式消息 / 看板卡片是运行时插入的，逐个绑必然漏掉新节点，还得配
        MutationObserver 才不漏 —— 一个委托监听器把两件事一起省了。

   只对鼠标生效：触摸屏没有 hover 语义，pointerType 过滤掉。 */
(function () {
  "use strict";
  /* GLOSS-V1 —— 补丁脚本的幂等标记，改动本文件时一并改版本号 */
  var SEL = ".treebtn,.gear,.newchat,.chip,.ev.assistant .card,.ev.user .bubble,.bw-card,.trow,.ov-row";
  var el = null;          // 当前有光的那一块
  var px = 0, py = 0;     // 待写入的指针位置
  var queued = false;

  function clear() {
    if (!el) return;
    el.style.removeProperty("--mx");
    el.style.removeProperty("--my");
    el = null;
  }

  function flush() {
    queued = false;
    if (!el) return;
    var r = el.getBoundingClientRect();
    if (!r.width || !r.height) return;
    /* 写成百分比而不是像素：元素尺寸一变（窗口缩放 / 抽屉推入），光点不会跑偏，
       也就不必在 resize 时重算。 */
    var x = ((px - r.left) / r.width) * 100;
    var y = ((py - r.top) / r.height) * 100;
    el.style.setProperty("--mx", x.toFixed(1) + "%");
    el.style.setProperty("--my", y.toFixed(1) + "%");
  }

  function onMove(e) {
    if (e.pointerType && e.pointerType !== "mouse") return;
    var t = e.target && e.target.closest ? e.target.closest(SEL) : null;
    if (t !== el) { clear(); el = t; }
    if (!el) return;
    px = e.clientX; py = e.clientY;
    if (!queued) { queued = true; requestAnimationFrame(flush); }
  }

  document.addEventListener("pointermove", onMove, { passive: true });
  /* 指针移出窗口：光留在最后一块面上会显得「粘住」，清掉。 */
  window.addEventListener("blur", clear);
  document.addEventListener("pointerleave", clear);
})();
