/* 手机远程控制桌面面板（局域网窄监听器开关 / 二维码配对 / Token 重置 / 手机预览 / 原 IM 通道入口）。
   整文件 IIFE + "use strict"，不声明任何全局词法绑定；仅暴露 window.RSI_OpenMobileHub。
   二维码为纯本地 JS 生成（Byte 模式，ECC Level L，版本 1–10），不走任何外部 CDN 或在线二维码接口。 */
(() => {
  "use strict";

  // ── 纯本地 QR Code 生成器（ECC Level L，Byte 模式，版本 1–10）─────────────────
  const QR_ECC_LEN = [0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18];
  const QR_NUM_BLOCKS = [0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4];
  const QR_ALIGN = [
    [], [],
    [6, 18], [6, 22], [6, 26], [6, 30], [6, 34],
    [6, 22, 38], [6, 24, 42], [6, 26, 46], [6, 28, 50],
  ];

  function qrRawModules(ver) {
    let r = (16 * ver + 128) * ver + 64;
    if (ver >= 2) {
      const na = Math.floor(ver / 7) + 2;
      r -= (25 * na - 10) * na - 55;
      if (ver >= 7) r -= 36;
    }
    return r;
  }

  function qrGfMul(x, y) {
    let z = 0;
    for (let i = 7; i >= 0; i--) {
      z = (z << 1) ^ ((z >>> 7) * 0x11d);
      z ^= ((y >>> i) & 1) * x;
    }
    return z & 0xff;
  }

  function qrRsDivisor(deg) {
    const out = new Array(deg).fill(0);
    out[deg - 1] = 1;
    let root = 1;
    for (let i = 0; i < deg; i++) {
      for (let j = 0; j < deg; j++) {
        out[j] = qrGfMul(out[j], root);
        if (j + 1 < deg) out[j] ^= out[j + 1];
      }
      root = qrGfMul(root, 2);
    }
    return out;
  }

  function qrRsRemainder(data, div) {
    const res = new Array(div.length).fill(0);
    for (const b of data) {
      const factor = b ^ res.shift();
      res.push(0);
      for (let i = 0; i < div.length; i++) res[i] ^= qrGfMul(div[i], factor);
    }
    return res;
  }

  function qrPushBits(arr, val, len) {
    for (let i = len - 1; i >= 0; i--) arr.push((val >>> i) & 1);
  }

  function qrGetBit(val, i) {
    return ((val >>> i) & 1) !== 0;
  }

  function qrMaskBit(mask, x, y) {
    switch (mask) {
      case 0: return (x + y) % 2 === 0;
      case 1: return y % 2 === 0;
      case 2: return x % 3 === 0;
      case 3: return (x + y) % 3 === 0;
      case 4: return (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0;
      case 5: return ((x * y) % 2) + ((x * y) % 3) === 0;
      case 6: return (((x * y) % 2) + ((x * y) % 3)) % 2 === 0;
      default: return (((x + y) % 2) + ((x * y) % 3)) % 2 === 0;
    }
  }

  function qrEncode(text) {
    let bytes;
    if (typeof TextEncoder !== "undefined") {
      bytes = Array.from(new TextEncoder().encode(String(text)));
    } else {
      bytes = [];
      const s = unescape(encodeURIComponent(String(text)));
      for (let i = 0; i < s.length; i++) bytes.push(s.charCodeAt(i));
    }
    let ver = 0;
    let capBits = 0;
    for (let v = 1; v <= 10; v++) {
      const rawCw = Math.floor(qrRawModules(v) / 8);
      const dataCw = rawCw - QR_ECC_LEN[v] * QR_NUM_BLOCKS[v];
      const cb = dataCw * 8;
      const need = 4 + (v < 10 ? 8 : 16) + bytes.length * 8;
      if (need <= cb) { ver = v; capBits = cb; break; }
    }
    if (!ver) return null;

    const bits = [];
    qrPushBits(bits, 4, 4); // Byte mode
    qrPushBits(bits, bytes.length, ver < 10 ? 8 : 16);
    for (const b of bytes) qrPushBits(bits, b, 8);
    const term = Math.min(4, capBits - bits.length);
    for (let i = 0; i < term; i++) bits.push(0);
    while (bits.length % 8 !== 0) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) {
      let b = 0;
      for (let j = 0; j < 8; j++) b = (b << 1) | bits[i + j];
      data.push(b);
    }
    for (let pad = 0xec; data.length * 8 < capBits; pad ^= 0xec ^ 0x11) data.push(pad);

    // 分块 + Reed-Solomon 纠错 + 交错
    const numBlocks = QR_NUM_BLOCKS[ver];
    const eccLen = QR_ECC_LEN[ver];
    const rawCw = Math.floor(qrRawModules(ver) / 8);
    const numShort = numBlocks - (rawCw % numBlocks);
    const shortLen = Math.floor(rawCw / numBlocks); // 含纠错码的短块总码字数
    const divisor = qrRsDivisor(eccLen);
    const blocks = [];
    let k = 0;
    for (let i = 0; i < numBlocks; i++) {
      const datLen = shortLen - eccLen + (i < numShort ? 0 : 1);
      const dat = data.slice(k, k + datLen);
      k += dat.length;
      blocks.push({ dat, ecc: qrRsRemainder(dat, divisor) });
    }
    const inter = [];
    const maxDat = shortLen - eccLen + 1;
    for (let i = 0; i < maxDat; i++) {
      for (const b of blocks) if (i < b.dat.length) inter.push(b.dat[i]);
    }
    for (let i = 0; i < eccLen; i++) {
      for (const b of blocks) inter.push(b.ecc[i]);
    }

    const size = ver * 4 + 17;
    const mod = Array.from({ length: size }, () => new Array(size).fill(false));
    const fn = Array.from({ length: size }, () => new Array(size).fill(false));
    const setFn = (x, y, dark) => {
      if (x >= 0 && x < size && y >= 0 && y < size) {
        mod[y][x] = !!dark;
        fn[y][x] = true;
      }
    };

    const drawFormat = (mask) => {
      const dataFmt = (1 << 3) | mask; // Level L 格式位前缀 = 01
      let rem = dataFmt;
      for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
      const fbits = ((dataFmt << 10) | rem) ^ 0x5412;
      for (let i = 0; i <= 5; i++) setFn(8, i, qrGetBit(fbits, i));
      setFn(8, 7, qrGetBit(fbits, 6));
      setFn(8, 8, qrGetBit(fbits, 7));
      setFn(7, 8, qrGetBit(fbits, 8));
      for (let i = 9; i < 15; i++) setFn(14 - i, 8, qrGetBit(fbits, i));
      for (let i = 0; i < 8; i++) setFn(size - 1 - i, 8, qrGetBit(fbits, i));
      for (let i = 8; i < 15; i++) setFn(8, size - 15 + i, qrGetBit(fbits, i));
      setFn(8, size - 8, true);
    };

    // 功能区
    for (let i = 0; i < size; i++) {
      setFn(6, i, i % 2 === 0);
      setFn(i, 6, i % 2 === 0);
    }
    const drawFinder = (cx, cy) => {
      for (let dy = -4; dy <= 4; dy++) {
        for (let dx = -4; dx <= 4; dx++) {
          const d = Math.max(Math.abs(dx), Math.abs(dy));
          setFn(cx + dx, cy + dy, d !== 2 && d !== 4);
        }
      }
    };
    drawFinder(3, 3);
    drawFinder(size - 4, 3);
    drawFinder(3, size - 4);
    const positions = QR_ALIGN[ver];
    for (const cy of positions) {
      for (const cx of positions) {
        if ((cx === 6 && cy === 6) || (cx === 6 && cy === size - 7) || (cx === size - 7 && cy === 6)) continue;
        for (let dy = -2; dy <= 2; dy++) {
          for (let dx = -2; dx <= 2; dx++) {
            setFn(cx + dx, cy + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
          }
        }
      }
    }
    drawFormat(0);

    // 数据位按 Z 字形填充
    let bitIdx = 0;
    const totalBits = inter.length * 8;
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      for (let vert = 0; vert < size; vert++) {
        for (let j = 0; j < 2; j++) {
          const x = right - j;
          const upward = ((right + 1) & 2) === 0;
          const y = upward ? size - 1 - vert : vert;
          if (!fn[y][x] && bitIdx < totalBits) {
            mod[y][x] = qrGetBit(inter[bitIdx >>> 3], 7 - (bitIdx & 7));
            bitIdx++;
          }
        }
      }
    }

    const applyMask = (mask) => {
      for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) {
          if (!fn[y][x] && qrMaskBit(mask, x, y)) mod[y][x] = !mod[y][x];
        }
      }
    };

    const penalty = () => {
      let score = 0;
      // 行/列连续同色
      for (let y = 0; y < size; y++) {
        let run = 1;
        for (let x = 1; x < size; x++) {
          if (mod[y][x] === mod[y][x - 1]) {
            run++;
            if (run === 5) score += 3;
            else if (run > 5) score++;
          } else run = 1;
        }
      }
      for (let x = 0; x < size; x++) {
        let run = 1;
        for (let y = 1; y < size; y++) {
          if (mod[y][x] === mod[y - 1][x]) {
            run++;
            if (run === 5) score += 3;
            else if (run > 5) score++;
          } else run = 1;
        }
      }
      // 2×2 方块
      for (let y = 0; y < size - 1; y++) {
        for (let x = 0; x < size - 1; x++) {
          const c = mod[y][x];
          if (c === mod[y][x + 1] && c === mod[y + 1][x] && c === mod[y + 1][x + 1]) score += 3;
        }
      }
      // 类定位符 1:1:3:1:1（前后各 4 个空白模块）
      for (let y = 0; y < size; y++) {
        let v = 0;
        for (let x = 0; x < size; x++) {
          v = ((v << 1) | (mod[y][x] ? 1 : 0)) & 0x7ff;
          if (x >= 10 && (v === 0x05d || v === 0x5d0)) score += 40;
        }
      }
      for (let x = 0; x < size; x++) {
        let v = 0;
        for (let y = 0; y < size; y++) {
          v = ((v << 1) | (mod[y][x] ? 1 : 0)) & 0x7ff;
          if (y >= 10 && (v === 0x05d || v === 0x5d0)) score += 40;
        }
      }
      let dark = 0;
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) if (mod[y][x]) dark++;
      const total = size * size;
      score += Math.floor(Math.abs((dark * 100) / total - 50) / 5) * 10;
      return score;
    };

    let bestMask = 0;
    let bestScore = Infinity;
    for (let m = 0; m < 8; m++) {
      applyMask(m);
      drawFormat(m);
      const p = penalty();
      if (p < bestScore) { bestScore = p; bestMask = m; }
      applyMask(m); // 撤销掩膜（模 2 异或，自反）
    }
    applyMask(bestMask);
    drawFormat(bestMask);
    return { size, modules: mod, version: ver, mask: bestMask };
  }

  function drawQr(canvas, text) {
    const qr = qrEncode(text);
    const ctx = canvas.getContext("2d");
    if (!qr) {
      canvas.width = 200;
      canvas.height = 200;
      ctx.fillStyle = "#fbfaf8";
      ctx.fillRect(0, 0, 200, 200);
      ctx.fillStyle = "#6e6a61";
      ctx.font = "13px sans-serif";
      ctx.textAlign = "center";
      ctx.fillText("链接过长，请复制链接", 100, 100);
      return false;
    }
    const quiet = 4;
    const total = qr.size + quiet * 2;
    const scale = Math.max(2, Math.floor(232 / total));
    canvas.width = total * scale;
    canvas.height = total * scale;
    ctx.fillStyle = "#ffffff";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.fillStyle = "#26251e";
    for (let y = 0; y < qr.size; y++) {
      for (let x = 0; x < qr.size; x++) {
        if (qr.modules[y][x]) ctx.fillRect((x + quiet) * scale, (y + quiet) * scale, scale, scale);
      }
    }
    return true;
  }

  // ── 桌面控制面板 ────────────────────────────────────────────────────────────
  const ICON_PHONE = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="6" y="2" width="12" height="20" rx="2.5"/><path d="M10 18h4"/></svg>';

  const SKELETON = `
<div class="mh-backdrop" data-mh-close="1"></div>
<div class="mh-dialog" role="dialog" aria-modal="true" aria-label="手机远程控制">
  <div class="mh-head">
    <div class="mh-head-left">
      <span class="mh-title-ico">${ICON_PHONE}</span>
      <div>
        <div class="mh-title">手机远程控制</div>
        <div class="mh-sub">同一局域网扫码配对 · 远程发消息、看进度、处理 Needs You 审批</div>
      </div>
    </div>
    <div class="mh-head-right">
      <span class="mh-pill" data-r="pill"><i class="mh-dot"></i><span data-r="pill-text">检查中…</span></span>
      <button type="button" class="mh-close" data-mh-close="1" title="关闭 (Esc)" aria-label="关闭">×</button>
    </div>
  </div>

  <div class="mh-body">
    <div class="mh-col mh-col-left">
      <section class="mh-card">
        <div class="mh-card-head">
          <h3>窄监听服务</h3>
          <span class="mh-muted-sm" data-r="status-meta">—</span>
        </div>
        <div class="mh-field-row">
          <label class="mh-field mh-field-port">
            <span>端口</span>
            <input type="number" min="0" max="65535" step="1" data-r="port" value="8725" />
          </label>
          <label class="mh-field mh-field-bind">
            <span>绑定地址 bind_host</span>
            <input type="text" spellcheck="false" data-r="bind" value="0.0.0.0" placeholder="0.0.0.0" />
          </label>
        </div>
        <div class="mh-chip-row">
          <button type="button" class="mh-chip" data-mh-bind="0.0.0.0">0.0.0.0（局域网手机可访问）</button>
          <button type="button" class="mh-chip" data-mh-bind="127.0.0.1">127.0.0.1（仅本机）</button>
          <span class="mh-muted-sm">端口填 0 可自动分配空闲端口</span>
        </div>
        <div class="mh-actions">
          <button type="button" class="mh-btn mh-btn-primary" data-mh-act="toggle">启动手机服务</button>
          <button type="button" class="mh-btn" data-mh-act="restart" hidden>应用配置并重启</button>
          <button type="button" class="mh-btn" data-mh-act="refresh">刷新状态</button>
        </div>
        <div class="mh-alert mh-alert-err" data-r="srv-err" hidden></div>
      </section>

      <section class="mh-card">
        <div class="mh-card-head">
          <h3>非同 Wi-Fi（外网）一键入口</h3>
          <span class="mh-muted-sm" data-r="aux-meta">—</span>
        </div>
        <div class="mh-muted-sm" style="margin-bottom:8px">
          手机换成流量/别的 Wi-Fi 时，只有 https 地址才能录音。下面的按钮由桌面端直接执行命令，不用你手敲 netsh 或 cloudflared。
        </div>
        <div class="mh-chip-row" data-r="mode-row">
          <span class="mh-muted-sm">接入方式：</span>
          <button type="button" class="mh-chip" data-mh-mode="auto">自动（全部）</button>
          <button type="button" class="mh-chip" data-mh-mode="lan">同 Wi-Fi</button>
          <button type="button" class="mh-chip" data-mh-mode="tunnel">cloudflared 外网</button>
          <button type="button" class="mh-chip" data-mh-mode="tailscale">Tailscale</button>
          <button type="button" class="mh-chip" data-mh-mode="lt">localtunnel 外网</button>
        </div>
        <div class="mh-muted-sm" data-r="mode-hint" style="margin:4px 0 8px">自动：列出全部可用地址</div>
        <div class="mh-actions">
          <button type="button" class="mh-btn mh-btn-primary" data-mh-act="fw-ensure">一键放行防火墙</button>
          <button type="button" class="mh-btn" data-mh-act="tunnel-start">一键开启隧道</button>
          <button type="button" class="mh-btn" data-mh-act="tunnel-stop" hidden>停止隧道</button>
          <button type="button" class="mh-btn" data-mh-act="diag">诊断 503</button>
          <button type="button" class="mh-btn" data-mh-act="open-components">组件中心（装 cloudflared）</button>
        </div>
        <div class="mh-alert mh-alert-err" data-r="aux-err" hidden></div>
        <div class="mh-alert" data-r="diag-box" hidden></div>
      </section>

      <section class="mh-card">
        <div class="mh-card-head">
          <h3>扫码配对与访问链接</h3>
          <span class="mh-muted-sm" data-r="lan-meta">—</span>
        </div>
        <div class="mh-pair">
          <div class="mh-qr-box">
            <canvas data-r="qr" width="232" height="232"></canvas>
            <div class="mh-qr-caption" data-r="qr-caption">二维码包含访问令牌</div>
          </div>
          <div class="mh-urls-wrap">
            <div class="mh-muted-sm" style="margin-bottom:6px">点击下方链接可切换二维码内容；手机需与电脑连接同一网络：</div>
            <div class="mh-urls" data-r="urls"></div>
          </div>
        </div>
        <div class="mh-actions">
          <button type="button" class="mh-btn" data-mh-act="copy-main" disabled>复制当前二维码链接</button>
          <button type="button" class="mh-btn" data-mh-act="open-phone-window" disabled>一键本机模拟手机视图</button>
        </div>
      </section>

      <section class="mh-card">
        <div class="mh-card-head">
          <h3>令牌（Token）与安全</h3>
          <button type="button" class="mh-btn mh-btn-sm mh-btn-warn" data-mh-act="ask-reset">重置 Token</button>
        </div>
        <div class="mh-confirm" data-r="reset-confirm" hidden>
          <div class="mh-confirm-text">确定重置 Token？重置后<strong>旧二维码与所有已配对手机立即失效</strong>（收到 401），需重新扫码配对。</div>
          <div class="mh-actions" style="margin-top:8px">
            <button type="button" class="mh-btn mh-btn-danger mh-btn-sm" data-mh-act="do-reset">确认重置</button>
            <button type="button" class="mh-btn mh-btn-sm" data-mh-act="cancel-reset">取消</button>
          </div>
        </div>
        <ul class="mh-sec-list">
          <li>令牌仅放在网址 <code>#token=…</code> 片段中，浏览器不会把它发给服务器路径或 Referer；页面会自动转成鉴权请求头。</li>
          <li>窄监听器只放行手机外壳与 <code>/api/mobile/*</code> 业务接口（会话/消息/审批/停止），<strong>不暴露</strong>模型配置、实例管理、Token 查询与服务开关接口。</li>
          <li>所有业务请求均需匹配 Token（Bearer / X-Mobile-Token），否则返回 401。请只在可信 Wi-Fi 下开启，用完及时停止服务。</li>
        </ul>
      </section>

      <section class="mh-card mh-im-card">
        <div>
          <h3>原 QQ / 钉钉 IM 机器人通道</h3>
          <p class="mh-muted-sm" style="margin-top:3px">原先的「手机」IM 配置已保留在设置抽屉的「通道」页（DingTalk Stream / QQ Bot）。</p>
        </div>
        <button type="button" class="mh-btn" data-mh-act="open-im">打开 IM 通道配置</button>
      </section>
    </div>

    <div class="mh-col mh-col-right">
      <section class="mh-card mh-preview-card">
        <div class="mh-preview-bar">
          <span class="mh-preview-title">内嵌手机界面预览</span>
          <div class="mh-preview-tools">
            <button type="button" class="mh-btn mh-btn-xs" data-mh-act="reload-preview" disabled>刷新</button>
            <button type="button" class="mh-btn mh-btn-xs" data-mh-act="open-local-tab" disabled>新标签打开</button>
          </div>
        </div>
        <div class="mh-phone-frame">
          <div class="mh-phone-notch"></div>
          <div class="mh-preview-stage" data-r="preview-stage">
            <div class="mh-preview-empty" data-r="preview-empty">
              <div>启动手机服务后，这里会实时显示手机端界面（使用 local_url）</div>
              <button type="button" class="mh-btn mh-btn-primary mh-btn-sm" data-mh-act="start-and-preview">立即启动并预览</button>
            </div>
            <iframe class="mh-preview-iframe" data-r="iframe" title="手机界面预览" src="about:blank"></iframe>
          </div>
          <div class="mh-phone-homebar"></div>
        </div>
      </section>
    </div>
  </div>
</div>`;

  const state = {
    root: null,
    open: false,
    status: null,
    selectedUrl: "",
    previewUrl: "",
    busy: false,
    mode: "auto",
    inputsTouched: false,
    timer: null,
    refreshSeq: 0,
    qr: null,
  };

  function el(tag, cls, text) {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = String(text);
    return n;
  }

  function ref(name) {
    return state.root ? state.root.querySelector(`[data-r="${name}"]`) : null;
  }

  function toast(msg, isErr) {
    if (typeof window.RSI_toast === "function") {
      try { window.RSI_toast(msg, !!isErr); return; } catch (_) {}
    }
    const d = el("div", "mh-toast", msg);
    document.body.appendChild(d);
    setTimeout(() => { try { d.remove(); } catch (_) {} }, isErr ? 6000 : 3500);
  }

  function errText(data, status) {
    if (data && data.error && data.error.message) return String(data.error.message);
    if (data && typeof data.message === "string" && data.message) return data.message;
    return "请求失败（HTTP " + status + "）";
  }

  async function api(path, method, bodyObj) {
    const opt = { method: method || "GET", cache: "no-store" };
    if ((method || "GET") !== "GET") {
      opt.headers = { "Content-Type": "application/json" };
      opt.body = JSON.stringify(bodyObj || {});
    }
    const resp = await fetch(path, opt);
    let data = null;
    try { data = await resp.json(); } catch (_) { data = null; }
    // X-RSI-VIA 是后端加的来路标记：narrow（局域网/本机直连）或 tunnel（经 cloudflared 中继）。
    // 503 时靠它判断是「中继到本机的隧道断了」还是「本机上游就挂了」。
    const via = (resp.headers && resp.headers.get && resp.headers.get("X-RSI-VIA")) || "";
    return { status: resp.status, ok: resp.ok, data, via: String(via || "") };
  }

  async function copyText(text) {
    if (!text) return false;
    try {
      if (navigator.clipboard && window.isSecureContext) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.cssText = "position:fixed;left:-9999px;top:0";
      document.body.appendChild(ta);
      ta.focus();
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return ok;
    } catch (_) { return false; }
  }

  function currentQrUrl() {
    const st = state.status;
    if (!st) return "";
    const urls = Array.isArray(st.urls) ? st.urls.filter((u) => typeof u === "string" && u) : [];
    if (state.selectedUrl && urls.includes(state.selectedUrl)) return state.selectedUrl;
    return st.mobile_url || urls[0] || st.local_url || "";
  }

  function renderStatus() {
    const st = state.status;
    const pill = ref("pill");
    const pillText = ref("pill-text");
    const srvErr = ref("srv-err");
    if (!st) {
      if (pill) pill.className = "mh-pill is-busy";
      if (pillText) pillText.textContent = "获取状态中…";
      return;
    }

    const running = !!st.running;
    pill.className = "mh-pill " + (running ? "is-ok" : "is-off");
    pillText.textContent = running ? "运行中" : (st.enabled ? "已启用未监听" : "已停止");

    const meta = ref("status-meta");
    if (meta) {
      meta.textContent = running
        ? `监听 ${st.bind_host}:${st.port} · 待审批 ${Number(st.needs_you || 0)}`
        : `未监听 · 待审批 ${Number(st.needs_you || 0)}`;
    }
    const lanMeta = ref("lan-meta");
    if (lanMeta) lanMeta.textContent = st.lan_ip ? `本机局域网 IP：${st.lan_ip}` : "";

    const portInput = ref("port");
    const bindInput = ref("bind");
    if (portInput && (!state.inputsTouched || document.activeElement !== portInput)) {
      if (!state.inputsTouched) portInput.value = String(st.port || 8725);
    }
    if (bindInput && !state.inputsTouched) bindInput.value = String(st.bind_host || "0.0.0.0");

    const toggleBtn = state.root.querySelector('[data-mh-act="toggle"]');
    const restartBtn = state.root.querySelector('[data-mh-act="restart"]');
    if (toggleBtn) {
      toggleBtn.disabled = state.busy;
      toggleBtn.textContent = state.busy ? "处理中…" : (running ? "停止手机服务" : "启动手机服务");
      toggleBtn.classList.toggle("mh-btn-danger", running);
      toggleBtn.classList.toggle("mh-btn-primary", !running);
    }
    if (restartBtn) restartBtn.hidden = !running;

    if (srvErr) {
      const errMsg = st.last_bind_error || "";
      srvErr.hidden = !errMsg;
      srvErr.textContent = errMsg ? "绑定错误：" + errMsg : "";
    }

    // URL 列表
    const urlsWrap = ref("urls");
    const allUrls = (Array.isArray(st.urls) ? st.urls.filter((u) => typeof u === "string" && u) : [])
      .concat(st.local_url ? [st.local_url] : []);
    const modeOf = (u) => {
      if (!u) return "other";
      if (u.includes(".ts.net/")) return "tailscale";
      // localtunnel（GitHub 开源，免注册）：*.loca.lt 走公网 https，不属于同 Wi-Fi
      if (u.includes(".loca.lt/")) return "lt";
      if (u.includes("trycloudflare.com") || (st.tunnel_hostname && u.includes("://" + st.tunnel_hostname + "/"))) return "tunnel";
      if (u.includes("://127.0.0.1:") || u.includes("://localhost:")) return "local";
      if (u.startsWith("https://")) return "lan";
      return "other";
    };
    const modeList = state.mode === "auto" ? allUrls : allUrls.filter((u) => modeOf(u) === state.mode);
    if (state.mode !== "auto" && state.selectedUrl && modeOf(state.selectedUrl) !== state.mode) state.selectedUrl = "";
    const qrUrl = state.mode === "auto" ? currentQrUrl() : (state.selectedUrl || modeList[0] || "");
    // 模式选择条：同 Wi-Fi / cloudflared / Tailscale / 自动
    const modeRow = ref("mode-row");
    if (modeRow) {
      for (const b of Array.from(modeRow.querySelectorAll("[data-mh-mode]"))) {
        b.classList.toggle("is-on", b.dataset.mhMode === state.mode);
      }
    }
    const modeHint = ref("mode-hint");
    if (modeHint) {
      const map = {
        auto: "自动：列出全部可用地址",
        lan: "同 Wi-Fi（局域网 https）",
        tunnel: "cloudflared 公网隧道",
        tailscale: "Tailscale（tailnet 内网 https，手机也要登录同一账号）",
        lt: "localtunnel 公网 https（免注册，域名随机）",
      };
      modeHint.textContent = map[state.mode] || "";
    }
    if (urlsWrap) {
      urlsWrap.textContent = "";
      const list = modeList;
      if (!list.length) {
        urlsWrap.appendChild(el("div", "mh-muted-sm",
          state.mode === "tunnel" ? "还没有公网隧道地址：先点上面的「一键开启隧道」"
            : state.mode === "tailscale" ? "还没有 Tailscale 地址：手机/电脑登录同一 tailnet 并执行 tailscale serve 后再看"
              : state.mode === "lt" ? "还没有 localtunnel 地址：先在电脑执行 mobile-link.py --mode lt 起隧道"
              : "暂无可用地址"));
      }
      for (const u of list) {
        const isLocal = u.includes("://127.0.0.1:") || u.includes("://localhost:");
        const isPublic = u.startsWith("https://") && !isLocal;
        const row = el("div", "mh-url-row" + (u === qrUrl ? " is-sel" : ""));
        const btnSel = el("button", "mh-url-select");
        btnSel.type = "button";
        btnSel.title = "设为二维码链接";
        btnSel.dataset.mhSelectUrl = u;
        btnSel.appendChild(el("span", "mh-url-tag" + (isLocal ? " is-local" : (isPublic ? " is-public" : "")), isLocal ? "本机" : (isPublic ? "公网" : "局域网")));
        btnSel.appendChild(el("code", "mh-url-code", u));
        const actions = el("div", "mh-url-actions");
        const copyBtn = el("button", "mh-btn mh-btn-xs", "复制");
        copyBtn.type = "button";
        copyBtn.dataset.mhCopy = u;
        const openBtn = el("button", "mh-btn mh-btn-xs", "打开");
        openBtn.type = "button";
        openBtn.dataset.mhOpen = u;
        actions.appendChild(copyBtn);
        actions.appendChild(openBtn);
        row.appendChild(btnSel);
        row.appendChild(actions);
        urlsWrap.appendChild(row);
      }
    }

    // 二维码
    const canvas = ref("qr");
    const qrCap = ref("qr-caption");
    if (canvas) {
      const canDraw = drawQr(canvas, qrUrl || "");
      canvas.dataset.url = qrUrl || "";
    }
    if (qrCap) {
      qrCap.textContent = running
        ? "二维码对应：" + (qrUrl === st.local_url ? "本机回环地址" : "手机扫码入口")
        : "服务未运行（预览链接，启动后生效）";
    }

    const canOpen = !!qrUrl && running;
    ["copy-main", "open-phone-window"].forEach((act) => {
      const b = state.root.querySelector(`[data-mh-act="${act}"]`);
      if (b) b.disabled = !canOpen || (act === "copy-main" && !qrUrl);
    });

    // 非同 Wi-Fi 一键区：按钮按隧道/cloudflared 可用性灰亮
    const auxMeta = ref("aux-meta");
    if (auxMeta) {
      auxMeta.textContent = st.tunnel_running
        ? "隧道运行中"
        : (st.cloudflared_found ? "隧道未开启" : "未找到 cloudflared");
    }
    const fwBtn = state.root.querySelector('[data-mh-act="fw-ensure"]');
    const tStart = state.root.querySelector('[data-mh-act="tunnel-start"]');
    const tStop = state.root.querySelector('[data-mh-act="tunnel-stop"]');
    if (fwBtn) fwBtn.disabled = state.busy;
    if (tStart) tStart.disabled = state.busy || !st.cloudflared_found || !!st.tunnel_running;
    if (tStop) tStop.hidden = !st.tunnel_running;

    // 预览 iframe
    const localUrl = st.local_url || "";
    const iframe = ref("iframe");
    const empty = ref("preview-empty");
    ["reload-preview", "open-local-tab"].forEach((act) => {
      const b = state.root.querySelector(`[data-mh-act="${act}"]`);
      if (b) b.disabled = !running || !localUrl;
    });
    if (empty) empty.hidden = running;
    if (iframe) {
      if (!running) {
        if (state.previewUrl !== "about:blank") {
          iframe.src = "about:blank";
          state.previewUrl = "about:blank";
        }
      } else if (localUrl && state.previewUrl !== localUrl) {
        state.previewUrl = localUrl;
        iframe.src = localUrl;
      }
    }
  }

  async function refreshStatus(silent) {
    const seq = ++state.refreshSeq;
    try {
      const r = await api("/api/mobile/status", "GET");
      if (seq !== state.refreshSeq || !state.open) return;
      if (r.ok && r.data && r.data.ok !== false) {
        state.status = r.data;
        renderStatus();
      } else if (!silent) {
        const srvErr = ref("srv-err");
        if (srvErr) {
          srvErr.hidden = false;
          // 503 不等于「服务挂了」：按来路（X-RSI-VIA）说清是哪一段断了。
          srvErr.textContent = r.status === 503
            ? explain503(r.via, null)
            : "读取状态失败：" + errText(r.data, r.status);
        }
      }
    } catch (e) {
      if (!silent && state.open) toast("无法连接桌面服务：" + (e && e.message ? e.message : e), true);
    }
  }

  async function doStart(overrideBtn) {
    if (state.busy) return;
    const portRaw = Number(ref("port") ? ref("port").value : 8725);
    const bindHost = (ref("bind") ? ref("bind").value : "0.0.0.0").trim() || "0.0.0.0";
    if (!Number.isInteger(portRaw) || portRaw < 0 || portRaw > 65535) {
      toast("端口须为 0–65535 的整数（0 为自动分配）", true);
      return;
    }
    // 简单 IP 字面量预检（后端 IpAddr 校验拒绝 localhost 等域名）
    const ipOk = /^\d{1,3}(\.\d{1,3}){3}$/.test(bindHost) || bindHost.includes(":");
    if (!ipOk) {
      toast("绑定地址须为 IP 字面量（如 0.0.0.0 或 127.0.0.1），不支持域名", true);
      return;
    }
    state.busy = true;
    renderStatus();
    try {
      const r = await api("/api/mobile/server/start", "POST", { port: portRaw, bind_host: bindHost });
      if (r.ok && r.data && r.data.ok !== false) {
        state.status = r.data;
        state.inputsTouched = false;
        state.selectedUrl = "";
        ref("port").value = String(r.data.port);
        ref("bind").value = String(r.data.bind_host);
        state.previewUrl = ""; // 强制 iframe 用新地址刷新
        renderStatus();
        toast("手机窄监听服务已启动：" + (r.data.mobile_url || r.data.local_url || ""));
      } else {
        const msg = errText(r.data, r.status);
        const srvErr = ref("srv-err");
        if (srvErr) { srvErr.hidden = false; srvErr.textContent = "启动失败：" + msg; }
        toast("启动失败：" + msg, true);
        await refreshStatus(true);
      }
    } catch (e) {
      toast("启动请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      renderStatus();
    }
  }

  async function doStop() {
    if (state.busy) return;
    state.busy = true;
    renderStatus();
    try {
      const r = await api("/api/mobile/server/stop", "POST", {});
      if (r.ok && r.data && r.data.ok !== false) {
        await refreshStatus(true);
        toast("手机窄监听服务已停止");
      } else {
        toast("停止失败：" + errText(r.data, r.status), true);
      }
    } catch (e) {
      toast("停止请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      renderStatus();
    }
  }

  async function doResetToken() {
    if (state.busy) return;
    state.busy = true;
    try {
      const r = await api("/api/mobile/token/reset", "POST", {});
      if (r.ok && r.data && r.data.ok !== false) {
        state.status = r.data;
        state.selectedUrl = "";
        state.inputsTouched = false;
        state.previewUrl = "";
        renderStatus();
        toast("Token 已重置：旧二维码与已配对手机已失效，请重新扫码");
        refreshStatus(true);
      } else {
        toast("重置失败：" + errText(r.data, r.status), true);
      }
    } catch (e) {
      toast("重置请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      const box = ref("reset-confirm");
      if (box) box.hidden = true;
      renderStatus();
    }
  }

  async function doFwEnsure() {
    if (state.busy) return;
    state.busy = true;
    renderStatus();
    const errBox = ref("aux-err");
    if (errBox) errBox.hidden = true;
    try {
      const r = await api("/api/mobile/firewall/ensure", "POST", {});
      if (r.ok && r.data && r.data.ok !== false) {
        state.fw = r.data;
        toast(r.data.already ? "防火墙已放行，无需重复添加" : "已添加防火墙放行规则：" + r.data.rule);
      } else {
        const msg = errText(r.data, r.status);
        if (errBox) { errBox.hidden = false; errBox.textContent = msg; }
        toast("放行失败：" + msg, true);
      }
    } catch (e) {
      toast("放行请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      renderStatus();
    }
  }

  async function doTunnelStart() {
    if (state.busy) return;
    state.busy = true;
    renderStatus();
    const errBox = ref("aux-err");
    if (errBox) errBox.hidden = true;
    try {
      const r = await api("/api/mobile/tunnel/start", "POST", {});
      if (r.ok && r.data && r.data.ok !== false) {
        toast("隧道已开启：" + (r.data.public_url || r.data.tunnel_hostname || ""));
        await refreshStatus(true);
      } else {
        const msg = errText(r.data, r.status);
        if (errBox) { errBox.hidden = false; errBox.textContent = msg; }
        toast("隧道开启失败：" + msg, true);
      }
    } catch (e) {
      toast("隧道请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      renderStatus();
    }
  }

  async function doTunnelStop() {
    if (state.busy) return;
    state.busy = true;
    renderStatus();
    try {
      const r = await api("/api/mobile/tunnel/stop", "POST", {});
      if (r.ok && r.data && r.data.ok !== false) toast("隧道已停止");
      else toast("停止隧道失败：" + errText(r.data, r.status), true);
    } catch (e) {
      toast("停止隧道请求失败：" + (e && e.message ? e.message : e), true);
    } finally {
      state.busy = false;
      await refreshStatus(true);
    }
  }

  // 503 不是说「服务挂了」，而是「哪一段断了」——via 决定该给哪种人话解释。
  function explain503(via, diag) {
    const t = (diag && diag.tunnel) || {};
    const n = Number(t.restarts || 0);
    if (via === "tunnel") {
      if (t.up === false || t.narrow_up === false) {
        return "手机连上了中继，但中继到本机的隧道断了，正在自动重拉（第 " + n + " 次）。"
          + (t.last_error ? "上次失败原因：" + t.last_error : "")
          + " 等十几秒再刷新；重拉 5 次仍失败就要在电脑上重新点一次「一键开启隧道」。";
      }
      return "手机连上了中继，但本机上游这次没应答（窄监听器可能刚重启）。稍等几秒再试。";
    }
    return "手机打不通本机的手机服务。请确认电脑上「窄监听服务」是启动状态、端口与二维码一致，"
      + "并且 Windows 防火墙已放行（点上面的「一键放行防火墙」）。";
  }

  function renderDiag(diag, via) {
    const box = ref("diag-box");
    if (!box) return;
    if (!diag || diag.ok === false) {
      box.hidden = false;
      box.textContent = "诊断失败：" + errText(diag, 0);
      return;
    }
    const t = diag.tunnel || {};
    const cf = diag.cloudflared || {};
    const up = diag.upstream || {};
    const backoff = Array.isArray(diag.backoff) ? diag.backoff.join("s → ") + "s" : "";
    const parts = [];
    parts.push("来路（X-RSI-VIA）：" + (via || "narrow"));
    parts.push("隧道：" + (t.up ? "运行中" : "未运行")
      + (t.url ? " · " + t.url : "")
      + " · 已重拉 " + Number(t.restarts || 0) + " 次"
      + (t.narrow_up === false ? " · 窄口未通" : ""));
    if (t.last_error) parts.push("最近错误：" + t.last_error);
    parts.push("cloudflared：" + (cf.state || "missing")
      + (cf.version ? " v" + cf.version : "")
      + (cf.path ? " · " + cf.path : ""));
    parts.push("本机上游：" + (up.host || "127.0.0.1") + ":" + Number(up.port || 0)
      + (up.reachable ? " 可达" : " 不可达"));
    if (backoff) parts.push("重拉退避表：" + backoff + "（最多 " + (diag.backoff || []).length + " 次）");
    parts.push(explain503(via, diag));
    box.hidden = false;
    box.textContent = parts.join("\n");
    box.style.whiteSpace = "pre-line";
  }

  async function doDiag() {
    const r = await api("/api/mobile/diag", "GET");
    if (r.ok && r.data && r.data.ok !== false) {
      renderDiag(r.data, r.via);
      return;
    }
    // diag 自己 503（隧道断着）时也给出解释，不要静默。
    const box = ref("diag-box");
    if (box) {
      box.hidden = false;
      box.style.whiteSpace = "pre-line";
      box.textContent = explain503(r.via, null) + "\n（诊断接口 HTTP " + r.status + "）";
    }
    toast("诊断请求失败：" + errText(r.data, r.status), true);
  }

  function openComponents() {
    closeModal();
    setTimeout(() => {
      try {
        if (window.RSI_Hub && typeof window.RSI_Hub.openExternalTab === "function") {
          window.RSI_Hub.openExternalTab("components");
          return;
        }
        if (window.RSI_Hub && typeof window.RSI_Hub.open === "function") {
          window.RSI_Hub.open("external", "components");
          return;
        }
      } catch (_) {}
      toast("打开组件中心失败：请手动点右上角「扩展 → 组件中心」装 cloudflared", true);
    }, 60);
  }

  function openImSettings() {
    closeModal();
    setTimeout(() => {
      try {
        if (typeof window.rsiOpenSetting === "function") {
          window.rsiOpenSetting("im");
          return;
        }
        if (typeof shellOpen === "function") {
          shellOpen("im");
          return;
        }
      } catch (_) {}
      try {
        const dr = document.getElementById("drawer");
        if (dr && !dr.classList.contains("open")) {
          const gear = document.getElementById("gear");
          if (gear) gear.click();
        }
        const tabBtn = document.querySelector('#set-rail button[data-tab="im"]');
        if (tabBtn) tabBtn.click();
        else toast("未找到 IM 通道设置页，请手动打开右上角设置 → 通道", true);
      } catch (e) {
        toast("打开 IM 设置失败：" + (e && e.message ? e.message : e), true);
      }
    }, 60);
  }

  function bindEvents(root) {
    root.addEventListener("click", (e) => {
      const closer = e.target.closest("[data-mh-close]");
      if (closer) {
        e.preventDefault();
        closeModal();
        return;
      }
      const bindChip = e.target.closest("[data-mh-bind]");
      if (bindChip) {
        const input = ref("bind");
        if (input) { input.value = bindChip.dataset.mhBind; state.inputsTouched = true; }
        return;
      }
      const modeBtn = e.target.closest("[data-mh-mode]");
      if (modeBtn) {
        state.mode = modeBtn.dataset.mhMode || "auto";
        state.selectedUrl = "";
        renderStatus();
        return;
      }
      const selUrlBtn = e.target.closest("[data-mh-select-url]");
      if (selUrlBtn) {
        state.selectedUrl = selUrlBtn.dataset.mhSelectUrl || "";
        renderStatus();
        return;
      }
      const copyBtn = e.target.closest("[data-mh-copy]");
      if (copyBtn) {
        copyText(copyBtn.dataset.mhCopy).then((ok) => toast(ok ? "链接已复制" : "复制失败，请手动选择复制", !ok));
        return;
      }
      const openBtn = e.target.closest("[data-mh-open]");
      if (openBtn) {
        window.open(openBtn.dataset.mhOpen, "_blank", "noopener");
        return;
      }
      const actBtn = e.target.closest("[data-mh-act]");
      if (!actBtn) return;
      const act = actBtn.dataset.mhAct;
      switch (act) {
        case "toggle":
          if (state.status && state.status.running) doStop(); else doStart();
          break;
        case "restart":
        case "start-and-preview":
          doStart();
          break;
        case "refresh":
          refreshStatus(false);
          break;
        case "copy-main": {
          const u = currentQrUrl();
          copyText(u).then((ok) => toast(ok ? "已复制链接（含配对 Token）" : "复制失败，请使用链接旁的复制按钮", !ok));
          break;
        }
        case "open-phone-window": {
          const u = currentQrUrl();
          if (u) window.open(u, "_blank", "width=430,height=880,resizable=yes,scrollbars=yes");
          break;
        }
        case "reload-preview": {
          if (state.status && state.status.local_url) {
            const iframe = ref("iframe");
            if (iframe) iframe.src = state.status.local_url;
            state.previewUrl = state.status.local_url;
          }
          break;
        }
        case "open-local-tab":
          if (state.status && state.status.local_url) window.open(state.status.local_url, "_blank", "noopener");
          break;
        case "ask-reset": {
          const box = ref("reset-confirm");
          if (box) box.hidden = !box.hidden;
          break;
        }
        case "do-reset":
          doResetToken();
          break;
        case "cancel-reset": {
          const box = ref("reset-confirm");
          if (box) box.hidden = true;
          break;
        }
        case "open-im":
          openImSettings();
          break;
        case "fw-ensure":
          doFwEnsure();
          break;
        case "tunnel-start":
          doTunnelStart();
          break;
        case "tunnel-stop":
          doTunnelStop();
          break;
        case "diag": {
          // 503 时才需要诊断：点一次就把 diag 与来路一起摊开。
          doDiag().catch((e) => toast("诊断失败：" + (e && e.message ? e.message : e), true));
          break;
        }
        case "open-components":
          openComponents();
          break;
        default:
          break;
      }
    });

    root.addEventListener("input", (e) => {
      if (e.target && (e.target.dataset && (e.target.dataset.r === "port" || e.target.dataset.r === "bind"))) {
        state.inputsTouched = true;
      }
    });

    document.addEventListener("keydown", (e) => {
      if (!state.open || e.key !== "Escape") return;
      const box = ref("reset-confirm");
      if (box && !box.hidden) { box.hidden = true; return; }
      closeModal();
    });
  }

  function ensureRoot() {
    if (state.root) return state.root;
    const root = el("div", "mh-root");
    root.hidden = true;
    root.innerHTML = SKELETON;
    document.body.appendChild(root);
    state.root = root;
    bindEvents(root);
    return root;
  }

  function openModal() {
    ensureRoot();
    document.body.appendChild(state.root);
    state.root.hidden = false;
    state.open = true;
    state.inputsTouched = false;
    state.selectedUrl = "";
    const box = ref("reset-confirm");
    if (box) box.hidden = true;
    refreshStatus(false);
    if (state.timer) clearInterval(state.timer);
    state.timer = setInterval(() => {
      if (state.open && !state.busy && !document.hidden) refreshStatus(true);
    }, 5000);
  }

  function closeModal() {
    if (!state.root) return;
    state.open = false;
    state.root.hidden = true;
    if (state.timer) { clearInterval(state.timer); state.timer = null; }
    const iframe = ref("iframe");
    if (iframe) {
      iframe.src = "about:blank";
      state.previewUrl = "about:blank";
    }
    if (typeof window.RSI_RefreshNeedsBadge === "function") {
      try { window.RSI_RefreshNeedsBadge(); } catch (_) {}
    }
  }

  window.RSI_OpenMobileHub = (opts) => {
    try {
      openModal(opts || {});
    } catch (e) {
      toast("打开手机远程控制面板失败：" + (e && e.message ? e.message : e), true);
    }
  };
})();
