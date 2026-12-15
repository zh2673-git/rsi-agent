// 无头冒烟：把 manifest / pinyin / shell 三个脚本放进一个桩 DOM 里跑，
// 验「搜索真的能搜到」「启动对账真的报 0 个问题」「深链真的解析得出来」。
// 为什么不装 jsdom：整站零构建，为一个冒烟脚本引入 npm 依赖，会让 CI 多一条会烂的安装路径。
// 桩只需要 shell.js 真正用到的那几个 API（getElementById / querySelectorAll / classList / addEventListener）。
"use strict";
const fs = require("fs");
const path = require("path");
const vm = require("vm");

const WEB = process.argv[2] || ".";
const read = (p) => fs.readFileSync(path.join(WEB, p), "utf8");

// ── 桩 DOM ──────────────────────────────────────────────────────────────────
const nodes = new Map();
function mk(id, cls, attrs) {
  const n = {
    id, tagName: (attrs && attrs.tagName) || "DIV", dataset: (attrs && attrs.dataset) || {},
    children: [], parent: null, hidden: false, value: "", textContent: "", innerHTML: "",
    _cls: new Set((cls || "").split(/\s+/).filter(Boolean)),
    _on: {},
    get classList() {
      const s = this._cls;
      return {
        add: (c) => s.add(c), remove: (c) => s.delete(c), contains: (c) => s.has(c),
        toggle: (c, on) => (on === undefined ? (s.has(c) ? s.delete(c) : s.add(c)) : (on ? s.add(c) : s.delete(c))),
      };
    },
    set className(v) { this._cls = new Set(String(v).split(/\s+/).filter(Boolean)); },
    get className() { return [...this._cls].join(" "); },
    set onclick(f) { this._on.click = f; }, get onclick() { return this._on.click; },
    addEventListener(t, f) { (this._on[t] = this._on[t] || []).push(f); },
    click() { if (this._on.click) this._on.click({ target: this }); },
    focus() {}, select() {}, scrollIntoView() {},
    insertBefore(child, ref) { this.children.splice(this.children.indexOf(ref), 0, child); child.parent = this; return child; },
    appendChild(c) { this.children.push(c); c.parent = this; return c; },
    querySelectorAll(sel) {
      // 只支持 shell.js 用到的两种：button[data-tab] 与 .set-hit
      if (sel === "button[data-tab]") return this.children.filter((c) => c.tagName === "BUTTON" && c.dataset.tab);
      if (sel === ".set-hit") return [];
      return [];
    },
    querySelector(sel) { const r = this.querySelectorAll(sel); return r[0] || null; },
    closest() { return null; },
    get offsetWidth() { return 1; },
  };
  if (id) nodes.set(id, n);
  return n;
}

const drawer = mk("drawer", "");
const rail = mk("set-rail", "tabs drail");
const TABS = [
  ["llm", "LLM"], ["tools", "工具"], ["skills", "技能"], ["agent", "Agent"], ["groups", "群组"],
  ["memory", "记忆"], ["im", "通道"], ["publish", "分发"],
];
TABS.forEach(([t]) => {
  const b = mk(null, "", { tagName: "BUTTON", dataset: { tab: t } });
  b._on.click = () => { drawer._tab = t; };
  rail.appendChild(b);
});
mk("set-search", "");
mk("set-q", "");
mk("set-q-clear", "");
mk("set-hits", "");
mk("set-search-open", "");
mk("dclose", "");
const gearBtn = mk("gear", "");
gearBtn._on.click = () => drawer.classList.add("open");
mk("cap-overview", "");
TABS.forEach(([t]) => mk("tab-" + t, ""));

// manifest 里每个 anchor 都造一个节点（对账要求它们存在）
const manSrc = read("vendor/app-settings-manifest.js");
for (const m of manSrc.matchAll(/anchor:\s*"([^"]+)"/g)) mk(m[1], "");

