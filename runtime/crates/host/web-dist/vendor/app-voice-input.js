/* 桌面语音输入（P0，T-20270102-04）—— 「语音填输入栏」。
 *
 * 这份模块只干三件事：录（MediaRecorder）→ 上传（POST /api/voice/transcribe）→
 * 把文字**填进 #input**。它**绝不**调 /api/chat —— 识别完只落到输入框，发不发由用户点。
 * 同一语义在手机端早有（mobile.html:1903-1912 的非通话分支），这里是把那条路搬到桌面。
 *
 * 为什么要新模块而不是改 app-*.js：桌面页的既有模块一个都不需要被改动，语音是纯增量；
 * 单文件也便于 `node --check` 与单独回滚（回滚 = 删 script 标签 + 按钮 hidden）。
 *
 * 阈值全部抄 mobile.html:1954/:1957/:1962/:1965，一个字都不改：
 *   RMS > 0.012 且连续 300ms 才算「开口」；静音 1100ms 收尾；30s 硬上限。
 * 改这几个数会同时改手机端的手感（同一份口径），所以不许动。
 */
(function () {
  "use strict";

  // ── 配置 ────────────────────────────────────────────────────────────────
  var TRANSCRIBE_URL = "/api/voice/transcribe";
  var STATUS_URL = "/api/voice/status";
  // mime 探测链：桌面 Chromium → webm/opus；iOS Safari 只认 audio/mp4；Firefox 走 ogg。
  var CANDIDATES = [
    "audio/webm;codecs=opus",
    "audio/webm",
    "audio/mp4",
    "audio/ogg;codecs=opus",
  ];
  var RMS_OPEN = 0.012;      // mobile.html:1954
  var OPEN_MS = 300;         // mobile.html:1957（连续 300ms 有声才算开口）
  var SILENCE_MS = 1100;     // mobile.html:1962（说完停顿 1.1s 收尾）
  var MAX_MS = 30000;        // mobile.html:1965（30s 硬上限）
  var TICK_MS = 150;         // mobile.html:1966
  var PTT_HOLD_MS = 220;     // 按多久算「按住说话」而不是点按
  var B64_MAX_CHARS = 16 * 1024 * 1024; // 与 asr.py:46 MAX_AUDIO_B64 对齐

  // ── 状态机（7 个回显态，见方案 §2.2）────────────────────────────────
  // idle 静息 / recording 录音 / transcribing 转写中 / ok 成功
  // empty 空结果 / error 失败 / insecure 不安全上下文
  var ST = {
    phase: "idle",
    recorder: null,
    stream: null,
    silenceStop: null,
    pressStart: 0,
    ptt: false,
    busy: false,
  };

  function btn() {
    return document.getElementById("mic-btn");
  }
  function inputEl() {
    return document.getElementById("input");
  }

  // 桌面页里 toast 由 app-components.js 定义并转调 window.RSI_toast；
  // 用注入的那个，别自己再造一个浮层（会跟设置页/看板抢层级）。
  function say(text, isErr) {
    if (typeof window.RSI_toast === "function") {
      try {
        window.RSI_toast(text, !!isErr);
        return;
      } catch (_) {}
    }
    var t = document.getElementById("voice-toast");
    if (!t) {
      t = document.createElement("div");
      t.id = "voice-toast";
      t.style.cssText =
        "position:fixed;left:50%;bottom:96px;transform:translateX(-50%);" +
        "max-width:70vw;padding:10px 16px;border-radius:10px;font-size:13px;" +
        "z-index:9999;pointer-events:none;transition:opacity .2s;" +
        "background:var(--card-2,#2a2a2a);color:var(--text,#eee);" +
        "border:1px solid var(--line,#444);box-shadow:0 6px 20px rgba(0,0,0,.28)";
      document.body.appendChild(t);
    }
    t.textContent = text;
    t.style.opacity = "1";
    t.style.borderColor = isErr ? "var(--err,#c0392b)" : "var(--line,#444)";
    clearTimeout(t._hid);
    t._hid = setTimeout(function () {
      t.style.opacity = "0";
    }, isErr ? 6000 : 3000);
  }

  // 7 个状态 → 按钮外观 + 文案。按钮文字用字形，避免 emoji 在窄主题下抖动。
  function paint() {
    var b = btn();
    if (!b) return;
    var p = ST.phase;
    b.classList.toggle("rec", p === "recording");
    b.classList.toggle("busy", p === "transcribing");
    b.classList.toggle("warn", p === "insecure");
    b.disabled = p === "transcribing";
    var label = {
      idle: "🎙",
      recording: "●",
      transcribing: "…",
      ok: "🎙",
      empty: "🎙",
      error: "🎙",
      insecure: "🚫",
    }[p] || "🎙";
    b.textContent = label;
    var tip = {
      idle: "语音输入：点一下开始说，说完自动收尾；也可以按住说话（松手即停）",
      recording: "正在录音，再点一次结束（或松手）",
      transcribing: "正在转写语音…",
      ok: "语音已转写",
      empty: "语音未识别出文字",
      error: "语音转写失败（可直接打字）",
      insecure: "当前页面不是安全上下文，浏览器禁止录音",
    }[p] || "";
    b.title = tip;
    b.setAttribute("aria-label", tip || "语音输入");
  }

  // ── 前置检查：安全上下文 / 浏览器能力 ────────────────────────────────
  function envBlock() {
    if (!window.isSecureContext) {
      return (
        "当前页面是 " + location.protocol + "//" + location.host +
        "，不是安全上下文（需 https 或 localhost），浏览器禁止录音"
      );
    }
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia ||
        typeof window.MediaRecorder === "undefined") {
      return "当前浏览器不支持录音（需 MediaRecorder + 麦克风权限）";
    }
    return "";
  }

  function pickMime() {
    var MR = window.MediaRecorder;
    if (!MR || typeof MR.isTypeSupported !== "function") return "";
    for (var i = 0; i < CANDIDATES.length; i++) {
      try {
        if (MR.isTypeSupported(CANDIDATES[i])) return CANDIDATES[i];
      } catch (_) {}
    }
    return "";
  }

  // ── blob → base64（一次即丢：不写 localStorage / IndexedDB）──────────
  function b64FromBlob(blob) {
    return new Promise(function (resolve, reject) {
      var fr = new FileReader();
      fr.onload = function () {
        var s = String(fr.result || "");
        var i = s.indexOf(",");
        resolve(i >= 0 ? s.slice(i + 1) : s);
      };
      fr.onerror = function () {
        reject(new Error("读取录音失败"));
      };
      fr.readAsDataURL(blob);
    });
  }

  // ── 静音判停（桌面版，口径与 mobile.html:1934-1968 完全一致）───────────
  function watchSilence(stream, rec) {
    var ctx, src, an;
    try {
      var AC = window.AudioContext || window.webkitAudioContext;
      ctx = new AC();
      src = ctx.createMediaStreamSource(stream);
      an = ctx.createAnalyser();
      an.fftSize = 512;
      src.connect(an);
    } catch (_) {
      return null;
    }
    var buf = new Uint8Array(an.fftSize);
    var spoken = false,
      quietSince = 0,
      voiced = 0;
    var started = Date.now();
    var stop = function () {
      clearInterval(timer);
      try {
        ctx.close();
      } catch (_) {}
    };
    var timer = setInterval(function () {
      if (ST.recorder !== rec) {
        stop();
        return;
      }
      var sum = 0;
      an.getByteTimeDomainData(buf);
      for (var i = 0; i < buf.length; i++) {
        var v = (buf[i] - 128) / 128;
        sum += v * v;
      }
      var rms = Math.sqrt(sum / buf.length);
      var now = Date.now();
      if (rms > RMS_OPEN) {
        voiced += TICK_MS;
        if (voiced >= OPEN_MS) {
          spoken = true;
          quietSince = 0;
        }
      } else {
        if (voiced > 0) voiced = Math.max(0, voiced - TICK_MS);
        if (spoken) {
          if (!quietSince) quietSince = now;
          else if (now - quietSince > SILENCE_MS) {
            stop();
            stopRecording(true);
            return;
          }
        }
      }
      // 一直没开口也收尾（30s），长句留余量；也是 §8「不落长录音」那道闸
      if (!spoken && now - started > MAX_MS) {
        stop();
        stopRecording(true);
      }
    }, TICK_MS);
    return stop;
  }

  // ── 收尾（commit=true → 转写；false → 丢弃）───────────────────────────
  function stopRecording(commit) {
    var rec = ST.recorder;
    if (!rec) return;
    ST.recorder = null;
    if (ST.silenceStop) {
      try {
        ST.silenceStop();
      } catch (_) {}
      ST.silenceStop = null;
    }
    try {
      if (rec.state !== "inactive") {
        rec._commit = commit;
        rec.stop();
      }
    } catch (_) {}
    if (!commit) {
      try {
        rec.stream.getTracks().forEach(function (t) {
          t.stop();
        });
      } catch (_) {}
      ST.phase = "idle";
      paint();
      say("已取消录音");
    }
  }

  // ── 上传 + 只填 #input ───────────────────────────────────────────────
  function fillInput(txt) {
    var ta = inputEl();
    if (!ta) return;
    ta.value = ta.value ? ta.value.replace(/\s*$/, " ") + txt : txt;
    // 光标落到末尾；高度自适应（桌面 #input 没有现成的 autoGrow）
    try {
      ta.focus();
      ta.selectionStart = ta.selectionEnd = ta.value.length;
      ta.style.height = "auto";
      ta.style.height = Math.min(ta.scrollHeight, 200) + "px";
    } catch (_) {}
    // 关键边界：**不**调 /api/chat、不点发送。发不发由用户决定。
    try {
      ta.dispatchEvent(new Event("input", { bubbles: true }));
    } catch (_) {}
  }

  function transcribe(blob) {
    ST.phase = "transcribing";
    ST.busy = true;
    paint();
    say("正在转写语音…");
    var t0 = Date.now();
    b64FromBlob(blob)
      .then(function (b64) {
        if (b64.length > B64_MAX_CHARS) {
          var e = new Error("录音超过 16MB 上限，请说短一点");
          e.handled = true;
          throw e;
        }
        return fetch(TRANSCRIBE_URL, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ audio_b64: b64, mime: blob.type || "audio/webm" }),
        });
      })
      .then(function (r) {
        return r
          .json()
          .catch(function () {
            return {};
          })
          .then(function (v) {
            return { r: r, v: v };
          });
      })
      .then(function (o) {
        var r = o.r,
          v = o.v || {};
        ST.busy = false;
        var ms = Date.now() - t0;
        if (!r.ok || v.ok === false) {
          // 400/413/429 —— 服务端给的 message 是可读的，原样透出
          var msg =
            (v.error && v.error.message) || "HTTP " + r.status;
          ST.phase = "error";
          paint();
          if (r.status === 404) {
            // 静态页是运行时读盘（改完刷新即生效），但路由要新 exe 才有：
            // 页面新、进程旧时就是这一条。给一句能自己动手的话，别只说 HTTP 404。
            say("宿主还是旧版本（缺 /api/voice/transcribe）：重启 host 后可用 · 现在可直接打字", true);
            return;
          }
          say(
            (r.status === 429 ? "上一段还在转写：" : "转写失败：") + msg +
              "（可直接打字）",
            true
          );
          return;
        }
        var txt = String(v.text || "").trim();
        if (txt) {
          fillInput(txt);
          ST.phase = "ok";
          paint();
          say("语音已转写（" + (ms / 1000).toFixed(1) + "s）· 已填进输入栏，未发送");
        } else {
          // fail-open 的那条路：engine==="none"（插件没加载/依赖没装）或空识别
          ST.phase = "empty";
          paint();
          var note = v.note ? "（" + v.note + "）" : "";
          say("语音未识别出文字" + note + "，可直接打字", true);
        }
      })
      .catch(function (err) {
        ST.busy = false;
        ST.phase = "error";
        paint();
        say(
          "转写失败：" + (err && err.message ? err.message : "未知错误") +
            "（可直接打字）",
          true
        );
      });
  }

  // ── 起录 ─────────────────────────────────────────────────────────────
  function startRecording(ptt) {
    if (ST.recorder || ST.busy) {
      // 单实例 guard（同 mobile.html:1866）：正在录就收尾，正在转写就不重复起
      if (ST.recorder) stopRecording(true);
      return;
    }
    var bad = envBlock();
    if (bad) {
      ST.phase = "insecure";
      paint();
      say(bad, true);
      return;
    }
    ST.ptt = !!ptt;
    navigator.mediaDevices
      .getUserMedia({ audio: true })
      .then(function (stream) {
        var mime = pickMime();
        var rec;
        try {
          rec = mime
            ? new window.MediaRecorder(stream, { mimeType: mime })
            : new window.MediaRecorder(stream);
        } catch (_) {
          try {
            rec = new window.MediaRecorder(stream);
          } catch (e2) {
            try {
              stream.getTracks().forEach(function (t) {
                t.stop();
              });
            } catch (_) {}
            ST.phase = "error";
            paint();
            say("录音初始化失败：" + (e2 && e2.message ? e2.message : "未知错误"), true);
            return;
          }
        }
        var chunks = [];
        rec.ondataavailable = function (e) {
          if (e.data && e.data.size) chunks.push(e.data);
        };
        rec.onstop = function () {
          try {
            stream.getTracks().forEach(function (t) {
              t.stop();
            });
          } catch (_) {}
          if (!rec._commit) return;
          var blob = new Blob(chunks, { type: rec.mimeType || mime || "audio/webm" });
          if (!blob.size) {
            ST.phase = "empty";
            paint();
            say("没有录到声音，可直接打字", true);
            return;
          }
          transcribe(blob);
        };
        ST.recorder = rec;
        ST.stream = stream;
        ST.phase = "recording";
        paint();
        try {
          rec.start();
        } catch (_) {}
        if (!ST.ptt) {
          // 点按模式：自动静音判停
          ST.silenceStop = watchSilence(stream, rec);
          say("正在录音，说完停顿约 1.1 秒自动结束（再点一次可提前结束）");
        } else {
          say("按住说话，松手即停");
        }
      })
      .catch(function (err) {
        ST.phase = "error";
        paint();
        say(
          "无法访问麦克风：" + (err && err.message ? err.message : "权限被拒"),
          true
        );
      });
  }

  // ── 事件：点按 = 自动静音判停；按住 ≥220ms = PTT 松手即停 ──────────────
  function bind() {
    var b = btn();
    if (!b) return;
    if (b.dataset.voiceBound === "1") return;
    b.dataset.voiceBound = "1";

    b.addEventListener("pointerdown", function (ev) {
      if (ev.button !== undefined && ev.button !== 0) return;
      ST.pressStart = Date.now();
      // 有录音在跑时，pointerdown 不做事：交给 click 去收尾（两种模式都成立）
      if (ST.recorder || ST.busy) return;
      b._pttTimer = setTimeout(function () {
        if (!ST.recorder && !ST.busy) startRecording(true);
      }, PTT_HOLD_MS);
    });

    var release = function () {
      if (b._pttTimer) {
        clearTimeout(b._pttTimer);
        b._pttTimer = null;
      }
      if (ST.recorder && ST.ptt) stopRecording(true); // 松手即停
    };
    b.addEventListener("pointerup", release);
    b.addEventListener("pointercancel", release);
    b.addEventListener("pointerleave", function () {
      if (ST.recorder && ST.ptt) release();
    });

    b.addEventListener("click", function (ev) {
      ev.preventDefault();
      var held = Date.now() - (ST.pressStart || 0);
      if (held >= PTT_HOLD_MS) return; // 这次是 PTT，松手已经处理过了
      if (ST.busy) {
        say("上一段还在转写，稍等", true);
        return;
      }
      if (ST.recorder) {
        stopRecording(true);
        return;
      }
      startRecording(false);
    });

    // Esc 取消录音（不落任何东西）
    document.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape" && ST.recorder) {
        stopRecording(false);
      }
    });
  }

  function init() {
    var b = btn();
    if (!b) return;
    // 不安全上下文：**不藏按钮**，而是把它标出来 + 点一下说明为什么不能录（同 mobile.html:1867）
    if (!window.isSecureContext) {
      ST.phase = "insecure";
    }
    paint();
    bind();
    // 随手把「这次走本地还是云端」看一眼，省得排障时再问一轮；
    // 只在 console 里留一行，不做任何界面回显、不读任何 key。
    fetch(STATUS_URL)
      .then(function (r) {
        return r.json();
      })
      .then(function (v) {
        if (v && v.engine) {
          console.info("[voice] engine=" + v.engine + " available=" + v.available +
            (v.note ? " note=" + v.note : ""));
        }
      })
      .catch(function () {});
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }

  // 只暴露排障入口，不暴露内部状态机
  window.RSIVoiceInput = {
    url: TRANSCRIBE_URL,
    status: function () {
      return { phase: ST.phase, busy: ST.busy, recording: !!ST.recorder };
    },
    cancel: function () {
      stopRecording(false);
    },
  };
})();
