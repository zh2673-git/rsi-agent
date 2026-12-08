"""微信公众号平台契约层：凭证、取 token、三路上传、建草稿。

这个模块只认**平台**，不认**稿件** —— 它不知道什么是卡片、封面版式、markdown。
为什么这样切：同一套 API 会被两条链路用到（`scripts/publish.py` 的 WeChatAdapter、
`skills/essence-lens/scripts/wechat_draft.py` 的发布件流水线），如果各写一份，
平台规则一改就要改两处，而"改了一处忘了另一处"正是这类脚本最常见的坏法。

归属：本文件属于 **content-publish**（内容分发 = 连接平台）。
按该技能既有约定，其可执行代码落在仓库根 `scripts/`，与 `publish.py` 同级，
而不是 `skills/content-publish/scripts/` —— 后者不存在，且会让 import 路径多一层。

调用方只需记住：这里所有函数要么返回结果 dict，要么 raise SystemExit（带人话修复步骤）。
"""

from __future__ import annotations

import json
import mimetypes
import os
import re
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Any

API = "https://api.weixin.qq.com/cgi-bin"

# 平台硬限（2026-11 从官方 draft/add 文档核到）
LIM_TITLE = 32
LIM_AUTHOR = 16
LIM_DIGEST = 120            # 2026-07-14 起由 54 放宽到 120，旧值已废
LIM_CONTENT_CHARS = 20000
LIM_CONTENT_BYTES = 1024 * 1024
LIM_UPLOADIMG_BYTES = 1024 * 1024      # media/uploadimg：jpg/png，<1MB
LIM_THUMB_BYTES = 64 * 1024            # material/add_material?type=thumb：JPG，64KB
LIM_MATERIAL_IMAGE_BYTES = 10 * 1024 * 1024   # type=image：10MB


# ── 脱敏 ─────────────────────────────────────────────────────────────────────
# 报错原文里可能带 access_token / secret，原样打印等于把它写进日志和对话。

_SECRET_KEYS = ("secret", "token", "appsecret", "app_secret", "password", "cookie")


def redact(obj: Any) -> Any:
    if isinstance(obj, dict):
        out = {}
        for k, v in obj.items():
            if any(s in str(k).lower() for s in _SECRET_KEYS) and not isinstance(v, (dict, list)):
                out[k] = "***" if v else ""
            else:
                out[k] = redact(v)
        return out
    if isinstance(obj, list):
        return [redact(x) for x in obj]
    return obj


# ── 配置 ─────────────────────────────────────────────────────────────────────

def config_candidates(rsi_root: Path, workspace_root: Path | None = None) -> list[Path]:
    """配置落点，按优先级：环境变量 → rsi-agent 约定位置 → 技能工作区。"""
    out: list[Path] = []
    env = os.environ.get("RSI_PUBLISH_PATH", "").strip()
    if env:
        out.append(Path(env))
    out.append(Path(rsi_root) / "config" / "publish.json")
    if workspace_root is not None:
        out.append(Path(workspace_root) / "config" / "publish.json")
    return out


def load_wechat_cfg(rsi_root: Path, workspace_root: Path | None = None) -> tuple[dict, Path | None]:
    """返回 (wechat 段, 命中的配置文件路径)。找不到返回 ({}, None)，不抛。"""
    for p in config_candidates(rsi_root, workspace_root):
        if not p.is_file():
            continue
        try:
            cfg = json.loads(p.read_text(encoding="utf-8"))
        except (OSError, ValueError) as e:
            raise SystemExit(f"配置文件无法解析：{p} → {e}")
        return ((cfg.get("platforms") or {}).get("wechat") or {}), p
    return {}, None


# ── HTTP 底座 ────────────────────────────────────────────────────────────────

