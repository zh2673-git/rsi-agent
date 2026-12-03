"""cli_adapter —— 登录式媒体来源（可灵 / 即梦）的命令行适配层。

为什么要有这一层（改前必读）：
可灵与即梦都**没有**「拿 API key 直连 /v1/images/generations」这种公开 HTTP 协议——
它们的官方入口是各自的 CLI（`kling` / `jimeng`），登录态由 CLI 自己存在本机
（`~/.kling/.credentials`、`~/.jimeng/token-pool.json`）。所以这两家不是「再填一个
base_url」，而是「换一条执行通道」：media 预设里 `proto=cli-kling / cli-jimeng`，
生成请求由本模块翻成子进程调用，产物仍按同一套 save_media 落盘，上游工具契约不变。

这层要解决的三件事：
1. **找得到 CLI**（可能装在全局、也可能只在某次 npm --prefix 里）→ resolve_bin 的搜索顺序；
2. **知道登录了没有、能用哪些模型** → status() / models()，命令行 → 人话；
3. **提交与查询的形态差异**（可灵 generationId + works[]，即梦 task_id + 数字状态码）
   → submit_* / poll，字段宽容解析，绝不因为对方多/少一个字段就崩。

刻意不做的事：不在本模块里执行登录。`kling login` 是浏览器 OAuth（阻塞到人点完，
宿主代跑会挂到工具超时），`jimeng token add` 需要用户自己从浏览器取 sessionid。
登录命令只以文本形式交给用户（media_gen op=login / 面板的「登录」行），
本模块只负责「登录之后」的一切。
"""

import json
import os
import re
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _common import MediaToolError, workspace_root  # noqa: E402

# 子进程默认超时：who_am_i / token pool 这类探测都是秒级，给足但不无限等
_PROBE_TIMEOUT = 60.0
# 图片生成：可灵/即梦出图一般 20-90s，给 240s（image_gen 工具自身超时 300s）
_IMAGE_BUDGET = 240.0
_POLL_INTERVAL = 3.0

_URL_RE = re.compile(r"https?://[^\s\"'<>\\]+")


# ── 找 CLI ────────────────────────────────────────────────────────────────
def _candidates(cli: str) -> list:
    """按「用户显式指定 → PATH → 本工作区安装副本 → npm 全局」的顺序找可执行文件。"""
    names = [cli + ".cmd", cli + ".exe", cli] if os.name == "nt" else [cli]
    out = []
    env_bin = (os.environ.get("MEDIA_CLI_" + cli.upper()) or "").strip()
    if env_bin:
        out.append(env_bin)
    cli_dir = (os.environ.get("MEDIA_CLI_DIR") or "").strip()
    if cli_dir:
        out += [os.path.join(cli_dir, n) for n in names]
    for n in names:
        hit = shutil.which(n)
        if hit:
            out.append(hit)
    # 本工作区的一份安装副本（.scratch/klip 是探测期装的，不污染全局）
    local = os.path.join(workspace_root(), ".scratch", "klip", "node_modules", ".bin")
    out += [os.path.join(local, n) for n in names]
    appdata = (os.environ.get("APPDATA") or "").strip()
    if appdata:
        out += [os.path.join(appdata, "npm", n) for n in names]
    return out


def resolve_bin(cli: str) -> str:
    """返回可执行路径；找不到返回空串（由调用方给出「怎么装」的人话）。"""
    for p in _candidates(cli):
        if p and os.path.isfile(p):
            return p
    return ""


