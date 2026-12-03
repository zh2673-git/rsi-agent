"""media_gen —— 媒体站点预设查询与配置探活（media-gen 技能的诊断入口）。

四个 op：
- `presets [--kind image|video]`  列预设（与 llm_adapter /api/presets 同一份数据源）
- `probe   [--kind image|video] [--site id]`  真发一次最小请求，判「端点对不对 / key 通不通 / 额度够不够」
- `sites`  列**登录式**来源（可灵/即梦）的安装与登录态——面板「登录」那一行的后端
- `models  [--site id]`  登录后现拉真实模型清单（模型名不写死：账号档位不同就不同）
- `login   [--site id]`  只返回可复制的登录命令，**不执行**（见下）

为什么不代跑登录：`kling login` 是浏览器 OAuth，会阻塞到用户点完（5 分钟窗口，且会先清掉本机
原有登录态）；`jimeng token add` 要用户自己从浏览器 F12 取 sessionid。宿主代跑任何一条都会
把工具挂到超时、或悄悄换掉用户的账号态。所以登录动作只有一种形态：**把命令原文交给用户，
他自己在终端跑**，跑完回来让我们检测。

为什么要 probe：生图/生视频的失败几乎全发生在「端点或模型名不对」与「key 无效」两件事上，
而两者的报错长得很像。用一次最小请求把状态码翻译成人话，用户不必自己去翻站点文档。

**热生效**：本工具每次调用都现读 config.json 的 media 段（再回落 MEDIA_* env）。
宿主把 media 段映射成 env 是启动时一次性的——改了配置不重启就还是旧值，
这就是「保存后需重启 host」的由来。工具侧现读，绕开了这条限制。

CLI 与 stdin 双入口：`--op` 走 CLI；无参数时读 {"args":{...}}（技能工具子进程契约）。
probe 不落任何产物文件（省额度、不留垃圾）。
"""

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import httpx  # noqa: E402

import cli_adapter  # noqa: E402
import media_presets  # noqa: E402
from _common import (  # noqa: E402
    api_base, emit, media_section, resolve_url, wire_err, wire_ok,
)

_TIMEOUT = 45.0


# ── 各协议的最小探测请求：body / headers / 判读 ──────────────────────────────
def _probe_request(kind: str, proto: str, sec: dict) -> tuple:
    """返回 (method, url, body, headers)。url 已按协议拼好。"""
    base = sec.get("base_url", "")
    model = sec.get("model", "")
    prompt = "a red apple on a wooden table"
    if kind == "image":
        if proto == "dashscope-native":
            url = resolve_url("/services/aigc/text2image/image-synthesis", base)
            body = {"model": model, "input": {"prompt": prompt}, "parameters": {"size": "1024*1024", "n": 1}}
            return "POST", url, body, {"X-DashScope-Async": "enable"}
        url = api_base(base) + "/images/generations"
        headers = {"X-ModelScope-Async-Mode": "true"} if proto == "async-task" else {}
        return "POST", url, {"model": model, "prompt": prompt, "n": 1}, headers
    # video：提交端点（相对 → 以 base_url 为基）
    submit = sec.get("submit_url") or ("/videos/generations" if proto != "dashscope-native"
                                       else "/services/aigc/video-generation/video-synthesis")
    url = resolve_url(submit, base)
    if proto == "dashscope-native":
        return "POST", url, {"model": model, "input": {"prompt": prompt}}, {"X-DashScope-Async": "enable"}
    return "POST", url, {"model": model, "prompt": prompt}, {}


def _verdict(status: int, body: str) -> tuple:
    """状态码 → (可行与否, 人话结论)。结论要能直接告诉用户下一步做什么。"""
    low = (body or "").lower()
    if status == 200:
        return True, "可用：端点与鉴权都通，能真出结果"
    if status in (401, 403):
        return False, "端点正确但 key 无效/过期 —— 去「申请 key」链接重新取一个再填"
    if status == 402:
        return False, "端点正确但额度/余额不足 —— 站点账户需要充值或换免费模型"
    if status == 429:
        return True, "端点与 key 都可用，只是当前被限速 —— 隔一会儿再试"
    if status == 404:
        return False, "端点路径不存在 —— base_url 或 submit_url 填错（多半少了或多了 /v1）"
    if status == 400:
        if "model" in low or "模型" in body:
            return False, "端点与 key 都通，但模型名不被接受 —— 模型名要从站点模型广场复制全名"
        return False, "端点与 key 都通，但请求参数被拒（多半是模型名或尺寸）"
    if status >= 500:
        return False, f"站点临时故障（HTTP {status}）—— 不是配置问题，稍后再试"
    return False, f"未预期的响应（HTTP {status}）"


