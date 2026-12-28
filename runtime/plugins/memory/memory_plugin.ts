// memory guest 插件（TypeScript，Process 域 gRPC）。
//
// 线契约：
//   {"op":"append","session_id":str,"messages":[Msg...]} → {"ok":true,"count":int}
//   {"op":"get","session_id":str,"limit"?:int}           → {"ok":true,"messages":[Msg...]}
//   {"op":"clear","session_id":str}                      → {"ok":true}
//   {"op":"summarize","session_id":str,"summary":str,"keep_last"?:int}
//       → {"ok":true,"count":int}   —— 上下文压缩（Phase 2-2）：历史替换为
//         [压缩标记消息] + 最近 keep_last 条（默认 10）；孤儿 tool 消息防撕裂。
//   {"op":"trace.append","session_id":str,"events":[Event...]} → {"ok":true,"count":int}
//   {"op":"trace.read","session_id":str,"after"?:int}          → {"ok":true,"events":[Event],"next":int}
//   {"op":"rollback","session_id":str,"upto_user_index":int}   → {"ok":true,"removed_messages","removed_events"}
//       R2 回滚（物理截断语义）：按「第 upto_user_index 条 user 消息」（0 基）把该条及
//       之后的一切截掉——会话消息（LLM 上下文）与 trace 事件日志（UI 重放）原子同滚，
//       先算两侧切点、任一越界即整体失败不落盘。user 计数口径以 trace user 事件为准
//       （UI 真相源，前端气泡序号即此）；memory 经压缩只留「标记 + 最近 K 条」，两侧
//       user 数天然不对齐 → 尾部对齐（压缩只裁头部）：回滚点在保留区 → 保标记截到
//       该轮前；落在摘要区 → 标记与消息全清（摘要与回滚区间重叠，保留即上下文残留，
//       agent 会误以为已回滚的材料还在）。无 trace 文件的纯 memory 会话按 memory 侧
//       真实 user 计数定位，压缩标记随截断一并丢弃。
//   {"op":"memory.recall","session_id":str,"query"?:str,"limit"?:int}
//       → {"ok":true,"items":[{kind,ts,session_id,cursor,preview}]} —— 摘要级召回（≤5 条）
//   {"op":"session.index"} → {"ok":true,"sessions":[{id,title,updated_at,event_count,last_cursor}]}
//   {"op":"trace.meta","session_id":str} → {"ok":true,"exists":bool,"size":int,"mtime_ms":int,"total_events":int,"end_cursor":int}  —— 完整 trace 的有效事件总数与真实末尾绝对游标（M 轮新增）
//   {"op":"session.skills","session_id":str} → {"ok":true,"skills":[str],"total_events":int}  —— 会话级已加载技能（扫描完整 trace，去重保序；M 轮新增）
//       以上 trace.meta / session.skills 为 M 轮（长 trace 绝对游标 + 会话级技能作用域）纯追加 op；旧 op 语义逐字不变。
//       以上为 Q 轮 Phase 2 纯追加 op；旧 op 语义逐字不变（工作集视图仍为 sessions/<safe>.json），
//       原文/压缩/回滚/UI 事件另追加到 events/<safe>.jsonl（append-only sidecar）。
// 服务于审计/恢复/UI 重放（与 memory「模型上下文」是不同关注点，dsh：Model-visible means logged）。
// Msg = {role, content?, tool_calls?, tool_call_id?} —— 与 agent-loop 的 contract.rs 镜像。
//
// 存储：内存 Map + 每会话一个 JSON 文件（MEMORY_DATA_DIR 或 ./data/sessions/）。
// Semantics::Serial 语义下同步读写安全。
import { serve, type Plugin, type PluginManifest } from "./guest_sdk.ts";
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

interface ToolCall {
  id: string;
  name: string;
  arguments: unknown;
}
interface Msg {
  role: string;
  content?: string | null;
  tool_calls?: ToolCall[];
  tool_call_id?: string;
}

function dataDir(): string {
  const configured = process.env.MEMORY_DATA_DIR;
  if (configured) return configured;
  const here = path.dirname(fileURLToPath(import.meta.url));
  return path.join(here, "data");
}