def run(cli: str, args: list, timeout: float = _PROBE_TIMEOUT) -> tuple:
    """跑一次 CLI：返回 (rc, stdout, stderr)。

    stdin 一律 devnull：两个 CLI 都可能在某些子命令上等输入，接了管道会把工具挂到超时；
    超时本身当失败返回（不抛），让上层决定怎么说人话。
    """
    exe = resolve_bin(cli)
    if not exe:
        raise MediaToolError(
            f"没找到 `{cli}` 命令。登录式来源要先装它的官方 CLI："
            f"{'npm i -g @klingai/cli-cn' if cli == 'kling' else 'npm i -g jimeng-cli'}",
            code="CLI_NOT_INSTALLED",
        )
    try:
        r = subprocess.run([exe, *[str(a) for a in args]],
                           stdin=subprocess.DEVNULL, capture_output=True,
                           timeout=timeout, encoding="utf-8", errors="replace")
    except subprocess.TimeoutExpired:
        return 124, "", f"命令超时（>{timeout:g}s）：{cli} {' '.join(map(str, args))}"
    except OSError as exc:
        return 127, "", f"启动失败：{type(exc).__name__}: {exc}"
    return r.returncode, r.stdout or "", r.stderr or ""


def _json_of(text: str):
    """从 CLI 输出里捞 JSON：整段是 JSON 就直解，否则取第一个 { 到最后一个 }。"""
    s = (text or "").strip()
    if not s:
        return None
    try:
        return json.loads(s)
    except ValueError:
        pass
    i, j = s.find("{"), s.rfind("}")
    if 0 <= i < j:
        try:
            return json.loads(s[i:j + 1])
        except ValueError:
            return None
    i, j = s.find("["), s.rfind("]")
    if 0 <= i < j:
        try:
            return json.loads(s[i:j + 1])
        except ValueError:
            return None
    return None


def _first_line(text: str, limit: int = 240) -> str:
    for line in (text or "").splitlines():
        line = line.strip()
        if line:
            return line[:limit]
    return ""


def _deep_values(obj, key_set: set, depth: int = 0):
    """在任意嵌套层级里按 key 名取值（列表/字典都穿）。"""
    if depth > 6:
        return
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k in key_set and isinstance(v, (str, int)) and str(v).strip():
                yield str(v).strip()
            yield from _deep_values(v, key_set, depth + 1)
    elif isinstance(obj, list):
        for it in obj:
            yield from _deep_values(it, key_set, depth + 1)


def _deep_urls(obj, depth: int = 0) -> list:
    """收集任意层级的 http(s) 字符串（产物 URL 常埋在 data.task.item_list[].image.* 里）。"""
    out = []
    if depth > 7:
        return out
    if isinstance(obj, str):
        if obj.startswith(("http://", "https://")):
            out.append(obj)
        else:
            out += _URL_RE.findall(obj)
    elif isinstance(obj, dict):
        for v in obj.values():
            out += _deep_urls(v, depth + 1)
    elif isinstance(obj, list):
        for it in obj:
            out += _deep_urls(it, depth + 1)
    return out


_IMG_EXT = re.compile(r"\.(png|jpe?g|webp|gif)(\?|$)", re.I)
_VID_EXT = re.compile(r"\.(mp4|webm|mov)(\?|$)", re.I)


def _pick_url(urls: list, kind: str) -> str:
    """按扩展名挑产物 URL；挑不到就退回第一个 URL。"""
    pat = _VID_EXT if kind == "video" else _IMG_EXT
    for u in urls:
        if pat.search(u):
            return u
    return urls[0] if urls else ""


