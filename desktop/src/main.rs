#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! rsi-agent 桌面薄壳：先开窗口显示启动态，再后台拉起 host，就绪后导航到 Web UI。
//! 不引入第二套 UI、不改 host 业务代码；编排逻辑复用根目录 run.cmd。
mod host;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::menu::MenuBuilder;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::{NewWindowResponse, WebviewWindowBuilder};
use tauri::{Manager, RunEvent, WebviewUrl, WindowEvent};

// 本壳拥有的 run.cmd 进程 pid（Some = 自己拉起并负责回收；None = 复用外部实例）。
static OWNED_PID: Mutex<Option<u32>> = Mutex::new(None);

// 子窗口 label 序号：window.open 可能连续触发多次，label 必须唯一。
static WIN_SEQ: AtomicU64 = AtomicU64::new(0);

// 启动编排只跑一次：Tauri v2 必须在事件循环启动（RunEvent::Ready）后 navigate，
// 否则 WebView2 尚未就绪，导航被丢弃——窗口停在 about:blank 白屏。
static BOOTED: AtomicBool = AtomicBool::new(false);

// 退出时统一清理：只回收本壳拉起的 host（按端口 + 进程名校验），复用实例不碰。
// 点 X 与 Exit 事件都会调用，Mutex::take 保证只执行一次。
fn cleanup_owned() {
    let owned = OWNED_PID.lock().unwrap().take();
    if let Some(pid) = owned {
        host::stop_owned_tree(pid, &host::addr());
    }
}