const document = {
  getElementById: (id) => nodes.get(id) || null,
  querySelectorAll: (sel) => {
    if (sel === "button[data-tab]") return rail.children;
    if (sel === "#drawer .tabs button") return rail.children;
    return [];
  },
  querySelector: (sel) => (sel === ".dcols" ? mk("__dcols", "dcols") : null),
  addEventListener: () => {},
  createElement: () => mk(null, ""),
  activeElement: { tagName: "BODY" },
};
const win = {
  document, console, setTimeout, requestAnimationFrame: (f) => f(),
  location: { hash: "", pathname: "/", search: "" },
  history: { replaceState: (a, b, url) => { win.location.hash = String(url).startsWith("#") ? url : ""; } },
  addEventListener: () => {},
};
win.window = win;
const ctx = vm.createContext(win);
ctx.$ = (id) => nodes.get(id) || null;
ctx.esc = (s) => String(s == null ? "" : s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

for (const f of ["vendor/app-settings-manifest.js", "vendor/app-pinyin.js", "vendor/app-settings-shell.js"]) {
  vm.runInContext(read(f), ctx, { filename: f });
}

// ── 断言 ────────────────────────────────────────────────────────────────────
let bad = 0;
function ok(name, cond, extra) {
  console.log((cond ? "  ok  " : "  FAIL") + "  " + name + (extra ? "  -> " + extra : ""));
  if (!cond) bad++;
}

console.log("① 启动对账");
const probs = vm.runInContext("window.rsiSettingsAudit()", ctx);
ok("对账 0 问题", probs.length === 0, JSON.stringify(probs));

console.log("② 分组标题（按 manifest group 相邻比较插入）");
const groups = rail.children.filter((c) => c.className === "set-grp").map((c) => c.textContent);
ok("分组数 5", groups.length === 5, JSON.stringify(groups));
ok("分组名正确", groups.join(",") === "模型,能力,运行,记忆,进出", groups.join(","));

console.log("③ 搜索打分");
const cases = [
  ["模型", "llm"],
  ["mx", "llm"],        // 拼音首字母
  ["api_key", "llm"],
  ["压缩", "agent"],
  ["钉钉", "im"],
  ["小红书", "publish"],
];
for (const [q, wantTab] of cases) {
  const rows = vm.runInContext(`shellSearch(${JSON.stringify(q)})`, ctx);
  ok(`搜「${q}」有结果`, rows.length > 0, rows.length + " 条");
  ok(`搜「${q}」首位落在 ${wantTab}`, rows.length > 0 && rows[0].it.tab === wantTab,
     rows.length ? rows[0].it.tab + " / " + rows[0].it.label + " / " + rows[0].s : "无");
}
const exact = vm.runInContext('shellSearch("模型")', ctx);
ok("「模型」最高分 250（前缀层；页签别名封顶 150）",
   exact.length > 0 && exact[0].s === 250, JSON.stringify(exact.slice(0, 3).map((r) => [r.it.label, r.s])));
const aliasOnly = vm.runInContext('shellSearch("大模型")', ctx);
ok("纯别名「大模型」封顶 150", aliasOnly.length > 0 && aliasOnly[0].s === 150,
   JSON.stringify(aliasOnly.slice(0, 2).map((r) => [r.it.label, r.s])));

const none = vm.runInContext('shellSearch("zzzz不存在")', ctx);
ok("无结果返回空数组", none.length === 0);

console.log("④ 深链解析");
for (const [h, tab, anchor] of [
  ["#/settings/llm", "llm", null],
  ["#/settings/agent/agent-max-rounds", "agent", "agent-max-rounds"],
  ["#/settings/nope", "nope", null],
  ["#/board/tasks", null, null],
]) {
  const r = vm.runInContext(`shellParseHash(${JSON.stringify(h)})`, ctx);
  ok(`解析 ${h}`, (r ? r.tab : null) === tab && (r ? r.anchor : null) === anchor, JSON.stringify(r));
}

console.log("⑤ 打开设置会真的切页签 + 写深链");
vm.runInContext('window.rsiOpenSetting("agent", "agent-max-rounds")', ctx);
ok("切到 agent", drawer._tab === "agent", String(drawer._tab));
ok("深链已写", win.location.hash === "#/settings/agent/agent-max-rounds", win.location.hash);
ok("抽屉已开", drawer.classList.contains("open"), drawer.className);

console.log(bad === 0 ? "\n全部通过" : `\n${bad} 项失败`);
process.exit(bad === 0 ? 0 : 1);