# ── 登录态 / 模型清单 ─────────────────────────────────────────────────────
def status(cli: str) -> dict:
    """登录态探测：返回 {installed, logged_in, message, raw}。"""
    exe = resolve_bin(cli)
    if not exe:
        install = "npm i -g @klingai/cli-cn" if cli == "kling" else "npm i -g jimeng-cli"
        return {"installed": False, "logged_in": False,
                "message": f"未安装 {cli}（装一次即可）：{install}", "raw": None}
    if cli == "kling":
        rc, out, err = run("kling", ["who_am_i", "--quiet"])
        body = _json_of(out)
        if rc == 0 and body is not None:
            return {"installed": True, "logged_in": True,
                    "message": "已登录可灵（可用模型以本机 CLI 返回为准）", "raw": body}
        return {"installed": True, "logged_in": False,
                "message": _first_line(err) or _first_line(out) or "未登录（先跑 kling login）",
                "raw": body}
    # jimeng：token pool 的 summary 才是真相（rc 恒 0，不能用退出码判）
    rc, out, err = run("jimeng", ["token", "pool", "--json"])
    body = _json_of(out)
    summary = ((body or {}).get("data") or {}).get("summary") or {}
    total = int(summary.get("total") or 0)
    live = int(summary.get("liveCount") or summary.get("enabledCount") or 0)
    if total > 0:
        return {"installed": True, "logged_in": True,
                "message": f"已登录即梦（token 池 {live}/{total} 可用）", "raw": body}
    return {"installed": True, "logged_in": False,
            "message": "token 池为空——到 jimeng.jianying.com 登录后复制 sessionid："
                       "`jimeng token add --token <sessionid> --region cn`", "raw": body}


_KIND_WORDS = {
    "image": ("image", "图片", "图像", "img", "text2image", "text_to_image"),
    "video": ("video", "视频", "vid", "text2video", "text_to_video"),
}


def _guess_kind(entry: dict) -> str:
    """从模型条目里猜「这是生图还是生视频」；猜不出返回空串（两栏都列）。"""
    blob = " ".join(str(v) for v in entry.values() if isinstance(v, (str, list))).lower()
    for kind, words in _KIND_WORDS.items():
        if any(w in blob for w in words):
            return kind
    return ""


# 可灵的 availableModels 是以 **工具名** 为键的对象（不是模型列表），
# 工具名 → kind 是唯一可靠的分类依据，逐个写死比猜字符串稳。
_KLING_TOOL_KIND = {
    "text_to_image": "image",
    "image_to_image": "image",
    "text_to_video": "video",
    "image_to_video": "video",
    "omni_ref_video": "video",
    "motion_control": "video",
}


def _kling_models_payload(envelope) -> dict:
    """把 who_am_i 的 `{ok,status,body}` 信封拆到 body（`availableModels` 在 body 里）。

    `emitResult` 打印的是 `{ok,status,body}` 三段，不是裸 body；
    早期版本直接读顶层，于是「登录成功却一个模型都没有」。
    """
    if not isinstance(envelope, dict):
        return {}
    inner = envelope.get("body")
    return inner if isinstance(inner, dict) else envelope


def _kling_tool_models(body: dict) -> list:
    """展开 `availableModels{tool: [...]|{models:[...]}}` → [{id,name,kind,note}]。

    每个工具键下的值可能是数组、也可能是 `{models:[...]}`（`modelsForTool` 两种都能吃）；
    条目里模型名的字段是 **`model`**（`normalizeModel`/`selectModel` 都读它），
    不是 `id` / `name`——按 name 优先会拿到显示别名当模型名，提交时服务端不认。
    """
    pool = {}
    for k in ("availableModels", "available_models"):
        v = body.get(k) if isinstance(body, dict) else None
        if isinstance(v, dict):
            pool = v
            break
    if not pool:
        return []

    items, seen = [], set()
    for tool, val in pool.items():
        cont = val.get("models") if isinstance(val, dict) else val
        for it in cont if isinstance(cont, list) else []:
            if isinstance(it, str):
                mid, name, note = it.strip(), "", ""
            elif isinstance(it, dict):
                mid = str(it.get("model") or it.get("id") or it.get("name") or "").strip()
                name = str(it.get("alias") or it.get("display_name") or "").strip()
                note = str(it.get("description") or "")[:120]
            else:
                continue
            if not mid or mid in seen:
                continue
            seen.add(mid)
            items.append({"id": mid, "name": name or mid,
                          "kind": _KLING_TOOL_KIND.get(tool) or _guess_kind(it if isinstance(it, dict) else {}),
                          "note": note})
    return items