function sessionsDir(): string {
  const dir = path.join(dataDir(), "sessions");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function sessionFile(id: string): string {
  // 会话 id 仅作为文件名；过滤路径分隔符防穿越
  const safe = id.replace(/[^A-Za-z0-9._-]/g, "_");
  return path.join(sessionsDir(), `${safe}.json`);
}

const tracesDir = (): string => {
  const dir = path.join(dataDir(), "traces");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
};

const traceFile = (id: string): string =>
  path.join(tracesDir(), `${id.replace(/[^A-Za-z0-9._-]/g, "_")}.jsonl`);

const sessions = new Map<string, Msg[]>();

function loadIfAbsent(sessionId: string): Msg[] {
  let msgs = sessions.get(sessionId);
  if (msgs) return msgs;
  const file = sessionFile(sessionId);
  let text = "";
  try {
    text = fs.readFileSync(file, "utf8");
  } catch {
    /* 尚无会话文件：正常路径 */
  }
  if (text) {
    try {
      msgs = JSON.parse(text) as Msg[];
    } catch (e) {
      // P4：半文件/损坏——过去静默当空会话，数据丢失无告警。响亮提示但保持可用
      // （配 persist 的 tmp+rename 原子写后，新数据不应再出现此路径）。
      console.error(`[memory] 会话文件解析失败（可能为历史半文件），按空会话继续: ${file} (${e})`);
      msgs = [];
    }
  } else {
    msgs = [];
  }
  sessions.set(sessionId, msgs);
  return msgs;
}

function persist(sessionId: string, msgs: Msg[]): void {
  const file = sessionFile(sessionId);
  if (msgs.length === 0) {
    try {
      fs.rmSync(file, { force: true });
    } catch {
      /* 首次 clear 前 file 可能不存在 */
    }
    return;
  }
  // P4：原子写（tmp + rename）——writeFileSync 直写在崩溃/断电时可能留下半文件，
  // 读侧解析失败会静默当空会话（整段会话记忆蒸发且无告警）。同目录 tmp 保证同盘 rename。
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(msgs), "utf8");
  fs.renameSync(tmp, file);
}

// P4：trace 行索引（假分页治理）。trace.read 过去每次轮询（网关 300ms 一次）全文件重读
// + 全行 JSON.parse（O(全文件)）；大 trace（5MB+）下每 300ms 一次全量解析纯烧 CPU。
// 增量索引缓存 = {已扫描字节位置, mtimeMs, 各事件行字节偏移, 已加载技能}：
// - 文件未变 → 直接复用（O(1)）；
// - 文件只追加（size 增长且边界签名一致）→ 仅扫描新增尾部（O(新增字节)）；
// - 文件变短 / 内容被改写（如回滚 truncate）→ 全量重建一次。
// session.skills 的技能集合同样随索引增量维护：过去每轮对话都重扫完整 trace（144MB
// 的 main.jsonl 实测约 1s/轮且随文件线性增长），现在稳态只扫新增尾部。
// 末尾未以换行结束的半行不索引（并发写入的瞬时态），留待下次追加后一起处理。
type TraceIndex = {
  scanned: number; // 已处理到的字节位置（最后一个完整行之后）
  mtimeMs: number;
  offsets: number[]; // 有效事件行的起始字节偏移
  skills: string[]; // skill_loaded 技能名（去重保序）
  tailSig: string; // scanned 前最多 64 字节的签名，用于识别文件被截断后重新增长
};
const traceIdx = new Map<string, TraceIndex>();

function traceTailSig(file: string, end: number): string {
  if (end <= 0) return "";
  const start = Math.max(0, end - 64);
  const len = end - start;
  const fd = fs.openSync(file, "r");
  try {
    const buf = Buffer.alloc(len);
    const n = fs.readSync(fd, buf, 0, len, start);
    return buf.subarray(0, n).toString("utf8");
  } finally {
    fs.closeSync(fd);
  }
}

/// 扫描 [base, end) 内以 \n 结尾的完整行：有效事件偏移追加进 offsets，skill_loaded
/// 技能名追加进 skills（去重保序）。返回最后处理到的字节位置（未完结的半行不计入）。
function scanTraceRange(
  file: string,
  base: number,
  end: number,
  offsets: number[],
  skills: string[],
  seen: Set<string>,
): number {
  if (end <= base) return base;
  const fd = fs.openSync(file, "r");
  let buf: Buffer;
  try {
    buf = Buffer.alloc(end - base);
    let read = 0;
    while (read < buf.length) {
      const n = fs.readSync(fd, buf, read, buf.length - read, base + read);
      if (n <= 0) break;
      read += n;
    }
    if (read < buf.length) buf = buf.subarray(0, read);
  } finally {
    fs.closeSync(fd);
  }
  let lineStart = 0;
  let consumed = base;
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] !== 0x0a) continue;
    const raw = buf.toString("utf8", lineStart, i).trim();
    if (raw) {
      try {
        const ev = JSON.parse(raw) as { type?: unknown; skill?: unknown } | null;
        offsets.push(base + lineStart);
        if (
          ev &&
          ev.type === "skill_loaded" &&
          typeof ev.skill === "string" &&
          ev.skill.length > 0 &&
          !seen.has(ev.skill)
        ) {
          seen.add(ev.skill);
          skills.push(ev.skill);
        }
      } catch {
        /* 损坏行（半行写入容忍）：不进索引 */
      }
    }
    consumed = base + i + 1;
    lineStart = i + 1;
  }
  return consumed;
}

function traceIndex(file: string): TraceIndex {
  const st = fs.statSync(file);
  const hit = traceIdx.get(file);
  if (hit && hit.scanned === st.size && hit.mtimeMs === st.mtimeMs) return hit;
  if (hit && st.size > hit.scanned && traceTailSig(file, hit.scanned) === hit.tailSig) {
    // 仅尾部追加：只扫描新增区间（O(新增)），技能集合同步增量更新。
    const seen = new Set<string>(hit.skills);
    const scanned = scanTraceRange(file, hit.scanned, st.size, hit.offsets, hit.skills, seen);
    hit.scanned = scanned;
    hit.mtimeMs = st.mtimeMs;
    hit.tailSig = traceTailSig(file, scanned);
    return hit;
  }
  // 首次读取 / 文件被截断或改写：全量重建一次。
  const offsets: number[] = [];
  const skills: string[] = [];
  const seen = new Set<string>();
  const scanned = scanTraceRange(file, 0, st.size, offsets, skills, seen);
  const idx: TraceIndex = {
    scanned,
    mtimeMs: st.mtimeMs,
    offsets,
    skills,
    tailSig: traceTailSig(file, scanned),
  };
  traceIdx.set(file, idx);
  return idx;
}

