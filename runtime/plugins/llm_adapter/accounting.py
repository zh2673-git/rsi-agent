"""A4 账户/模型记账与漂移检测。

## 为什么存在
2026-12-30 探针实测：本地网关对同一会话会**换账户**（`usage/requests` 行里有
`providerAccount`），且**回传的模型名与请求的不一致**（请求 `auto/deepseek-v4.1-flash`
→ 响应 `group/auto/deepseek-v4-1-flash`）。用户看到的账单是「谁的账、哪个模型」，
不能只记请求侧的东西。

## 网关事实（探针原文，勿凭记忆改）
- `GET /` → `{"apis": [..., "/v1/<seg>/quotas", "/v1/<seg>/usage",
  "/v1/<seg>/usage/requests", "/v1/<seg>/route", "/v1/<seg>/trace", ...]}`。
  `<seg>` 是管理段名（本仓 config 里被掩码成 «KEY_MASKED»），**不能硬编码**
  —— 所以每次从 `/` 的 apis 列表里现推，推不到就 fail-open 返回 None。
- `GET /v1/<seg>/usage/requests?period=7d` → `{"rows": [{"providerAccount": str,
  "provider": str, "model": str, "served": str, "credits": float, ...}], "total": int}`。
  这是**唯一**能拿到「账户 + 模型 + credits」三件套的地方（`usage` 端点只到 provider）。

## fail-open 纪律
与 A2 的 `usage_today` 一致：查不到就返回 None / 空，**绝不**因为查账失败掐掉回合。
"""
from __future__ import annotations

import re

_ADMIN_SEG_RE = re.compile(r"^/v1/([^/]+)/quotas$")


def _norm_model(name: str | None) -> str:
    """模型名归一：网关会在前面加 `group/` 并把 `.` 或 `-` 混用。"""
    s = (name or "").strip().lower()
    if "/" in s:
        s = s.rsplit("/", 1)[-1]
    return s.replace("-", "").replace(".", "")


def admin_segment(apis) -> str | None:
    """从根 `/` 的 apis 列表里推管理段名；推不到返回 None（不猜）。"""
    if not isinstance(apis, (list, tuple)):
        return None
    for a in apis:
        if not isinstance(a, str):
            continue
        m = _ADMIN_SEG_RE.match(a.strip())
        if m:
            return m.group(1)
    return None


def aggregate(rows) -> list[dict]:
    """把 `usage/requests` 的行按 (账户, 模型) 聚成记账表，按 credits 降序。

    `providerAccount` 可能缺（老网关 / 非轮询网关）→ 记成 "(unknown)"，
    缺字段的行不丢：丢行等于漏账。
    """
    buckets: dict[tuple[str, str], dict] = {}
    for row in rows or []:
        if not isinstance(row, dict):
            continue
        acct = str(row.get("providerAccount") or "").strip() or "(unknown)"
        model = str(row.get("model") or row.get("served") or "").strip() or "(unknown)"
        key = (acct, model)
        b = buckets.setdefault(
            key,
            {"account": acct, "model": model, "calls": 0, "errors": 0,
             "input": 0, "output": 0, "credits": 0.0},
        )
        b["calls"] += 1
        if int(row.get("status") or 200) >= 400:
            b["errors"] += 1
        b["input"] += int(row.get("in") or 0)
        b["output"] += int(row.get("out") or 0)
        try:
            b["credits"] += float(row.get("credits") or 0.0)
        except (TypeError, ValueError):
            pass
    out = sorted(buckets.values(), key=lambda x: (-x["credits"], -x["calls"], x["account"]))
    for b in out:
        b["credits"] = round(b["credits"], 6)
    return out


def accounts_of(agg) -> list[str]:
    """记账表里的账户集合（保持稳定顺序，去重）。"""
    seen: list[str] = []
    for row in agg or []:
        a = row.get("account")
        if a and a not in seen:
            seen.append(a)
    return seen


def drift(requested_model: str | None, served_model: str | None,
          pin_account: str | None, accounts) -> list[str]:
    """返回漂移说明列表；空列表 = 没有漂移（或没配 pin 且模型一致）。

    两类漂移，分开报：
    1. **模型漂移**：归一后请求名 ≠ 回传名。这不算错（网关别名），但要记下来，
       否则「我今天用的是 v4.1 还是 4-1」永远对不上账。
    2. **账户漂移**：配了 `pin_account` 而实际用到的账户集合里出现别的账户
       —— 这是真问题（花费记到别人头上），必须显式报出来。
    """
    notes: list[str] = []
    if requested_model and served_model and _norm_model(requested_model) != _norm_model(served_model):
        notes.append(f"模型漂移：请求 {requested_model} → 实际 {served_model}")
    pin = (pin_account or "").strip()
    if pin:
        others = [a for a in (accounts or []) if a and a != pin]
        if others:
            notes.append(f"账户漂移：已 pin {pin}，但账上还出现 {', '.join(others)}")
        elif not accounts_of(accounts or []):
            notes.append(f"账户漂移：已 pin {pin}，但账上查不到任何账户（未能核对）")
    return notes


def fetch_accounting(base_url: str, token: str, period: str = "7d",
                     timeout: float = 6.0) -> dict:
    """查网关账户/模型记账。任何失败都收敛为 ok=True + note（不改控制流）。"""
    base = (base_url or "").rstrip("/")
    if base.endswith("/v1"):
        base = base[: -len("/v1")]
    if not base:
        return {"ok": True, "available": False, "note": "未配置 base_url"}
    if not token.isascii():
        return {"ok": True, "available": False, "note": "api_key 含非 ASCII 字符，跳过查账"}
    headers = {"Authorization": f"Bearer {token}"}
    try:
        import httpx
    except Exception as exc:  # pragma: no cover - httpx 缺失只可能是坏安装
        return {"ok": True, "available": False, "note": f"{type(exc).__name__}: {exc}"}
    try:
        with httpx.Client(timeout=timeout) as client:
            try:
                root = client.get(f"{base}/", headers=headers)
                apis = root.json().get("apis") if root.status_code == 200 else None
            except Exception as exc:  # noqa: BLE001
                return {"ok": True, "available": False, "note": f"根端点不可读: {type(exc).__name__}"}
            seg = admin_segment(apis)
            if not seg:
                return {"ok": True, "available": False,
                        "note": "网关无管理段（非轮询型网关），账户记账不可得"}
            r = client.get(f"{base}/v1/{seg}/usage/requests",
                           headers=headers, params={"period": period})
            if r.status_code != 200:
                return {"ok": True, "available": False, "note": f"usage/requests {r.status_code}"}
            data = r.json()
            rows = data.get("rows") or []
            agg = aggregate(rows)
            return {"ok": True, "available": True, "period": period,
                    "total": data.get("total", len(rows)),
                    "accounts": accounts_of(agg), "byAccountModel": agg}
    except Exception as exc:  # noqa: BLE001 - 查账失败不得中断对话
        return {"ok": True, "available": False, "note": f"{type(exc).__name__}: {exc}"}