def models(cli: str, kind: str = "") -> dict:
    """拉模型清单：{ok, logged_in, items:[{id,name,kind,note}], message}。"""
    st = status(cli)
    if not st["installed"]:
        return {"ok": False, "logged_in": False, "items": [], "message": st["message"]}
    if not st["logged_in"]:
        return {"ok": False, "logged_in": False, "items": [], "message": st["message"]}

    items = []
    if cli == "kling":
        # who_am_i 输出的是 `{ok,status,body}` 信封，先拆 body 再展开工具名键
        items = _kling_tool_models(_kling_models_payload(st.get("raw") or {}))
        if not items:
            return {"ok": False, "logged_in": True, "items": [],
                    "message": "登录态有效，但 who_am_i 的 body 里没有 availableModels"
                               "（可灵可能还没给这个账号开通模型）"}
    else:
        rc, out, err = run("jimeng", ["models", "list", "--json"])
        body = _json_of(out)
        # 两层 data：printCommandJson 的 `data` 里再放 `{object:"list", data:[...]}`，
        # 模型数组在 body.data.data；旧代码停在 body.data 于是必然空
        layer = (body or {}).get("data")
        pool = layer.get("data") if isinstance(layer, dict) else layer
        if isinstance(pool, dict):
            pool = pool.get("models") or pool.get("items")
        for it in pool if isinstance(pool, list) else []:
            if isinstance(it, str):
                items.append({"id": it, "name": it, "kind": "", "note": ""})
            elif isinstance(it, dict):
                mid = str(it.get("id") or it.get("name") or "").strip()
                if not mid:
                    continue
                # kind 由 CLI 自己声明（model_type），不靠扫字符串猜
                kind_of = str(it.get("model_type") or "").lower()
                if kind_of not in ("image", "video"):
                    kind_of = _guess_kind(it)
                items.append({"id": mid, "name": str(it.get("model_name") or mid),
                              "kind": kind_of,
                              "note": str(it.get("description") or "")[:120]})
        if not items:
            return {"ok": False, "logged_in": True, "items": [],
                    "message": _first_line(err) or _first_line(out) or "模型清单为空"}

    if kind:
        keep = [m for m in items if not m["kind"] or m["kind"] == kind]
        if keep:
            items = keep
    return {"ok": bool(items), "logged_in": True, "items": items,
            "message": f"{cli} 返回 {len(items)} 个模型" if items else "登录态有效但没解析出模型清单"}


def best_model(cli: str, kind: str) -> str:
    """当前账号下能用的第一个同类模型（模型名由服务端声明，不能写死）。"""
    got = models(cli, kind)
    if got["ok"] and got["items"]:
        return got["items"][0]["id"]
    raise MediaToolError(
        f"{cli} 没有可用的{'图片' if kind == 'image' else '视频'}模型：{got['message']}",
        code="CLI_NO_MODEL",
    )


# ── 提交 ──────────────────────────────────────────────────────────────────
def submit_image(prompt: str, model: str = "", extra: dict | None = None) -> dict:
    """生图（可灵 text_to_image / 即梦 image generate）。

    两家都是「提交 + 轮询」的异步模型，这里**一次调用内等完**：生图是分钟级以内的
    快操作，拆成两段反而让 agent 多做一轮无用循环（生视频才拆，见 submit_video）。
    返回 {urls:[...], task_id, model, cli}。
    """
    cli = _cli_of_proto(_proto_of_channel("image"))
    model = model or best_model(cli, "image")
    if cli == "kling":
        rc, out, err = run("kling", ["text_to_image", "--model", model, "--prompt", prompt,
                                     "--poll=180", "--quiet"], timeout=_IMAGE_BUDGET)
        body = _json_of(out)
        if rc != 0:
            raise MediaToolError(_cli_fail("可灵生图", rc, out, err), code="CLI_FAILED")
        urls = _pick_all(urls_of(body, "image"), "image")
        if not urls:
            raise MediaToolError(f"可灵返回里没找到图片地址：{str(body)[:300]}",
                                 code="MEDIA_BAD_RESPONSE")
        return {"urls": urls, "task_id": _generation_id(body), "model": model, "cli": cli}

    rc, out, err = run("jimeng", ["image", "generate", "--prompt", prompt, "--model", model,
                                  "--json"], timeout=_IMAGE_BUDGET)
    body = _json_of(out)
    if rc != 0 or _jimeng_failed(body):
        raise MediaToolError(_cli_fail("即梦生图", rc, out, err), code="CLI_FAILED")
    urls = _pick_all(urls_of(body, "image"), "image")
    if not urls:
        tid = _task_id(body)
        if tid:
            urls = _pick_all(urls_of(poll_task(tid, "image"), "image"), "image")
    if not urls:
        raise MediaToolError(f"即梦返回里没找到图片地址：{str(body)[:300]}",
                             code="MEDIA_BAD_RESPONSE")
    return {"urls": urls, "task_id": _task_id(body), "model": model, "cli": cli}