// 启动页 / 错误页：纯本地 data URL，无 host 也能秒开。
// 视觉与 Web 端 #boot 遮罩是同一套语言（纸白径向底 + 陶土方章 + 炭黑单线 R + 一条发丝进度），
// 所以启动页收尾淡出时看到的就是界面本身的底，不再是「先霓虹赛博、再换一张脸」。
// 全部样式内联、零外部依赖；percent_encode 会把 # 等编码，避免被当作 URL fragment。
// 动效只碰 transform/opacity；prefers-reduced-motion 下一律静帧。
const SHELL_CSS: &str = r#"
*{box-sizing:border-box;margin:0}html,body{height:100%}
body{background:radial-gradient(120% 90% at 50% 34%,#fffefb 0%,#faf7f1 46%,#f3efe7 100%);
 color:#26251e;display:grid;place-items:center;overflow:hidden;-webkit-font-smoothing:antialiased;
 font:14px/1.65 "Segoe UI",system-ui,-apple-system,"PingFang SC","Noto Sans SC","Microsoft YaHei",sans-serif}
#f{position:fixed;inset:0;width:100%;height:100%;pointer-events:none;z-index:0}
.wrap{position:relative;z-index:1;display:flex;flex-direction:column;
 align-items:center;gap:18px;
 animation:wrap-in .4s ease .06s both}
.splash{animation:wrap-in .4s ease .06s both}
@keyframes wrap-in{from{opacity:0}to{opacity:1}}
.mark{width:56px;height:56px;border-radius:15px;display:grid;place-items:center;
 background:linear-gradient(135deg,#e6906c 0%,#d97757 56%,#b0563a 100%);
 box-shadow:0 12px 30px -12px rgba(176,86,58,.55),inset 0 1px 0 rgba(255,255,255,.34);
 animation:mark-in .62s cubic-bezier(.2,.7,.3,1) .08s both}
@keyframes mark-in{from{transform:scale(.9)}to{transform:scale(1)}}
.mark svg{width:100%;height:100%;display:block;fill:none;stroke:#fbf7ef;stroke-width:9;
 stroke-linecap:round;stroke-linejoin:round}
.word{display:flex;font:600 15px/1 "Segoe UI",system-ui,sans-serif;letter-spacing:.15em;color:#1c1b19}
.word i{font-style:normal;opacity:0;transform:translateY(5px);
 animation:letter-in .48s cubic-bezier(.2,.7,.3,1) forwards}
.word i:nth-child(1){animation-delay:.16s}.word i:nth-child(2){animation-delay:.205s}
.word i:nth-child(3){animation-delay:.25s}.word i:nth-child(4){animation-delay:.295s}
.word i:nth-child(5){animation-delay:.34s}.word i:nth-child(6){animation-delay:.385s}
.word i:nth-child(7){animation-delay:.43s}.word i:nth-child(8){animation-delay:.475s}
.word i:nth-child(9){animation-delay:.52s}
@keyframes letter-in{to{opacity:.82;transform:none}}
.msg{font-size:12.5px;color:#8a857a;opacity:0;animation:fade-in .5s ease .18s both}
.msg.err{color:#c94f4f}
.hint{margin-top:-10px;font-size:12px;color:#99948a;text-align:center;max-width:340px;
 line-height:1.7;opacity:0;animation:fade-in .5s ease .62s both}
@keyframes fade-in{to{opacity:1}}
.bar{width:168px;height:2px;border-radius:2px;background:rgba(28,27,25,.10);overflow:hidden}
.bar b{display:block;height:100%;width:34%;border-radius:2px;
 background:linear-gradient(90deg,#e6906c,#d97757);
 animation:bar-in 1.05s cubic-bezier(.45,.05,.55,.95) .12s infinite both}
@keyframes bar-in{0%{transform:translateX(-100%)}100%{transform:translateX(295%)}}
@media (prefers-reduced-motion:reduce){
 *{animation:none!important}
 .wrap,.msg,.hint{opacity:1}
 .word i{opacity:.82;transform:none}
 .bar b{width:100%}
 .mark{transform:none}
}
"#;

// mark 的几何与 desktop/icons/icon.ico 同一组坐标（100 网格、stroke 9、glyph 左上偏 1.5），
// 改一处必须同时改另一边，否则图标、启动页、界面侧栏会出现三种 R。
const MARK_SVG: &str = "<svg viewBox='0 0 100 100'><path \
d='M33 74V28h19a16 16 0 0 1 0 32H33M45 60l26 16' transform='translate(-1.5 -1.5)'/></svg>";

const WORDMARK: &str = "<div class=word><i>r</i><i>s</i><i>i</i><i>-</i><i>a</i><i>g</i><i>e</i><i>n</i><i>t</i></div>";

// 启动页星点：与 Web 端 #boot-field 同一套语言（淡彩七相、从四边飞向中心、
// 每 980ms 起一拍、三拍重叠），所以「点开图标 → 一边建链路一边铺开」是同一段
// 动画的延续，不是第二套开场。reduce 下只留一个静点。
const SHELL_JS: &str = r##"
(function(){
var cv=document.getElementById('f'),ctx=cv&&cv.getContext('2d');
if(!ctx)return;
var reduce=false;try{reduce=matchMedia('(prefers-reduced-motion: reduce)').matches}catch(e){}
var dpr=Math.min(devicePixelRatio||1,2),W=innerWidth,H=innerHeight;
if(!W||!H)return;
cv.width=Math.round(W*dpr);cv.height=Math.round(H*dpr);
ctx.setTransform(dpr,0,0,dpr,0,0);
var T=['230,146,150','234,172,126','224,200,128','150,199,158','134,196,199','146,172,219','178,160,214'];
var N=120,EVERY=980,T0=120,FL=820,FD=460,cx=W*0.5,cy=H*0.5,waves=[];
function spawn(now){
 var ps=[],i,s,t,x0,y0;
 for(i=0;i<N;i++){
  s=i%4;t=Math.random();
  if(s===0){x0=t*W;y0=-40}else if(s===1){x0=W+40;y0=t*H}
  else if(s===2){x0=t*W;y0=H+40}else{x0=-40;y0=t*H}
  ps.push({x0:x0,y0:y0,x1:cx+(Math.random()*2-1)*46,y1:cy+(Math.random()*2-1)*34,
   ti:(Math.random()*T.length)|0,sz:1.6+Math.random()*2.2,dl:Math.random()*180,
   w:0.6+Math.random()*0.9});
 }
 waves.push({t0:now,ps:ps});
 if(waves.length>3)waves.shift();
}
function ease(u){return u*u*(3-2*u)}
function draw(now){
 if(!waves.length)spawn(now);
 else if(now-waves[waves.length-1].t0>=EVERY)spawn(now);
 ctx.clearRect(0,0,W,H);
 var wo,i,p,x,y,a,u,t,e,wv;
 for(wo=0;wo<waves.length;wo++){
  wv=waves[wo];t=now-wv.t0;
  for(i=0;i<wv.ps.length;i++){
   p=wv.ps[i];u=(t-T0-p.dl)/(FL*p.w);
   if(u<=0){x=p.x0;y=p.y0;a=0.55}
   else if(u>=1){x=p.x1;y=p.y1;a=1-(t-T0-p.dl-FL*p.w)/FD}
   else{e=ease(u);x=p.x0+(p.x1-p.x0)*e;y=p.y0+(p.y1-p.y0)*e;a=0.55+0.25*Math.sin(Math.PI*u)}
   if(a<=0.01)continue;
   ctx.globalAlpha=Math.min(a,1)*0.5;
   ctx.fillStyle='rgba('+T[p.ti]+',1)';
   ctx.beginPath();ctx.arc(x,y,p.sz,0,6.28318);ctx.fill();
  }
 }
 ctx.globalAlpha=1;
 requestAnimationFrame(draw);
}
if(reduce){
 ctx.globalAlpha=0.4;ctx.fillStyle='rgba(146,172,219,1)';
 ctx.beginPath();ctx.arc(cx,cy,2,0,6.28318);ctx.fill();ctx.globalAlpha=1;
}else requestAnimationFrame(draw);
})();
"##;

// 启动页用字符串拼接而不是 format!：JS 里满屏花括号，format! 要求全写成 {{ }}，
// 一旦漏一个就是编译期报错或运行时静默丢行，代价远大于这两行 push_str。
fn splash_url() -> tauri::Url {
    let mut html = String::with_capacity(SHELL_CSS.len() + SHELL_JS.len() + 320);
    html.push_str("<!doctype html><meta charset=utf-8><style>");
    html.push_str(SHELL_CSS);
    html.push_str("</style><canvas id=f></canvas>");
    /* 2026-12-07：启动页与 Web 端 #boot 统一成**同一张脸**。
       改前这里是「一行灰字：正在建立本地链路 + 发丝进度」，刻意不放 mark
       （注释说「mark 留给 Web 端 #boot，否则同一个 R 在 1 秒内出现两次」）。
       代价是用户点开 exe 先看到一套没有品牌面的画面，1 秒后又被 Web 端的
       mark 版开场重放一遍 —— 两套开场。反馈原话：「开场的建立本地连接那个
       可以去掉，统一都做成 rsi-agent 正在加载、也就是第二个那个画面」。
       所以现在：壳里直接给 mark + rsi-agent + 进度条（与 #boot 逐像素同源：
       同一段 SVG 路径、同一组字号/字距/圆角/阴影），并且导航时带 noboot=1
       让 Web 端不再重放。全程只有一套开场。 */
    html.push_str("<div class=wrap splash><div class=mark>");
    html.push_str(MARK_SVG);
    html.push_str("</div>");
    html.push_str(WORDMARK);
    html.push_str("<div class=bar><b></b></div></div><script>");
    html.push_str(SHELL_JS);
    html.push_str("</script>");
    let pct = percent_encode(&html);
    tauri::Url::parse(&format!("data:text/html,{pct}")).expect("启动页 URL 非法")
}

fn error_url(msg: &str) -> tauri::Url {
    let safe = msg.replace('<', "&lt;").replace('>', "&gt;");
    let body = format!(
        "<!doctype html><meta charset=utf-8><style>{SHELL_CSS}</style>\
         <div class=wrap>\
         <div class=mark>{MARK_SVG}</div>{WORDMARK}\
         <div class=msg err>{safe}</div>\
         <div class=hint>请检查 run.cmd，或从终端手动启动 host</div></div>"
    );
    let pct = percent_encode(&body);
    tauri::Url::parse(&format!("data:text/html,{pct}")).expect("错误页 URL 非法")
}

// data URL 里只允许 unreserved 字符，其余按 UTF-8 字节百分号编码。
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn navigate(handle: &tauri::AppHandle, url: tauri::Url) {
    if let Some(win) = handle.get_webview_window("main") {
        if let Err(e) = win.navigate(url) {
            eprintln!("[rsi-desktop] 导航失败: {e}");
        }
    }
}

// 冷启动后让消息流默认贴底：长会话的 SSE 重放分批到达，固定延时轮询会漂移，所以保留常驻
// pin。语义：打开/加载时贴底；**用户主动上滚后交出控制权**，不再定时强制拉回；用户自己滚回
// 底部才恢复贴底。用 pinned 布尔标志替代旧的 userScrollUntil 时间窗——旧逻辑 8s 后自动
// 恢复贴底，正是用户「往上拉还是被拽回最下方」的根因。
// 通过 on_page_load 在 Web UI 加载完成后注入常驻脚本；只有**用户真实输入**（wheel/touch/key）
// 才 unpin，replay / 程序性置底产生的 scroll 不会误交权。不用 MutationObserver——重放上万次
// append 逐次读 scrollHeight 触发强制重排，实测约 6.3s。脚本幂等（window.__rsiSticky 单例）。
const STICKY_JS: &str = r#"(function(){
if(window.__rsiSticky)return;
var s=document.getElementById('stream');if(!s)return;
window.__rsiSticky=1;
var pinned=true;
function unpin(){pinned=false;}    // 用户主动上滚 → 交出控制权，不再自动贴底
// 只有用户真实输入才 unpin；replay / 程序性置底 / 滚动锚定产生的 scroll 一律忽略。
s.addEventListener('wheel',function(e){if(e.deltaY<0)unpin();},{passive:true});
s.addEventListener('touchstart',unpin,{passive:true});
s.addEventListener('keydown',function(e){if(e.key==='PageUp'||e.key==='ArrowUp'||e.key==='Home')unpin();},{passive:true});
// 用户自己滚回底部时恢复贴底（gap<64 只可能来自真实回底，程序置底本就 gap=0）。
s.addEventListener('scroll',function(){
  if(s.scrollHeight-s.scrollTop-s.clientHeight<64)pinned=true;
},{passive:true});
function pin(){
  if(!pinned)return;               // 用户已接管，不再打扰
  var gap=s.scrollHeight-s.scrollTop-s.clientHeight;
  if(gap>0)s.scrollTop=s.scrollHeight;
}
pin();
setInterval(pin,120);
})();"#;

// 桌面壳性能保护：runtime 前端给每个"进行中"工具卡的 .statedot::after 挂了
// `animation: pulse 1.3s infinite`。会话历史重放时大量 tool_call 未配对 tool_result，
// 卡片停在"进行中"状态，累积上千个无限 CSS 动画 → WebView2 renderer 被动画合成吃满
// （实测 1375 个 pulse 动画，暂停后 CPU 从 1.26 核降到 0.02 核）。这里在极端堆积时
// 注入降级 CSS：去掉脉冲扩散动画，用静态外圈保留"进行中"视觉（颜色仍在），不碰 runtime 源码。
// 阈值 50 + 滞回（<=5 恢复），正常会话（几个并发工具）不受影响。
const ANIM_GUARD_JS: &str = r#"(function(){
if(window.__rsiAnimGuard)return;
window.__rsiAnimGuard=1;
var THRESH=50, down=false, css=null;
setInterval(function(){
  try{
    var n=0, all=document.getAnimations();
    for(var i=0;i<all.length;i++){
      var a=all[i];
      if(a.playState==='running'&&a.animationName==='pulse')n++;
    }
    if(n>THRESH&&!down){
      down=true;
      css=document.createElement('style');css.id='rsi-anim-guard';
      css.textContent='.statedot::after{animation:none!important;box-shadow:0 0 0 3px var(--accent);opacity:.55}';
      document.head.appendChild(css);
    }else if(n<=5&&down){
      down=false;if(css){css.remove();css=null;}
    }
  }catch(e){}
},800);
})();"#;

// 桌面壳补预览：runtime 前端对 md 走页面内 overlay，但对 png/jpg/html/pdf/svg 等
// native 文件走 window.open("/files/...", "_blank")；Tauri 未注册 on_new_window 时
// WebView2 直接拒绝，故点图片/网页类产物没反应。这里在 Web UI 加载后覆盖 window.open，
// 把同源 /files/... 的打开请求改为页面内 overlay 渲染（图片/PDF/HTML 用 <img>/<iframe>），
// 复用 style.css 已有的 .fp-overlay 样式；外部链接保持新窗口原语义。不碰 runtime 源码。
const PREVIEW_JS: &str = r#"(function(){
if(window.__rsiPreviewPatch)return;
window.__rsiPreviewPatch=1;
function overlay(url,name){
  var mask=document.getElementById('rsi-native-preview');
  if(!mask){
    mask=document.createElement('div');mask.id='rsi-native-preview';mask.className='fp-overlay';
    mask.innerHTML='<div class="fp-box"><div class="fp-head"><span class="fp-name"></span><button class="btn ghost fp-close">关闭</button></div><div class="fp-body" style="height:100%;overflow:auto"></div></div>';
    document.body.appendChild(mask);
    var close=function(){var b=mask.querySelector('.fp-body');b.innerHTML='';mask.style.display='none';};
    mask.addEventListener('click',function(e){if(e.target===mask)close();});
    mask.querySelector('.fp-close').addEventListener('click',close);
  }
  mask.querySelector('.fp-name').textContent=name||url;
  var body=mask.querySelector('.fp-body');body.innerHTML='';
  var low=url.toLowerCase();
  var node;
  if(/\.svg(\?|$)/.test(low)||/\.png(\?|$)/.test(low)||/\.jpe?g(\?|$)/.test(low)||/\.gif(\?|$)/.test(low)||/\.webp(\?|$)/.test(low)){
    node=document.createElement('img');node.src=url;node.style.cssText='max-width:100%;max-height:100%;display:block;margin:auto;';
  }else{
    node=document.createElement('iframe');node.src=url;node.style.cssText='width:100%;height:100%;border:0;background:#fff;';
  }
  body.appendChild(node);mask.style.display='flex';
}
var orig=window.open;
window.open=function(u,target,feat){
  try{
    if(typeof u==='string'&&/^\/files\//.test(u)){
      var q=u.indexOf('?');var clean=q>=0?u.slice(0,q):u;
      if(!/\?download=1/.test(u)){overlay(u,decodeURIComponent(clean.split('/').pop()||u));return null;}
    }
  }catch(e){}
  return orig.apply(window,arguments);
};
})();"#;

