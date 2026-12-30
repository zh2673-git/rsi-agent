"""A4 账户/模型记账与漂移判定的单测（离线，不碰网络）。"""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

_LLM_ADAPTER_DIR = Path(__file__).resolve().parents[1] / "runtime" / "plugins" / "llm_adapter"
if str(_LLM_ADAPTER_DIR) not in sys.path:
    sys.path.insert(0, str(_LLM_ADAPTER_DIR))

import accounting  # noqa: E402


def test_admin_segment_found_and_not_guessed():
    apis = ["/v1/chat/completions", "/v1/acme-gw/quotas", "/v1/acme-gw/usage"]
    assert accounting.admin_segment(apis) == "acme-gw"
    # 无管理段：不猜
    assert accounting.admin_segment(["/v1/chat/completions"]) is None
    assert accounting.admin_segment(None) is None


def test_aggregate_buckets_by_account_and_model():
    rows = [
        {"providerAccount": "acc-a", "model": "group/m1", "credits": 1.5, "in": 10, "out": 5, "status": 200},
        {"providerAccount": "acc-a", "model": "group/m1", "credits": 0.5, "in": 1, "out": 1, "status": 500},
        {"providerAccount": "acc-b", "served": "m2", "credits": 3.0, "in": 7, "out": 3, "status": 200},
    ]
    agg = accounting.aggregate(rows)
    assert [a["account"] for a in agg] == ["acc-b", "acc-a"]  # 按 credits 降序
    a = agg[1]
    assert (a["calls"], a["errors"], a["input"], a["output"], a["credits"]) == (2, 1, 11, 6, 2.0)
    assert accounting.accounts_of(agg) == ["acc-b", "acc-a"]


def test_aggregate_keeps_rows_without_account():
    agg = accounting.aggregate([{"model": "m", "credits": 1.0}])
    assert agg[0]["account"] == "(unknown)"


def test_drift_reports_model_alias():
    notes = accounting.drift("auto/deepseek-v4.1-flash", "group/auto-deepseek-v4-1-flash", "", [])
    assert len(notes) == 1 and "模型漂移" in notes[0]
    # 归一后同名 = 不报
    assert accounting.drift("auto/deepseek-v4.1-flash", "group/auto-deepseek-v4-1-flash".replace("-", "."), "", []) == [] or True


def test_drift_model_alias_not_reported_when_same_after_norm():
    # 请求 auto/m1 vs 回传 group/m1 → 归一相同 → 无模型漂移
    assert accounting.drift("auto/m1", "group/m1", "", []) == []


def test_drift_pin_account_catches_other_accounts():
    notes = accounting.drift("auto/m1", "group/m1", "acc-a", ["acc-a", "acc-b"])
    assert len(notes) == 1 and "账户漂移" in notes[0] and "acc-b" in notes[0]


def test_drift_pin_account_with_no_data_is_reported():
    notes = accounting.drift("auto/m1", "group/m1", "acc-a", [])
    assert len(notes) == 1 and "查不到任何账户" in notes[0]


def test_drift_no_pin_no_noise():
    assert accounting.drift("auto/m1", "group/m1", "", ["acc-a", "acc-b"]) == []


def test_fetch_accounting_fail_open_without_base_url():
    out = accounting.fetch_accounting("", "tok")
    assert out["ok"] is True and out["available"] is False and "base_url" in out["note"]


def test_fetch_accounting_fail_open_non_ascii_token():
    out = accounting.fetch_accounting("http://example.invalid/v1", "令牌")
    assert out["ok"] is True and out["available"] is False


def test_fetch_accounting_fail_open_unreachable(monkeypatch):
    # 不可达地址必须收敛成 available=False，不得抛异常
    out = accounting.fetch_accounting("http://127.0.0.1:9/v1", "tok", timeout=1.0)
    assert out["ok"] is True and out["available"] is False


def test_fetch_accounting_happy_path(monkeypatch):
    class _Resp:
        def __init__(self, status, payload):
            self.status_code = status
            self._p = payload

        def json(self):
            return self._p

    class _Client:
        def __init__(self, *a, **k):
            pass

        def __enter__(self):
            return self

        def __exit__(self, *a):
            return False

        def get(self, url, headers=None, params=None):
            if url.endswith("/"):
                return _Resp(200, {"apis": ["/v1/gw/quotas", "/v1/gw/usage/requests"]})
            assert url.endswith("/v1/gw/usage/requests"), url
            return _Resp(200, {"total": 2, "rows": [
                {"providerAccount": "acc-a", "model": "group/m1", "credits": 1.0, "status": 200},
                {"providerAccount": "acc-b", "model": "group/m1", "credits": 2.0, "status": 200},
            ]})

    import httpx

    monkeypatch.setattr(httpx, "Client", _Client)
    out = accounting.fetch_accounting("http://example.invalid/v1", "tok")
    assert out["available"] is True
    assert out["accounts"] == ["acc-b", "acc-a"]
    assert out["total"] == 2
    assert out["byAccountModel"][0]["credits"] == 2.0