def submit_video(prompt: str, model: str = "", extra: dict | None = None) -> dict:
    """生视频第一段：只提交，立刻返回 task_id（视频 1-10 分钟，超出工具超时）。"""
    cli = _cli_of_proto(_proto_of_channel("video"))
    model = model or best_model(cli, "video")
    extra = extra if isinstance(extra, dict) else {}

    if cli == "kling":
        args = ["text_to_video", "--model", model, "--prompt", prompt, "--quiet"]
        for k, v in extra.items():
            if k.startswith("_") or v in (None, ""):
                continue
            args += [f"--{k}", str(v)]
        rc, out, err = run("kling", args)
        body = _json_of(out)
        if rc != 0:
            raise MediaToolError(_cli_fail("可灵生视频", rc, out, err), code="CLI_FAILED")
        tid = _generation_id(body)
        if not tid:
            raise MediaToolError(f"可灵提交成功但没拿到 generationId：{str(body)[:300]}",
                                 code="MEDIA_BAD_RESPONSE")
        return {"task_id": tid, "model": model, "cli": cli}

    mode = str(extra.get("mode") or "text_to_video")
    args = ["video", "generate", "--prompt", prompt, "--model", model,
            "--mode", mode, "--no-wait", "--json"]
    for k in ("ratio", "resolution", "duration"):
        if extra.get(k) not in (None, ""):
            args += [f"--{k}", str(extra[k])]
    rc, out, err = run("jimeng", args)
    body = _json_of(out)
    if rc != 0 or _jimeng_failed(body):
        raise MediaToolError(_cli_fail("即梦生视频", rc, out, err), code="CLI_FAILED")
    tid = _task_id(body)
    if not tid:
        raise MediaToolError(f"即梦提交成功但没拿到 task_id：{str(body)[:300]}",
                             code="MEDIA_BAD_RESPONSE")
    return {"task_id": tid, "model": model, "cli": cli}


