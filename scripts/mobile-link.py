#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""mobile-link.py —— 打印「手机现在能用哪条链接」并做一次自检。

为什么需要：手机连不上时，问题可能在三段里的任何一段 ——
  ① 手机 → 本机的局域网口（防火墙 / 端口 / bind_host）
  ② 手机 → cloudflared 中继（隧道域名）
  ③ 中继 → 本机窄监听器（上游）
本脚本把三段各自的状态摊平打印，并给出可直接扫码/复制的链接（含 #token=…）。

只用标准库，可直接跑：
    python scripts/mobile-link.py
    python scripts/mobile-link.py --port 8725 --api http://127.0.0.1:8720
    python scripts/mobile-link.py --json          # 机器可读

退出码：0=至少一条链接可用；1=没有可用链接（自检失败）。
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def cfg_paths() -> list[Path]:
    """mobile-config.json 落盘位置：RSI_HOME → WORKSPACE_ROOT → 仓库根 .rsi（与 mobile_qq_push.py 同序）。"""
    out: list[Path] = []
    for env in ("RSI_HOME", "WORKSPACE_ROOT"):
        v = os.environ.get(env)
        if v:
            out.append(Path(v) / ".rsi" / "mobile-config.json")
            out.append(Path(v) / "mobile-config.json")
    out.append(ROOT / ".rsi" / "mobile-config.json")
    return out


def load_cfg() -> tuple[dict, str]:
    for p in cfg_paths():
        if p.is_file():
            try:
                return json.loads(p.read_text(encoding="utf-8")), str(p)
            except Exception as e:  # noqa: BLE001
                print(f"[warn] 读不了 {p}：{e}", file=sys.stderr)
    return {}, ""


def lan_ip() -> str:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("8.8.8.8", 80))  # 不发包，只让内核选出口网卡
        return s.getsockname()[0]
    except Exception:  # noqa: BLE001
        return "127.0.0.1"
    finally:
        s.close()


def tcp_open(host: str, port: int, timeout: float = 1.5) -> bool:
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except Exception:  # noqa: BLE001
        return False