function traceOffsets(file: string): number[] {
  return traceIndex(file).offsets;
}

// X3（首屏性能，实测 67x）：每条事件都读满 1MB 的代价。
// 原实现 `Math.min(1 << 20, size - off)` 是「从 off 读到文件尾，但最多 1MB」——
// 实际每次分配并读入 1MB，只为取出其中的第一行。main.jsonl 有 14568 条事件、
// 平均行长 1027B：单批 800 条就读 800MB，全量重放读入 14.2GB（文件才 14MB），
// 实测 32s，页面打开看到的就是长时间空白。
// 索引 (traceOffsets) 本来就有下一行的字节偏移，传进来即可按行长精确读：
// 单批 1757ms → 26ms。`end` 缺省（末行 / 未知）时才退回原来的 1MB 上限。
// 提速：由调用方持有已打开的 fd 与文件大小（整页只 open/close 一次）。
// 旧实现每条事件都 openSync + fstatSync + closeSync，Windows 下实测约 0.6ms/条，
// 800 条/页 ≈ 0.5s，主 trace 全量重放 90 页要 ~48s。
function readEventLine(fd: number, size: number, off: number, end?: number): unknown {
  const cap = Math.min(1 << 20, size - off); // 单事件上限 1MB（与分页字节预算同量级）
  if (cap <= 0) return null;
  const len = end !== undefined && end > off ? Math.min(end - off, cap) : cap;
  const buf = Buffer.alloc(len);
  fs.readSync(fd, buf, 0, len, off);
  const t = buf.toString("utf8").split("\n")[0].trim();
  try {
    return JSON.parse(t);
  } catch {
    return null;
  }
}

function err(message: string): { ok: false; error: { message: string } } {
  return { ok: false, error: { message } };
}

// ── Q 轮 Phase 2：append-only sidecar + session.index + recall + TTL ──────────
// 设计取舍（「换底座、不换视图」）：sessions/<safe>.json 仍是 LLM 工作集的唯一
// 视图，get/summarize/rollback 语义与旧版逐字一致（e2e 断言不破）；所有原始
// 消息、压缩摘要、trace 事件另行追加到 events/<safe>.jsonl，原文永不因压缩删除。
// SessionEvent = {ts, kind, ...}，白名单字段投影供 memory.recall 摘要级召回。
const eventsDir = (): string => {
  const dir = path.join(dataDir(), "events");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
};
const eventFile = (id: string): string =>
  path.join(eventsDir(), `${id.replace(/[^A-Za-z0-9._-]/g, "_")}.jsonl`);
const indexFile = (): string => path.join(dataDir(), "session.index.json");

// P1 空间卫生：events sidecar 是 append-only，单个活跃会话可长到几十 MB。
// 按大小轮转：超过 EVENT_ROTATE_BYTES（缺省 16MB）就把当前文件挪进 events/archive/
// <safe>.<ts>.jsonl，新写入从空文件开始。events 只是摘要级召回源（recall 本来就只看
// 最近 2000 行），轮转不影响会话工作集（sessions/<safe>.json 才是 LLM 视图）。
// traces 的轮转涉及全局游标语义（turn start/end_cursor 是事件序号），不做在线轮转，
// 由离线脚本 scripts/archive_traces.py 在确认会话不再活跃后归档。
const EVENT_ROTATE_BYTES = (): number => {
  const raw = Number(process.env.EVENT_ROTATE_BYTES ?? 16 * 1024 * 1024);
  return Number.isFinite(raw) && raw > 0 ? raw : 16 * 1024 * 1024;
};
function rotateEventsIfNeeded(sessionId: string): void {
  const file = eventFile(sessionId);
  try {
    const st = fs.statSync(file);
    if (st.size < EVENT_ROTATE_BYTES()) return;
    const dir = path.join(eventsDir(), "archive");
    fs.mkdirSync(dir, { recursive: true });
    const base = path.basename(file, ".jsonl");
    fs.renameSync(file, path.join(dir, `${base}.${Date.now()}.jsonl`));
  } catch {
    /* 尚无 events 文件 / 轮转失败：不阻断追加（继续写当前文件即可） */
  }
}

function appendSessionEvents(sessionId: string, rows: unknown[]): void {
  if (!rows.length) return;
  rotateEventsIfNeeded(sessionId);
  const ts = Date.now();
  fs.appendFileSync(
    eventFile(sessionId),
    rows.map((e) => JSON.stringify({ ts, ...(e as Record<string, unknown>) })).join("\n") + "\n",
    "utf8",
  );
  touchIndex(sessionId, rows.length);
}