# ── 查询 ──────────────────────────────────────────────────────────────────
def poll_task(task_id: str, kind: str = "video") -> dict:
    """查询任务：返回 {status: succeeded|failed|running, urls, error}。"""
    cli = _cli_of_proto(_proto_of_channel("video" if kind == "video" else "image"))
    if cli == "kling":
        # --poll=1：只查一次不空等；退出码表示「查询是否成功」，任务成败看 status 字段
        rc, out, err = run("kling", ["query_tasks", task_id, "--quiet"])
        body = _json_of(out)
        if body is None:
            raise MediaToolError(_cli_fail("可灵任务查询", rc, out, err), code="CLI_FAILED")
        st = str((body.get("body") or {}).get("status") or body.get("status")
                 or next(_deep_values(body, {"status"}), "")).lower()
        urls = urls_of(body, kind)
        if st in ("succeed", "succeeded", "success", "completed", "partial_completed"):
            return {"status": "succeeded", "urls": urls, "error": ""}
        if st in ("failed", "fail", "error", "cancelled", "canceled"):
            return {"status": "failed", "urls": urls,
                    "error": next(_deep_values(body, {"failMessage", "fail_reason", "message"}), "")
                    or "可灵未给出失败原因"}
        return {"status": "running", "urls": urls, "error": ""}

    rc, out, err = run("jimeng", ["task", "get", "--task-id", task_id, "--json",
                                 "--response-format", "url"])
    body = _json_of(out)
    if body is None:
        raise MediaToolError(_cli_fail("即梦任务查询", rc, out, err), code="CLI_FAILED")
    info = (body.get("data") if isinstance(body.get("data"), dict) else {}) or {}
    # 即梦数字状态码：10 PENDING / 20 PROCESSING / 40 FAILED / 50 COMPLETED
    raw_st = info.get("status")
    urls = urls_of(body, kind)
    if raw_st == 50 or str(raw_st).upper() in ("COMPLETED", "SUCCEED"):
        return {"status": "succeeded", "urls": urls, "error": ""}
    if raw_st == 40 or _jimeng_failed(body):
        return {"status": "failed", "urls": urls,
                "error": str(info.get("fail_code") or "即梦任务失败")}
    return {"status": "running", "urls": urls, "error": ""}


# ── 内部小工具 ─────────────────────────────────────────────────────────────
def _proto_of_channel(kind: str) -> str:
    """当前配置指向的通道协议（cli-kling / cli-jimeng / openai-*）。"""
    import media_presets  # 延迟导入：避免与 media_presets 互相 import 时的顺序问题
    from _common import media_section
    return media_presets.proto_for_media(kind, media_section(kind))


def _cli_of_proto(proto: str) -> str:
    """proto → CLI 名；非 cli-* 协议直接报错（调用方本不该走到这里）。"""
    m = re.match(r"^cli-([a-z0-9]+)$", proto or "")
    if m:
        return "kling" if m.group(1) == "kling" else "jimeng"
    raise MediaToolError(f"当前配置不是登录式通道（proto={proto or '未设置'}），不能走 CLI",
                         code="MEDIA_NOT_CONFIGURED")


def urls_of(payload, kind: str = "video") -> list:
    """从 CLI 输出里取产物地址（可灵 works[].url / 即梦 data[].url，其余按扩展名兜底）。"""
    cands = _deep_urls(payload)
    pat = _VID_EXT if kind == "video" else _IMG_EXT
    urls = [u for u in cands if pat.search(u)]
    # 去重保序
    seen, out = set(), []
    for u in urls:
        if u not in seen:
            seen.add(u)
            out.append(u)
    return out


def _pick_all(urls: list, kind: str) -> list:
    pat = _VID_EXT if kind == "video" else _IMG_EXT
    hits = [u for u in urls if pat.search(u)] or list(urls)
    if hits:
        return hits[:4]
    return []


def _generation_id(body) -> str:
    for v in _deep_values(body, {"generationId", "generation_id"}):
        return v
    return ""


def _task_id(body) -> str:
    for v in _deep_values(body, {"task_id", "taskId", "historyId"}):
        return v
    return ""


def _jimeng_failed(body) -> bool:
    """即梦错误也走 rc=1 + stdout 里的 {command:"error"}，所以要单独判一次。"""
    return isinstance(body, dict) and str(body.get("command") or "") == "error"


def _cli_fail(what: str, rc: int, out: str, err: str) -> str:
    """把 CLI 失败翻成人话：优先 stderr 首行，其次 stdout 里的 message，最后退出码。"""
    body = _json_of(out)
    msg = ""
    if isinstance(body, dict):
        d = body.get("data") if isinstance(body.get("data"), dict) else body
        msg = str(d.get("message") or d.get("error") or "") if isinstance(d, dict) else ""
    tail = msg or _first_line(err) or _first_line(out)
    if rc == 124:
        return f"{what}超时：{tail or '命令没有在预算内返回'}"
    return f"{what}失败（退出码 {rc}）：{tail or '无输出'}"