def http_json(url: str, timeout: float = 3.0) -> tuple[int, dict | None, dict]:
    """GET 一个 JSON 接口，返回 (status, body, headers)。失败也不抛，交给调用方判。"""
    req = urllib.request.Request(url, headers={"Accept": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            try:
                body = json.loads(raw.decode("utf-8", "replace"))
            except Exception:  # noqa: BLE001
                body = None
            return r.status, body, {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            body = json.loads(raw.decode("utf-8", "replace"))
        except Exception:  # noqa: BLE001
            body = None
        return e.code, body, {k.lower(): v for k, v in e.headers.items()}
    except Exception as e:  # noqa: BLE001
        return 0, {"error": {"message": f"{type(e).__name__}: {e}"}}, {}


def tunnel_host_of(cfg: dict) -> str:
    """与 host 的 status_json 同判据：tunnel_hostname 优先，否则 allowlist 里含点的那条。"""
    h = str(cfg.get("tunnel_hostname") or "").strip().lower()
    if h:
        return h
    for item in cfg.get("host_allowlist") or []:
        if isinstance(item, str) and "." in item:
            return item.strip().lower()
    return ""


def build_links(cfg: dict, port: int, ip: str) -> dict:
    token = str(cfg.get("token") or "")
    bind = str(cfg.get("bind_host") or "0.0.0.0")
    tls_mode = str(cfg.get("tls_mode") or "off")
    thin = bind in ("127.0.0.1", "localhost")
    lan_scheme = "https" if tls_mode.lower() not in ("", "off") else "http"
    lan_port = 8443 if lan_scheme == "https" else port
    lan_host = "127.0.0.1" if thin else ip
    links = {
        "lan": f"{lan_scheme}://{lan_host}:{lan_port}/m#token={token}",
        "local": f"http://127.0.0.1:{port}/m#token={token}",
    }
    host = tunnel_host_of(cfg)
    links["tunnel"] = f"https://{host}/m#token={token}" if host else ""
    return links


def probe(api_base: str, port: int, ip: str, cfg: dict) -> dict:
    """三段自检：本机窄监听器 TCP / 桌面 API diag / 隧道域名。"""
    out: dict = {}
    bind = str(cfg.get("bind_host") or "0.0.0.0")
    thin = bind in ("127.0.0.1", "localhost")

    out["narrow_local"] = tcp_open("127.0.0.1", port)
    out["narrow_lan"] = tcp_open(ip, port) if not thin else None

    st, body, headers = http_json(f"{api_base.rstrip('/')}/api/mobile/diag")
    out["diag_http"] = st
    out["diag_via"] = headers.get("x-rsi-via", "")
    if st == 200 and isinstance(body, dict) and body.get("ok") is not False:
        t = body.get("tunnel") or {}
        cf = body.get("cloudflared") or {}
        up = body.get("upstream") or {}
        out["tunnel_up"] = bool(t.get("up"))
        out["tunnel_url"] = t.get("url") or ""
        out["tunnel_restarts"] = int(t.get("restarts") or 0)
        out["narrow_up"] = t.get("narrow_up")
        out["last_error"] = t.get("last_error") or ""
        out["cloudflared_state"] = cf.get("state") or "missing"
        out["cloudflared_version"] = cf.get("version") or ""
        out["upstream"] = f"{up.get('host', '127.0.0.1')}:{up.get('port', port)}"
        out["upstream_reachable"] = bool(up.get("reachable"))
        out["backoff"] = body.get("backoff") or []
    else:
        msg = ""
        if isinstance(body, dict):
            msg = ((body.get("error") or {}).get("message") or "") if isinstance(body.get("error"), dict) else ""
        out["diag_error"] = msg or f"HTTP {st}"
    return out


def explain(p: dict, links: dict) -> list[str]:
    """把自检结果翻成人话 —— 503 是哪一段断的、下一步做什么。"""
    lines: list[str] = []
    if not p.get("narrow_local"):
        lines.append("✗ 本机窄监听器没起来（127.0.0.1 都连不上）：在「手机远程控制」里点『启动手机服务』。")
    else:
        lines.append("✓ 本机窄监听器在跑。")
    if p.get("narrow_lan") is False:
        lines.append("✗ 局域网地址连不上（可能 bind_host=127.0.0.1，或被防火墙拦）：点『一键放行防火墙』。")
    if p.get("tunnel_up"):
        lines.append(f"✓ 隧道在跑：{p.get('tunnel_url') or '(域名未知)'}")
    else:
        if p.get("cloudflared_state") == "missing":
            lines.append("✗ 没装 cloudflared → 右上角「扩展 → 组件中心」装，再点『一键开启隧道』。")
        else:
            lines.append("✗ 隧道没开：点『一键开启隧道』。")
    if p.get("tunnel_restarts"):
        lines.append(f"· 守护已自动重拉 {p['tunnel_restarts']} 次"
                     + (f"，最近错误：{p['last_error']}" if p.get("last_error") else ""))
    if p.get("upstream_reachable") is False:
        lines.append(f"✗ 上游 {p.get('upstream')} 不可达（中继能进、本机不应答）→ 503。")
    if p.get("diag_http") not in (200, None):
        lines.append(f"✗ 桌面 API {p.get('diag_http')} 没返回 diag：{p.get('diag_error')}")
    links = {k: v for k, v in links.items() if v}
    if links:
        lines.append("可用链接：")
        for k, v in links.items():
            lines.append(f"  [{k}] {v}")
    return lines


def main() -> int:
    ap = argparse.ArgumentParser(description="打印手机可用链接并做三段自检")
    ap.add_argument("--api", default="http://127.0.0.1:8720", help="桌面 API 基址（默认 http://127.0.0.1:8720）")
    ap.add_argument("--port", type=int, default=0, help="覆盖窄监听端口（默认取 mobile-config.json）")
    ap.add_argument("--json", action="store_true", help="输出机器可读 JSON")
    args = ap.parse_args()

    cfg, cfg_src = load_cfg()
    port = args.port or int(cfg.get("port") or 8725)
    ip = lan_ip()
    links = build_links(cfg, port, ip)
    p = probe(args.api, port, ip, cfg)

    usable = bool(p.get("narrow_local")) or bool(p.get("tunnel_up"))
    result = {
        "ok": usable,
        "config": cfg_src,
        "lan_ip": ip,
        "port": port,
        "links": links,
        "probe": p,
    }
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0 if usable else 1

    print("== 手机链接自检 ==")
    print(f"配置：{cfg_src or '(未找到 mobile-config.json，用默认值)'}")
    print(f"局域网 IP：{ip}   窄监听端口：{port}")
    for line in explain(p, links):
        print(line)
    print("== 结束 ==")
    return 0 if usable else 1


if __name__ == "__main__":
    sys.exit(main())