type SessionIndexEntry = {
  id: string; title: string; updated_at: number; event_count: number; last_cursor: number;
};
type SessionIndex = { sessions: SessionIndexEntry[] };
function loadIndex(): SessionIndex {
  try {
    const v = JSON.parse(fs.readFileSync(indexFile(), "utf8")) as SessionIndex;
    if (v && Array.isArray(v.sessions)) return v;
  } catch { /* 尚无索引：正常路径 */ }
  return { sessions: [] };
}
function saveIndex(idx: SessionIndex): void {
  // tmp+rename 原子写（与 persist 同款纪律）；索引是派生数据，损坏可重建。
  const file = indexFile();
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(idx), "utf8");
  fs.renameSync(tmp, file);
}
function touchIndex(sessionId: string, delta = 1): void {
  try {
    const idx = loadIndex();
    let it = idx.sessions.find((s) => s.id === sessionId);
    if (!it) { it = { id: sessionId, title: "", updated_at: 0, event_count: 0, last_cursor: 0 }; idx.sessions.unshift(it); }
    it.updated_at = Date.now();
    it.event_count += delta;
    it.last_cursor = it.event_count;
    // TTL/空间卫生：只保留最近 200 个活跃会话的元数据（文件系统仍是真相源，
    // 老会话再次 append 时自动重建条目——filesystem-first 修 stale 行）。
    idx.sessions.sort((a, b) => b.updated_at - a.updated_at);
    idx.sessions = idx.sessions.slice(0, 200);
    saveIndex(idx);
  } catch (e) {
    console.error(`[memory] session.index 更新失败（不影响主链）: ${e}`);
  }
}
function pruneSessionCache(now: number): void {
  // M6：sessions Map 永不逐出会让长驻进程无界增长。30 分钟未访问的会话从内存
  // 逐出，磁盘视图与 sidecar 不动（下次 get 由 loadIfAbsent 冷加载）。
  const TTL_MS = 30 * 60 * 1000;
  for (const [id, last] of sessionTouched) {
    if (now - last > TTL_MS) { sessions.delete(id); sessionTouched.delete(id); }
  }
}
const sessionTouched = new Map<string, number>();

function recall(sessionId: string, query: string, limit: number): unknown[] {
  // 摘要级召回：不返回全文、不返回附件 base64、不返回密钥型字段。
  const q = String(query || "").toLowerCase().trim();
  const max = Math.min(Math.max(1, Math.floor(limit || 5)), 5);
  const out: unknown[] = [];
  let text = "";
  try { text = fs.readFileSync(eventFile(sessionId), "utf8"); } catch { return out; }
  const lines = text.split("\n").filter(Boolean).slice(-2000); // 只扫最近 2000 行
  for (let i = lines.length - 1; i >= 0 && out.length < max; i--) {
    let e: Record<string, unknown>;
    try { e = JSON.parse(lines[i]) as Record<string, unknown>; } catch { continue; }
    const kind = String(e.kind ?? "");
    const preview = String(e.preview ?? e.summary ?? e.text ?? "").slice(0, 200);
    if (q && !`${kind} ${preview}`.toLowerCase().includes(q)) continue;
    out.push({ kind, ts: e.ts ?? 0, session_id: sessionId, cursor: i + 1, preview });
  }
  return out;
}