def op_probe(kind: str, site: str) -> dict:
    sec = media_section(kind)
    preset = media_presets.by_id(site) if site else None
    if preset:
        arm = preset.get(kind) if isinstance(preset.get(kind), dict) else {}
        # 面板字段优先（用户可能只填了 key），预设补空
        for key in ("base_url", "submit_url", "query_url"):
            if not sec.get(key) and arm.get(key):
                sec[key] = arm[key]
        if not sec.get("model"):
            models = arm.get("models") or []
            if models:
                sec["model"] = models[0].get("name", "")
        proto = arm.get("proto") or ("openai-video" if kind == "video" else "openai-image")
    else:
        proto = "openai-video" if kind == "video" else "openai-image"

    if not sec.get("base_url") and not sec.get("submit_url"):
        return wire_err("media.%s 段还没填 base_url —— 先在面板选站点或手填端点" % kind,
                        code="MEDIA_NOT_CONFIGURED")
    if not sec.get("model"):
        return wire_err("media.%s 段没有模型名 —— 生图/生视频必须指明模型" % kind,
                        code="MISSING_ARG")

    method, url, body, extra_h = _probe_request(kind, proto, sec)
    headers = {"Content-Type": "application/json"}
    if sec.get("key"):
        headers["Authorization"] = "Bearer " + str(sec["key"])
    headers.update(extra_h)
    try:
        resp = httpx.request(method, url, json=body, headers=headers, timeout=_TIMEOUT,
                             follow_redirects=True)
    except httpx.TimeoutException:
        return wire_err(f"探测超时（>{_TIMEOUT:g}s）：{url} —— 端点可能不对", code="MEDIA_TIMEOUT")
    except httpx.HTTPError as exc:
        return wire_err(f"连不上 {url}：{type(exc).__name__}: {exc}", code="MEDIA_NETWORK")

    ok, human = _verdict(resp.status_code, resp.text)
    return wire_ok({
        "kind": kind, "site": site or "(面板配置)", "proto": proto,
        "url": url, "model": sec.get("model"), "status": resp.status_code,
        "usable": ok, "verdict": human, "body_head": (resp.text or "")[:400],
        "note": "探测只是一次最小请求，不落产物文件；usable=false 时按 verdict 改配置再探。",
    })


def _login_presets() -> list:
    """带 login 块的预设（登录式来源：可灵/即梦）。"""
    return [p for p in media_presets.PRESETS if isinstance(p.get("login"), dict)]


def op_sites() -> dict:
    """列登录式来源：装没装、登没登录、下一步该敲哪条命令。

    返回里 commands 是**原文**，前端/LLM 直接展示给用户复制——本工具绝不代跑
    （kling login 阻塞、jimeng 登录要浏览器取 sessionid，代跑会挂超时或换掉账号态）。
    """
    items = []
    for p in _login_presets():
        lg = p["login"]
        cli = str(lg.get("cli") or "")
        st = cli_adapter.status(cli)
        items.append({
            "site": p["id"], "name": p.get("name", p["id"]), "cli": cli,
            "login_kind": lg.get("kind", ""),
            "installed": st["installed"], "logged_in": st["logged_in"],
            "status": st["message"],
            "install_cmd": lg.get("install_cmd", ""),
            "login_cmd": lg.get("login_cmd", ""),
            "status_cmd": lg.get("status_cmd", ""),
            "models_cmd": lg.get("models_cmd", ""),
            "interactive": bool(lg.get("interactive")),
            "note": lg.get("note", ""),
        })
    ready = [i["site"] for i in items if i["installed"] and i["logged_in"]]
    return wire_ok({
        "sites": items,
        "ready": ready,
        "note": "这些来源不需要 api_key，只需要登录一次。install_cmd 在终端跑一次装 CLI，"
                "login_cmd 由你自己在终端跑（交互式，宿主不代跑）。面板上刻意没有「重新检测」按钮——"
                "浏览器没有执行通道，点了不会有反应；想看真状态，回对话说一句「检测登录态」，"
                "我重跑 --op sites 把这一步的 installed/logged_in 现读给你。",
    })


