"""mobile_qq_push.py —— 把手机远程控制的配对入口（含令牌）推到 QQ（B4）。

为什么要脚本而不是让宿主直接发：QQ 侧要么走 OneBot 实现（NapCat / LLOneBot / Lagrange，
本机 HTTP 接口），要么走官方机器人（botpy，需要 QQ_APPID/QQ_TOKEN）。两者都是「用户自己
的通道」，宿主不该内嵌凭据，交给这个脚本按环境变量决定后端。

环境变量（二选一，全都没有时只做 dry-run：打印入口 + 二维码链接，不发消息）：
  1) OneBot 实现（推荐，零 SDK 依赖）
     QQ_ONEBOT_URL    例如 http://127.0.0.1:3000
     QQ_ONEBOT_TOKEN  可选（Authorization: Bearer）
     QQ_TARGET        群号（纯数字且 QQ_TARGET_KIND=group）或私聊 QQ 号
     QQ_TARGET_KIND   group | private（默认 group）
  2) 官方机器人
     QQ_APPID / QQ_TOKEN / QQ_TARGET（群 openid 或频道 id，原样透传给 im-gateway）

用法：
  python scripts/mobile_qq_push.py            # 读 .rsi/mobile-config.json 生成入口并推送
  python scripts/mobile_qq_push.py --dry-run  # 只打印，不发
  python scripts/mobile_qq_push.py --text-only  # 只发纯文本入口（不建议：含令牌，QQ 聊天留痕）
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def _cfg_paths() -> list[Path]:
    """mobile-config.json 的落盘位置：RSI_HOME → WORKSPACE_ROOT → 仓库根 .rsi。"""
    out: list[Path] = []
    for env in ("RSI_HOME", "WORKSPACE_ROOT"):
        v = os.environ.get(env)
        if v:
            out.append(Path(v) / ".rsi" / "mobile-config.json")
            out.append(Path(v) / "mobile-config.json")
    out.append(ROOT / ".rsi" / "mobile-config.json")
    return out


def load_mobile_cfg() -> dict:
    for p in _cfg_paths():
        if p.is_file():
            try:
                return json.loads(p.read_text(encoding="utf-8"))
            except Exception:  # noqa: BLE001
                continue
    return {}


def lan_ip() -> str:
    import socket

    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("8.8.8.8", 80))
        return s.getsockname()[0]
    except Exception:  # noqa: BLE001
        return "127.0.0.1"
    finally:
        s.close()


def build_url(cfg: dict) -> tuple[str, int, str]:
    port = int(cfg.get("port") or 8725)
    token = str(cfg.get("token") or "")
    host = str(cfg.get("tunnel_hostname") or "").strip().lower()
    if not host:
        for h in cfg.get("host_allowlist") or []:
            if isinstance(h, str) and "." in h:
                host = h.strip().lower()
                break
    if host:
        # B6：cloudflared 隧道自带 https（安全上下文），手机端录音/crypto.subtle 可用。
        return f"https://{host}/m#token={token}", port, token
    bind = str(cfg.get("bind_host") or "0.0.0.0")
    ip = "127.0.0.1" if bind in ("127.0.0.1", "localhost") else lan_ip()
    scheme = "https" if str(cfg.get("tls_mode") or "off") not in ("", "off") else "http"
    return f"{scheme}://{ip}:{port}/m#token={token}", port, token


def onebot_send(url_base: str, token: str, kind: str, target: str, message: str) -> dict:
    action = "send_group_msg" if kind == "group" else "send_private_msg"
    key = "group_id" if kind == "group" else "user_id"
    body = json.dumps({"action": action, "params": {key: int(target), "message": message}}).encode("utf-8")
    req = urllib.request.Request(f"{url_base.rstrip('/')}/{action}", data=body)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=10) as resp:
        raw = resp.read().decode("utf-8", "replace")
    try:
        return json.loads(raw)
    except Exception:  # noqa: BLE001
        return {"raw": raw}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="把手机配对入口推送到 QQ")
    ap.add_argument("--dry-run", action="store_true", help="只打印，不发消息")
    ap.add_argument("--text-only", action="store_true", help="只发纯文本入口")
    ap.add_argument("--url", default="", help="覆盖自动生成的入口 URL")
    args = ap.parse_args(argv)

    cfg = load_mobile_cfg()
    url, port, token = build_url(cfg)
    if args.url:
        url = args.url
    if not token and not args.url:
        print("NO_TOKEN 未找到 mobile-config.json 的 token；先在桌面端「手机远程控制」面板启动一次服务。")
        return 2

    msg = (
        "【rsi-agent 手机入口】\n"
        f"{url}\n"
        f"（{port} 端口；链接里的 #token=… 就是访问令牌，别转发给别人）"
    )

    ob_url = os.environ.get("QQ_ONEBOT_URL", "").strip()
    target = os.environ.get("QQ_TARGET", "").strip()
    kind = (os.environ.get("QQ_TARGET_KIND") or "group").strip()

    if args.dry_run or not ob_url or not target:
        print("MOBILE_URL", url)
        print("DRY_RUN" if args.dry_run else "NO_CHANNEL 未配置 QQ_ONEBOT_URL / QQ_TARGET，只打印入口")
        if not args.dry_run and not (ob_url and target):
            print("MESSAGE\n" + msg)
            return 0
        if args.dry_run:
            print("MESSAGE\n" + msg)
            return 0

    try:
        res = onebot_send(ob_url, os.environ.get("QQ_ONEBOT_TOKEN", "").strip(), kind, target, msg)
    except Exception as exc:  # noqa: BLE001
        print(f"PUSH_FAILED {type(exc).__name__}: {exc}")
        return 1
    print("PUSH_SENT", json.dumps(res, ensure_ascii=False)[:300])
    return 0


if __name__ == "__main__":
    sys.exit(main())