def http_post_json(url: str, payload: dict, timeout: int = 60) -> dict:
    req = urllib.request.Request(
        url,
        data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json; charset=utf-8"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode("utf-8"))


def http_get_json(url: str, timeout: int = 30) -> dict:
    with urllib.request.urlopen(url, timeout=timeout) as r:
        return json.loads(r.read().decode("utf-8"))


def http_post_file(url: str, path: Path, field_name: str = "media", timeout: int = 120) -> dict:
    """multipart/form-data 上传。手写而不用 requests：少一个依赖，且边界可复现。"""
    path = Path(path)
    boundary = "----wx" + uuid.uuid4().hex
    ctype = mimetypes.guess_type(path.name)[0] or "application/octet-stream"
    head = (f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{field_name}"; filename="{path.name}"\r\n'
            f"Content-Type: {ctype}\r\n\r\n").encode("utf-8")
    tail = f"\r\n--{boundary}--\r\n".encode("utf-8")
    body = head + path.read_bytes() + tail
    req = urllib.request.Request(
        url, data=body, method="POST",
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode("utf-8"))


# ── token ────────────────────────────────────────────────────────────────────

def get_token(appid: str, secret: str) -> str:
    q = urllib.parse.urlencode({"grant_type": "client_credential",
                                "appid": appid, "secret": secret})
    data = http_get_json(f"{API}/token?{q}")
    if "access_token" in data:
        return data["access_token"]

    # 按 errcode 分开报，别把 IP 问题说成凭证问题：
    # 40164 时 Secret 一定是对的（错 Secret 连 IP 都不校验），让人去查 Secret 是白费功夫。
    code = data.get("errcode")
    msg = str(data.get("errmsg", ""))
    m = re.search(r"invalid ip ([0-9a-fA-F.:]+)", msg)
    ip = m.group(1) if m else ""

    if code == 40164 or "not in whitelist" in msg:
        fix = [
            f"本机出口 IP = {ip or '(见报错原文)'}，它不在公众号的 IP 白名单里",
            "公众平台 → 设置与开发 → 基本配置 → IP 白名单 → 把上面这个 IP 加进去",
            "加完不会立刻生效，实测要等几分钟（同一个 IP 一直报 40164，几分钟后自己就通了）；期间别去改 AppSecret",
            "白名单是「谁在调接口」，不是「用户从哪访问」；换网络/换机器出口 IP 会变，需要重新加",
            "如果你其实不想开白名单：把白名单清空即放开所有 IP（不推荐，等于凭证泄露即可被用）",
        ]
    elif code in (40001, 40002, 40125):
        fix = [
            "AppSecret 不正确（40125/40001）—— 到 基本配置 重置 Secret 后重新填",
            "重置会让旧 Secret 立刻失效；如果你别处也在用同一个 AppID，记得同步更新",
        ]
    elif code == 48001:
        fix = [
            f"接口无权限（errcode={code}）—— 草稿箱/发布能力需要已认证的公众号（订阅号或服务号）",
            "未认证号无法调用 draft/add；这不是配置错误，是账号资质问题",
        ]
    else:
        fix = ["核对 AppID / AppSecret（公众平台 → 设置与开发 → 基本配置）",
               "确认已把本机出口 IP 加入 IP 白名单"]
    raise SystemExit("取 access_token 失败：" + json.dumps(redact(data), ensure_ascii=False)
                     + "\n→ " + "\n→ ".join(fix))


# ── 三路上传 + 建草稿 ────────────────────────────────────────────────────────

def upload_content_image(token: str, path: Path) -> str:
    """正文图 → mmbiz URL。硬限 1MB、仅 jpg/png；本地先拦，不要等 40009 再猜。"""
    path = Path(path)
    size = path.stat().st_size
    if size > LIM_UPLOADIMG_BYTES:
        raise SystemExit(f"{path.name} 超过 uploadimg 1MB 上限（{size} 字节）")
    if path.suffix.lower() not in (".png", ".jpg", ".jpeg"):
        raise SystemExit(f"{path.name} 不是 jpg/png，uploadimg 不收（仅 jpg|png）")
    res = http_post_file(f"{API}/media/uploadimg?access_token={token}", path)
    if not res.get("url"):
        raise SystemExit(f"uploadimg 失败（{path.name}）：{redact(res)}")
    return res["url"]


def add_material(token: str, path: Path, mtype: str = "image") -> str:
    """永久素材 → MediaID。`type=image` 10MB 内；`type=thumb` 仅 JPG 且 ≤64KB。

    `draft/add` 的 `thumb_media_id` **必填** —— 所以封面必须走这里拿一个永久 MediaID，
    不能塞正文图那个 mmbiz URL（那个只能出现在 content 里）。
    """
    path = Path(path)
    size = path.stat().st_size
    if mtype == "thumb":
        if size > LIM_THUMB_BYTES:
            raise SystemExit(f"{path.name} 超过 thumb 64KB 上限（{size} 字节）")
        if path.suffix.lower() not in (".jpg", ".jpeg"):
            raise SystemExit(f"{path.name} 不是 JPG，type=thumb 只收 JPG")
    elif mtype == "image":
        if size > LIM_MATERIAL_IMAGE_BYTES:
            raise SystemExit(f"{path.name} 超过 image 10MB 上限（{size} 字节）")
    res = http_post_file(f"{API}/material/add_material?access_token={token}&type={mtype}", path)
    return res.get("media_id", "")


def draft_add(token: str, payload: dict) -> dict:
    return http_post_json(f"{API}/draft/add?access_token={token}", payload)


def build_article(*, title: str, author: str, digest: str, content: str,
                  thumb_media_id: str = "", crop_percent_list: list[dict] | None = None) -> dict:
    """拼 `draft/add` 的 payload。字段按平台要求截断，别让服务端替你截。"""
    art: dict[str, Any] = {
        "article_type": "news",
        "title": title[:LIM_TITLE],
        "author": author[:LIM_AUTHOR],
        "digest": digest[:LIM_DIGEST],
        "content": content,
        "need_open_comment": 0,
        "only_fans_can_comment": 0,
    }
    if thumb_media_id:
        art["thumb_media_id"] = thumb_media_id
    if crop_percent_list:
        art["cover_info"] = {"crop_percent_list": crop_percent_list}
    return {"articles": [art]}