def op_models(site: str) -> dict:
    """现拉某登录式来源的真实模型清单（模型名不写死：账号档位不同就不同）。"""
    presets = _login_presets()
    if site:
        presets = [p for p in presets if p["id"] == site]
        if not presets:
            return wire_err(f"没有 id 为「{site}」的登录式来源；可用："
                            + "、".join(p["id"] for p in _login_presets()), code="BAD_ARGS")
    out = []
    for p in presets:
        cli = str(p["login"].get("cli") or "")
        for kind in ("image", "video"):
            if not isinstance(p.get(kind), dict):
                continue
            got = cli_adapter.models(cli, kind)
            out.append({
                "site": p["id"], "cli": cli, "kind": kind,
                "ok": got["ok"], "logged_in": got.get("logged_in", False),
                "message": got.get("message", ""),
                "models": [m["id"] for m in got.get("items") or []],
            })
    if not any(o["ok"] for o in out):
        return wire_err(
            "没有拉到任何模型——先按 op=login 给出的命令登录"
            + ("；" + out[0]["message"] if out else ""),
            code="CLI_NOT_LOGGED_IN")
    return wire_ok({"kinds": out,
                    "note": "models 是该账号当前真能用的模型 id；填进面板 model 字段即可。"})


def op_login(site: str) -> dict:
    """只返回登录步骤，不执行任何命令（见模块 docstring 的理由）。"""
    presets = _login_presets()
    if site:
        presets = [p for p in presets if p["id"] == site]
        if not presets:
            return wire_err(f"没有 id 为「{site}」的登录式来源；可用："
                            + "、".join(p["id"] for p in _login_presets()), code="BAD_ARGS")
    steps = []
    for p in presets:
        lg = p["login"]
        st = cli_adapter.status(str(lg.get("cli") or ""))
        steps.append({
            "site": p["id"], "name": p.get("name", p["id"]),
            "installed": st["installed"], "logged_in": st["logged_in"],
            "status": st["message"],
            "install_cmd": lg.get("install_cmd", ""),
            "login_cmd": lg.get("login_cmd", ""),
            "status_cmd": lg.get("status_cmd", ""),
            "interactive": bool(lg.get("interactive")),
            "note": lg.get("note", ""),
        })
    return wire_ok({
        "steps": steps,
        "executed": False,
        "note": "以上命令**没有执行**（登录是交互式的，宿代跑会挂到超时）。"
                "请把 login_cmd 复制到终端自己跑；完成后再让我检测一次登录态。",
    })


def _parse(argv: list) -> dict:
    """极简参数解析：--op / --kind / --site；一个都没给则读 stdin 的技能工具契约。"""
    out: dict = {}
    i = 0
    while i < len(argv):
        a = argv[i]
        if a in ("--kind", "--op", "--site") and i + 1 < len(argv):
            out[a.lstrip("-")] = argv[i + 1]
            i += 2
            continue
        if a.startswith("--") and "=" in a:
            k, v = a[2:].split("=", 1)
            out[k] = v
        i += 1
    if not out:
        try:
            payload = json.loads(sys.stdin.read() or "{}")
        except ValueError:
            payload = {}
        args = payload.get("args") if isinstance(payload, dict) else None
        if isinstance(args, dict):
            out.update({k: str(v) for k, v in args.items() if v not in (None, "")})
    return out


def main() -> int:
    opts = _parse(sys.argv[1:])
    op = (opts.get("op") or "probe").strip()
    kind = (opts.get("kind") or "image").strip()
    site = (opts.get("site") or "").strip()
    if op == "presets":
        payload = media_presets.as_payload()
        if kind:
            payload["presets"] = media_presets.for_media(kind)
        emit(wire_ok(payload))
        return 0
    if op == "sites":
        emit(op_sites())
        return 0
    if op == "models":
        emit(op_models(site))
        return 0
    if op == "login":
        emit(op_login(site))
        return 0
    if op != "probe":
        emit(wire_err(f"未知 op「{op}」；可用：presets / probe / sites / models / login",
                      code="BAD_ARGS"))
        return 0
    emit(op_probe(kind, site))
    return 0


if __name__ == "__main__":
    sys.exit(main())