export const memoryPlugin: Plugin = {
  manifest(): PluginManifest {
    return { id: "memory", version: "0.1.0", api_version: "0.1" };
  },
  init(_config: unknown): void {
    fs.mkdirSync(sessionsDir(), { recursive: true });
    fs.mkdirSync(tracesDir(), { recursive: true });
    fs.mkdirSync(eventsDir(), { recursive: true });  // Q 轮：append-only sidecar 目录
    if (!fs.existsSync(indexFile())) saveIndex({ sessions: [] }); // init/destroy 成对：派生索引有初态
  },
  onEvent(envelope: { target: unknown; payload: unknown }): unknown {
    const payload = (envelope.payload ?? {}) as Record<string, unknown>;
    const op = payload.op as string | undefined;
    const sessionId = payload.session_id as string | undefined;
    if (!sessionId) return err("session_id is required");
    switch (op) {
      case "append": {
        const incoming = (payload.messages ?? []) as Msg[];
        const msgs = loadIfAbsent(sessionId);
        msgs.push(...incoming);
        persist(sessionId, msgs);
        // Q 轮：原文同步追加进 sidecar（工作集视图仍是 sessions/<safe>.json）。
        appendSessionEvents(sessionId, incoming.map((m) => ({
          kind: "message", role: m.role, preview: (m.content ?? "").slice(0, 200),
        })));
        return { ok: true, count: msgs.length };
      }
      case "get": {
        sessionTouched.set(sessionId, Date.now());
        pruneSessionCache(Date.now());
        const msgs = loadIfAbsent(sessionId);
        const limit = payload.limit as number | undefined;
        return { ok: true, messages: limit ? msgs.slice(-limit) : msgs };
      }
      case "clear": {
        sessions.set(sessionId, []);
        persist(sessionId, []);
        return { ok: true };
      }
      case "fork": {
        // 会话分叉（Orca Fork from this response）：把源会话的工作集消息与 trace 事件
        // 按可选 max_user_turns 截到第 N 个用户轮次边界，写入**新** session_id，不碰源会话。
        const src = String(payload.from_session_id ?? "").trim();
        if (!src) return err("from_session_id is required");
        const maxTurns = typeof payload.max_user_turns === "number" && payload.max_user_turns > 0
          ? Math.floor(payload.max_user_turns) : undefined;
        let msgs = loadIfAbsent(src).slice();
        if (maxTurns !== undefined) {
          let count = 0;
          let cut = msgs.length;
          for (let i = 0; i < msgs.length; i++) {
            if (msgs[i].role === "user") {
              count++;
              if (count > maxTurns) { cut = i; break; }
            }
          }
          msgs = msgs.slice(0, cut);
          // 保证以完整 user/assistant 边界收尾（去掉无应答的尾部 tool 及其携带 tool_calls 的 assistant）
          while (msgs.length) {
            const last = msgs[msgs.length - 1];
            const hasTc = Array.isArray(last.tool_calls) && last.tool_calls.length > 0;
            if (last.role === "tool" || hasTc) msgs.pop(); else break;
          }
        }
        sessions.set(sessionId, msgs);
        persist(sessionId, msgs);
        // trace 复制：按第 (maxTurns+1) 个 user 事件之前的完整行截断，避免半截回合重放进新会话。
        try {
          const srcTrace = traceFile(src);
          const text = fs.readFileSync(srcTrace, "utf8");
          let kept = text.split("\n").filter(Boolean);
          if (maxTurns !== undefined) {
            let u = 0;
            for (let i = 0; i < kept.length; i++) {
              try {
                const e = JSON.parse(kept[i]) as Record<string, unknown>;
                if (e.type === "user") { u++; if (u > maxTurns) { kept = kept.slice(0, i); break; } }
              } catch { /* 跳过坏行 */ }
            }
          }
          if (kept.length > 0) {
            fs.mkdirSync(tracesDir(), { recursive: true });
            const dst = traceFile(sessionId);
            const tmp = `${dst}.tmp-${process.pid}`;
            fs.writeFileSync(tmp, kept.join("\n") + "\n", "utf8");
            fs.renameSync(tmp, dst);
            traceIdx.delete(dst);
          }
        } catch { /* 源 trace 不存在时仅分叉工作集 */ }
        {
          const idx = loadIndex();
          const srcTitle = idx.sessions.find((s) => s.id === src)?.title ?? "";
          const title = String(payload.title ?? "").trim() || srcTitle;
          let it = idx.sessions.find((s) => s.id === sessionId);
          if (!it) { it = { id: sessionId, title, updated_at: Date.now(), event_count: 0, last_cursor: 0 }; idx.sessions.unshift(it); }
          it.title = title;
          it.updated_at = Date.now();
          try {
            const total = traceOffsets(traceFile(sessionId)).length;
            it.event_count = total; it.last_cursor = total;
          } catch { it.event_count = msgs.length; it.last_cursor = msgs.length; }
          idx.sessions.sort((a, b) => b.updated_at - a.updated_at);
          saveIndex(idx);
        }
        return { ok: true, count: msgs.length, session_id: sessionId };
      }
      case "rename": {
        // 仅改索引标题（不写 trace，不触发前端重放），供自定义话题名回显到 /api/sessions。
        const title = String(payload.title ?? "").slice(0, 120);
        const idx = loadIndex();
        let it = idx.sessions.find((s) => s.id === sessionId);
        if (!it) {
          it = { id: sessionId, title, updated_at: Date.now(), event_count: 0, last_cursor: 0 };
          idx.sessions.unshift(it);
        }
        it.title = title;
        saveIndex(idx);
        return { ok: true, title };
      }
      case "archive": {
        // 非破坏性归档：工作集/trace/sidecar 全部移入 dataDir/archive/<safe>-<ts>/，可随时人工找回。
        const safe = sessionId.replace(/[^A-Za-z0-9._-]/g, "_");
        const dir = path.join(dataDir(), "archive", `${safe}-${Date.now()}`);
        let moved = 0;
        for (const f of [sessionFile(sessionId), traceFile(sessionId), eventFile(sessionId)]) {
          try {
            if (fs.existsSync(f)) {
              fs.mkdirSync(dir, { recursive: true });
              fs.renameSync(f, path.join(dir, path.basename(f)));
              moved++;
            }
          } catch (e) {
            console.error(`[memory] 归档文件失败 ${f}: ${e}`);
          }
        }
        sessions.delete(sessionId);
        sessionTouched.delete(sessionId);
        traceIdx.delete(traceFile(sessionId));
        const idx = loadIndex();
        idx.sessions = idx.sessions.filter((s) => s.id !== sessionId);
        saveIndex(idx);
        return { ok: true, archived_to: moved > 0 ? dir : null, moved };
      }
      case "summarize": {
        // 上下文压缩（Phase 2-2）：摘要 + 最近 keep_last 条。防撕裂：切片后丢弃
        // 开头的孤儿 tool 消息（其 assistant(tool_calls) 载体已被裁掉）。
        const summary = (payload.summary as string | undefined)?.trim();
        if (!summary) return err("summary is required");
        const raw = payload.keep_last as number | undefined;
        const keepLast = raw === undefined || raw < 0 ? 10 : Math.floor(raw);
        const msgs = loadIfAbsent(sessionId);
        // M3：system 保留必须统一且规范化（与 agent-loop 同规则）。
        // - 不假定 system 在 msgs[0]：持久化历史里的 system 可能位于任意位置；
        // - 全历史最多保留**一个** system，取最后一条（最接近当前动态 system 的那份），
        //   绝不保留多个（多 system 会与动态 system 冲突、污染上下文）；
        // - 放在压缩标记之前：标记是 user 角色，system 必须最前；
        // - 空内容 system 视为无 system（与 agent-loop 的规范化判定一致）。
        let sys: Msg | undefined;
        for (let i = msgs.length - 1; i >= 0; i--) {
          if (msgs[i].role === "system" && typeof msgs[i].content === "string" && (msgs[i].content as string).trim().length > 0) {
            sys = msgs[i];
            break;
          }
        }
        // 受保护的头：system 不算「最近」条目——从池中剔除**所有** system，只保留上面选定的
        // 唯一 sys 前置，确保结果里绝不出第二个 system（多 system 会与动态 system 冲突）。
        const pool = msgs.filter((m) => m.role !== "system");
        let kept = keepLast > 0 ? pool.slice(-keepLast) : [];
        while (kept.length > 0 && kept[0].role === "tool") {
          kept = kept.slice(1);
        }
        const marker: Msg = {
          role: "user",
          content:
            `[Context compaction] 之前的会话历史已压缩为以下摘要：\n${summary}\n` +
            `请基于该摘要与后续消息继续任务，不要声称记得被压缩的原文。旧史原文仍保存在 memory 持久层，若需细节请用工具重新读取相关文件。`,
        };
        const compacted: Msg[] = sys ? [sys, marker, ...kept] : [marker, ...kept];
        sessions.set(sessionId, compacted);
        persist(sessionId, compacted);
        // Q 轮：压缩不再等于删除原文——先追加一条 typed compaction 事件
        // （摘要 + first_kept + tokens_before），工作集视图仍按旧语义替换，
        // 后续可从 sidecar 重放/审计/分支，M1/M4/M10 的「破坏性覆写」消解。
        const gate = typeof payload.gate === "string" ? payload.gate : "";
        const compactEvent: Record<string, unknown> = {
          kind: "compaction", summary, first_kept: msgs.length - kept.length,
          tokens_before: JSON.stringify(msgs).length, kept: kept.length,
          tokens_after: JSON.stringify(compacted).length,
        };
        if (gate) compactEvent.gate = gate;
        appendSessionEvents(sessionId, [compactEvent]);
        return { ok: true, count: compacted.length };
      }
      case "rollback": {
        // R2 回滚（物理截断语义）：按「第 upto_user_index 条 user 消息」（0 基）截断。
        // 原子性：消息侧与 trace 侧切点先全部算好，任一越界即整体失败、不落任何一盘。
        const raw = payload.upto_user_index as unknown;
        if (typeof raw !== "number" || !Number.isInteger(raw) || raw < 0) {
          return err("upto_user_index 必须是非负整数");
        }
        const upto = raw as number;
        // 真实用户轮次判定：压缩标记是 user 角色的合成消息，不计入轮次
        // （与 agent-loop compaction_marker / 本插件 summarize 的固定前缀对齐）。
        const isRealUser = (m: Msg) =>
          m.role === "user" && !(m.content ?? "").startsWith("[Context compaction]");
        // trace 切点先行（UI 真相源）：气泡由 trace 重放渲染，前端下发的 upto 就是
        // trace user 事件序号。memory 侧经压缩只留「标记 + 最近 K 条」，两侧 user 数
        // 天然不对齐、不能互为校验 → 尾部对齐（压缩只裁头部）：memory 的 N 条真实
        // user 恰对应 trace 末尾 N 条 user 事件，local = upto - (trace侧user总数 - N)。
        const file = traceFile(sessionId);
        let text = "";
        try {
          text = fs.readFileSync(file, "utf8");
        } catch {
          /* 尚无 trace 文件：仅回滚消息 */
        }
        // 全量扫描：user 事件行偏移 + 其事件序号（截断长度与 removed_events 都要用）
        const userMarks: Array<{ off: number; evIdx: number }> = [];
        let totalEvents = 0;
        let offset = 0;
        for (const line of text.split("\n")) {
          const lineBytes = Buffer.byteLength(line + "\n", "utf8");
          const t = line.trim();
          if (t) {
            try {
              if ((JSON.parse(t) as { type?: string }).type === "user") {
                userMarks.push({ off: offset, evIdx: totalEvents });
              }
            } catch {
              /* 半行写入容忍：跳过损坏行 */
            }
            totalEvents++;
          }
          offset += lineBytes;
        }
        if (text && upto >= userMarks.length) {
          return err(`回滚位置超出会话历史（共 ${userMarks.length} 条 user 消息）`);
        }
        const msgs = loadIfAbsent(sessionId);
        const realIdx: number[] = [];
        for (let i = 0; i < msgs.length; i++) {
          if (isRealUser(msgs[i])) realIdx.push(i);
        }
        let kept: Msg[];
        if (text) {
          // 尾部对齐定消息切点。local >= 0：该轮还在（未压缩保留区）→ 截到它之前，
          // 标记摘要描述的是切点之前的已压缩历史，与本次回滚不重叠，保留。
          // local < 0：该轮已被压缩进标记（回滚点落在摘要区内）→ 摘要描述的历史与
          // 回滚区间重叠，标记与全部消息一起清空——保留即上下文残留。
          const local = upto - (userMarks.length - realIdx.length);
          kept = local >= 0 ? msgs.slice(0, realIdx[local]) : [];
        } else {
          // 无 trace 文件的纯 memory 会话：按 memory 侧轮次定位，越界即失败；
          // 该轮是否落在摘要区无法判定，压缩标记随截断一并丢弃（防上下文残留）。
          if (upto >= realIdx.length) {
            return err(`回滚位置超出会话历史（共 ${realIdx.length} 条 user 消息）`);
          }
          kept = msgs.slice(0, realIdx[upto]);
          while (kept.length > 0 && (kept[0].content ?? "").startsWith("[Context compaction]")) {
            kept = kept.slice(1);
          }
        }
        sessions.set(sessionId, kept);
        persist(sessionId, kept);
        if (text) {
          fs.truncateSync(file, userMarks[upto].off);
        }
        // Q 轮：物理回滚在工作集/trace 视图保持原语义；sidecar 追加一条 typed
        // rollback 事件，保留「曾经发生过什么」的审计轨迹（原文不复活到工作集）。
        appendSessionEvents(sessionId, [{
          kind: "rollback", upto_user_index: upto,
          removed_messages: msgs.length - kept.length,
          removed_events: text ? totalEvents - userMarks[upto].evIdx : 0,
        }]);
        return {
          ok: true,
          removed_messages: msgs.length - kept.length,
          removed_events: text ? totalEvents - userMarks[upto].evIdx : 0,
        };
      }
      default: {
        // 事件日志（Phase 3-1）：trace.* 不需要会话消息状态，仅要求 session_id（上方已校验）
        if (op === "trace.append") {
          let events = (payload.events ?? []) as unknown[];
          if (!Array.isArray(events) || events.length === 0) return err("events must be a non-empty array");
          // ① 回执 outbox 幂等：带 dedupe_key 的事件只落一次（崩溃窗口重发不产生第二条气泡）。
          // 仅对带 key 的批量扫一遍已有 trace（回执频率低）；普通事件不付这个代价。
          const hasKey = events.some((e) => {
            const k = e && (e as Record<string, unknown>).dedupe_key;
            return typeof k === "string" && k.length > 0;
          });
          if (hasKey) {
            const tf = traceFile(sessionId);
            const seen = new Set<string>();
            try {
              const text = fs.readFileSync(tf, "utf8");
              for (const line of text.split("\n")) {
                if (!line.includes("dedupe_key")) continue;
                try {
                  const v = JSON.parse(line) as Record<string, unknown>;
                  if (typeof v.dedupe_key === "string" && v.dedupe_key) seen.add(v.dedupe_key);
                } catch {
                  /* 半行写入容忍 */
                }
              }
            } catch {
              /* 尚无 trace 文件 */
            }
            events = events.filter((e) => {
              const k = e && (e as Record<string, unknown>).dedupe_key;
              if (typeof k === "string" && k) {
                if (seen.has(k)) return false;
                seen.add(k);
              }
              return true;
            });
            if (events.length === 0) return { ok: true, count: 0, deduped: true };
          }
          fs.appendFileSync(traceFile(sessionId), events.map((e) => JSON.stringify(e)).join("\n") + "\n", "utf8");
          // Q 轮：UI 真相源事件同步进 sidecar（白名单投影，不复制全文/附件 b64）。
          appendSessionEvents(sessionId, events.map((e) => {
            const ev = (e ?? {}) as Record<string, unknown>;
            return {
              kind: "trace", type: ev.type ?? "",
              preview: typeof ev.text === "string" ? ev.text.slice(0, 200)
                : typeof ev.message === "string" ? ev.message.slice(0, 200)
                : typeof ev.answer === "string" ? ev.answer.slice(0, 200) : "",
            };
          }));
          return { ok: true, count: events.length };
        }
        // Q 轮：摘要级召回（不返回全文 / 附件 / 密钥字段），硬上限 5 条。
        if (op === "memory.recall") {
          const query = payload.query as string | undefined;
          const limit = typeof payload.limit === "number" ? payload.limit : 5;
          return { ok: true, items: recall(sessionId, String(query ?? ""), limit) };
        }
        // Q 轮：会话索引（filesystem-first 的派生元数据，供列表/预取）。
        if (op === "session.index") {
          return { ok: true, ...loadIndex() };
        }
        if (op === "trace.read") {
          // P4：按索引偏移直读（traceOffsets 内部 size+mtime 命中缓存 / 未命中重建一次）。
          // after=N 返回第 N 条之后的事件（UI 增量拉取）——语义与全量扫描版完全一致。
          const file = traceFile(sessionId);
          let offsets: number[] = [];
          let total = 0;
          try {
            offsets = traceOffsets(file);
            total = offsets.length;
          } catch {
            /* 尚无日志 → 空事件 */
          }
          const after = typeof payload.after === "number" && payload.after >= 0 ? Math.floor(payload.after) : 0;
          // 分页：一次响应必须远低于 kernel gRPC 解码上限（4MB）。整份大 trace（如 5MB
          // 会话日志）一次性返回会触发 K700「decoded message length too large」——网关
          // 每次轮询都报错，前端把错误帧当断线反复重连、feed 反复清空（页面持续闪烁）。
          // 按「条数 + 字节」双预算切片，next 为已消费游标，网关多批拉取即可追平。
          // 单条超大事件（极端情况）仍单独放行，避免游标不前进造成死循环。
          const MAX_EVENTS = 800;
          const MAX_BYTES = 1_000_000;
          const events: unknown[] = [];
          let bytes = 0;
          let cursor = after;
          if (cursor < total && events.length < MAX_EVENTS) {
            // 提速：整页只开一次 fd（旧实现每条事件 open/read/close 一次）。
            const fd = fs.openSync(file, "r");
            try {
              const fileSize = fs.fstatSync(fd).size;
              while (cursor < total && events.length < MAX_EVENTS) {
                // X3：传入下一条事件的起始偏移，readEventLine 据此只读本行字节
                // （末条无后继 → 传 undefined，退回文件尾/1MB 上限）。
                const ev = readEventLine(fd, fileSize, offsets[cursor], offsets[cursor + 1]);
                if (ev === null) {
                  cursor++;
                  continue;
                }
                const size = Buffer.byteLength(JSON.stringify(ev), "utf8") + 1;
                if (events.length > 0 && bytes + size > MAX_BYTES) break;
                events.push(ev);
                bytes += size;
                cursor++;
              }
            } finally {
              fs.closeSync(fd);
            }
          }
          return { ok: true, events, next: cursor };
        }
        // M1：trace.meta —— 完整 trace 的**有效事件总数**与**真实末尾绝对游标**。
        //
        // 为什么单列一个 op 而不是改 trace.read.next：trace.read.next 是「本页消费位置」
        // （前端增量拉取已消费到第几条），分页受 800 条/约 1MB 双预算约束（见上方
        // trace.read）；把 next 改成总末尾会破坏增量重放与网关追赶（gateway.rs 依赖
        // next 前进来分批追平）。故真实末尾只能由独立 op 提供：这里直接取
        // traceOffsets(file).length —— 即完整有效事件数（跳过损坏行）。
        //
        // 缺 trace 文件时返回空状态（ok:true + total/end_cursor=0 + exists:false），
        // **不是失败**：agent-loop 借此把「尚无事件」与「读取失败」区分开，失败才回退
        // 保守游标（0 / start_cursor / turn 原 end_cursor）。
        if (op === "trace.meta") {
          const file = traceFile(sessionId);
          let exists = false;
          let size = 0;
          let mtimeMs = 0;
          let total = 0;
          try {
            const st = fs.statSync(file);
            exists = true;
            size = st.size;
            mtimeMs = st.mtimeMs;
          } catch {
            /* 尚无 trace 文件：空状态 */
          }
          if (exists) {
            try {
              total = traceOffsets(file).length;
            } catch {
              total = 0;
            }
          }
          return {
            ok: true,
            exists,
            size,
            mtime_ms: mtimeMs,
            total_events: total,
            end_cursor: total,
          };
        }
        // M2：session.skills —— 会话级已加载技能集合。
        //
        // 技能集随增量索引（traceIndex）维护：仍覆盖**完整** trace（不是只看第一页；
        // 过去 agent-loop 用 trace.read(after=0) 只读第一页，长 trace 里第 800 条之后
        // 的 skill_loaded 会被漏掉），但不再每次调用都逐行 open/read 整份 trace——
        // 那在 144MB 的 main.jsonl 上实测约 1s/轮且随文件线性增长。现在与 trace.read /
        // trace.meta 共享同一份增量索引，稳态只扫新增尾部（O(新增字节)）。
        // 返回去重、保持首次出现顺序的技能名（type==="skill_loaded" 且 skill 为非空字符串）。
        if (op === "session.skills") {
          const file = traceFile(sessionId);
          let skills: string[] = [];
          let total = 0;
          try {
            const idx = traceIndex(file);
            total = idx.offsets.length;
            skills = idx.skills.slice();
          } catch {
            /* 尚无 trace 文件 → 空集合 */
          }
          return { ok: true, skills, total_events: total };
        }
        return err(`unknown op: ${String(op)}`);
      }
    }
  },
  destroy(): void {
    // Q 轮：无后台 writer/句柄可关（同步 fs 每次写已落盘）；显式清空内存缓存与
    // 访问时间戳，保持 init/destroy 的时空闭环，sidecar / index 作为磁盘真相源保留。
    sessions.clear();
    sessionTouched.clear();
    traceIdx.clear();
  },
};

serve(memoryPlugin);