fn main() {
    // 立即建窗口显示启动页；host 准备放后台线程，避免「先阻塞再开窗」。
    let app = tauri::Builder::default()
        // Q4：在 Web UI 页面加载完成后注入贴底脚本（此回调在 Tauri 事件循环上执行，
        // eval 才可靠命中已挂载的 DOM；后台线程定时 eval 实测静默失败）。data: 启动页
        // 无 #stream，直接跳过；只有 http(s) 的 Web UI 需要贴底。
        .on_page_load(|webview, payload| {
            use tauri::webview::PageLoadEvent;
            if payload.event() == PageLoadEvent::Finished
                && matches!(payload.url().scheme(), "http" | "https")
            {
                if let Err(e) = webview.eval(STICKY_JS) {
                    eprintln!("[rsi-desktop] 贴底脚本注入失败: {e}");
                }
                if let Err(e) = webview.eval(PREVIEW_JS) {
                    eprintln!("[rsi-desktop] 预览补丁注入失败: {e}");
                }
                if let Err(e) = webview.eval(ANIM_GUARD_JS) {
                    eprintln!("[rsi-desktop] 动画保护注入失败: {e}");
                }
            }
        })
        // 主窗口改由代码创建（tauri.conf.json 的 windows 置空），才能在 WebviewWindowBuilder
        // 上挂 on_new_window：否则 WebView2 默认拒绝一切 window.open——「▣ 新窗口」按钮
        // 选完路径后 window.open("about:blank") 占位窗打不开，实例虽已建好却看不到界面。
        // 这里对所有子窗口请求都真建一个 Tauri 窗口并加载目标 URL。
        .setup(|app| {
            let handle = app.handle().clone();
            let win_handle = handle.clone(); // on_new_window 闭包独占

            let main = WebviewWindowBuilder::new(
                &handle,
                "main",
                WebviewUrl::External("about:blank".parse().unwrap()),
            )
            .title("rsi-agent")
            .inner_size(1280.0, 800.0)
            .min_inner_size(900.0, 600.0)
            .on_new_window(move |url, features| {
                let seq = WIN_SEQ.fetch_add(1, Ordering::SeqCst);
                let label = format!("child-{seq}");
                let title = url.to_string();
                let builder = WebviewWindowBuilder::new(&win_handle, label, WebviewUrl::External(url))
                    .window_features(features)
                    .title(title);
                match builder.build() {
                    Ok(window) => NewWindowResponse::Create { window },
                    Err(e) => {
                        eprintln!("[rsi-desktop] 打开子窗口失败: {e}");
                        NewWindowResponse::Deny
                    }
                }
            })
            .build()?;
            let _ = main; // 窗口句柄由 app 持有；就绪后由 Ready 编排导航到 Web UI
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用失败（检查 desktop/tauri.conf.json）");

    let handle = app.handle().clone();

    // 系统托盘：点 X 只是隐藏到托盘，右键托盘图标 → 完全退出。
    let tray_menu = MenuBuilder::new(&handle)
        .text("quit", "完全退出")
        .build()
        .expect("创建托盘菜单失败");
    let _tray = TrayIconBuilder::new()
        .icon(app.default_window_icon().cloned().expect("缺少窗口图标"))
        .tooltip("rsi-agent")
        .menu(&tray_menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            if event.id() == "quit" {
                cleanup_owned();
                app.exit(0);
            }
        })
        .on_tray_icon_event(|_tray, event| {
            // 左键单击托盘图标：显示并聚焦窗口。
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if let Some(win) = _tray.app_handle().get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        })
        .build(&handle)
        .expect("创建系统托盘失败");

    app.run(|handle, event| {
        match event {
            // 启动编排：Tauri v2 的 WebView2 在事件循环启动后才就绪；在此之前的 navigate
            // 会被静默丢弃，窗口永远停在 about:blank（白屏）。因此必须在 Ready 里导航。
            // 用 BOOTED 保证只跑一次（Ready 可能随事件循环恢复再次触发）。
            RunEvent::Ready => {
                if BOOTED.swap(true, Ordering::SeqCst) {
                    return;
                }
                // 先显示壳里的极简启动条（只有一行字 + 发丝进度，**没有** mark/wordmark：mark 留给 Web 端 #boot，否则同一个 R 在 1 秒内出现两次），再导航。
                let splash_at = std::time::Instant::now();
                navigate(handle, splash_url());

                let h = handle.clone();
                std::thread::spawn(move || {
                    let addr = host::addr();
                    /* noboot=1：壳里的启动页已经放过 mark + 字母 + 进度条这一套，
                       Web 端 #boot 再放一遍就是同一个 R 二次出现（app-boot.js
                       读到这个参数会直接摘掉遮罩）。带参数不影响其它任何路由。 */
                    let target_url = match tauri::Url::parse(&format!("http://{addr}/?noboot=1")) {
                        Ok(u) => u,
                        Err(e) => {
                            navigate(&h, error_url(&format!("地址非法: {e}")));
                            return;
                        }
                    };

                    // ensure_ready 可能拉起 run.cmd（异步返回，不再同步等 180s）。
                    match host::ensure_ready() {
                        Ok(owned) => {
                            if let Some((_child, pid)) = owned {
                                *OWNED_PID.lock().unwrap() = Some(pid);
                                // 自己拉起的：等端口真正就绪。
                                if !host::wait_ready(&addr, 180) {
                                    navigate(&h, error_url("host 在 180s 内未就绪，请手动运行 run.cmd"));
                                    return;
                                }
                            }
                            // 启动页至少停留 900ms：host 已存活时 ensure_ready 立即返回，
                            // 没有这道下限会瞬间跳过 splash（用户反馈「直接进界面」）。
                            // H5：2s → 900ms —— Web 端 #boot 的开场（mark + 全屏星点向中心
                            // 聚拢）现在会真的播，壳里那段越短，越像「一次开场」。
                            /* 1150ms：与 Web 端 #boot 的 MIN 同一个数，保证
                               mark 缩放（.62s，.08s 起）+ 九个字母上浮（最后一个
                               落在 ~1.02s）都演完再切走。少于这个数是「闪一下」。 */
                            if let Some(rest) = std::time::Duration::from_millis(1150)
                                .checked_sub(splash_at.elapsed())
                            {
                                std::thread::sleep(rest);
                            }
                            // 导航到 Web UI。后台线程的 navigate 由 Tauri dispatch 到主事件循环，
                            // 此时循环已在运行，能正确提交（修复白屏的关键）。
                            navigate(&h, target_url);
                        }
                        Err(e) => {
                            navigate(&h, error_url(&format!("host 启动失败: {e}")));
                        }
                    }
                });
            }
            // 点 X：只有主窗口隐藏到托盘（不清理 host，可再从托盘打开）；子窗口（window.open
            // 打开的实例窗口）必须真正关闭——否则全局 prevent_close 会拦住子窗口，却转去
            // 隐藏 main，表现为「关新窗口却关掉了主窗、新窗口反而关不掉」。
            RunEvent::WindowEvent {
                label,
                event: WindowEvent::CloseRequested { api, .. },
                ..
            } => {
                if label == "main" {
                    api.prevent_close();
                    if let Some(win) = handle.get_webview_window("main") {
                        let _ = win.hide();
                    }
                }
                // 子窗口不 prevent_close：交给 Tauri 正常销毁对应窗口。
            }
            // 兜底清理：任何其它退出路径（系统关机、托盘菜单 exit 之后）都确保释放自有 host。
            // OWNED_PID.take() 幂等；复用外部实例时 OWNED_PID=None，完全 no-op。
            RunEvent::Exit => cleanup_owned(),
            _ => {}
        }
    });
}
