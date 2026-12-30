"""A1 推理强度旋钮：LLM_REASONING_EFFORT → 请求体 `reasoning_effort` 字段。

验收口径（2026-12-30 计划 A1）：
- 未设 / 空串 → 请求体形状与老版本完全一致（不含 reasoning_effort 键）；
- 合法枚举（minimal|low|medium|high）→ 写进请求体；
- 非法值 → 忽略（不写键），只在 stderr 打一行警告，绝不把拼错的值发给网关。
"""
from __future__ import annotations

import importlib.util
import os
import sys
from pathlib import Path

import pytest

_LLM_ADAPTER_DIR = (
    Path(__file__).resolve().parents[1] / "runtime" / "plugins" / "llm_adapter"
)


def _load_openai_compat():
    """把 llm_adapter 目录当包根加载 providers.openai_compat（保留相对 import .base）。"""
    import importlib

    if str(_LLM_ADAPTER_DIR) not in sys.path:
        sys.path.insert(0, str(_LLM_ADAPTER_DIR))
    return importlib.import_module("providers.openai_compat")


@pytest.fixture()
def oc(monkeypatch):
    mod = _load_openai_compat()
    monkeypatch.delenv("LLM_EXTRA_BODY", raising=False)
    monkeypatch.delenv("LLM_MAX_TOKENS", raising=False)
    monkeypatch.delenv("LLM_REASONING_EFFORT", raising=False)
    return mod


def _body(mod):
    endpoint = {"model": "m1", "base_url": "http://x", "headers": {}}
    return mod._build_body(endpoint, {"messages": [{"role": "user", "content": "hi"}]})


def test_unset_sends_no_reasoning_field(oc):
    body = _body(oc)
    assert "reasoning_effort" not in body


def test_empty_string_sends_no_reasoning_field(oc, monkeypatch):
    monkeypatch.setenv("LLM_REASONING_EFFORT", "  ")
    body = _body(oc)
    assert "reasoning_effort" not in body


@pytest.mark.parametrize("eff", ["minimal", "low", "medium", "high", "xhigh", "max", "HIGH"])
def test_valid_effort_is_passed(oc, monkeypatch, eff):
    monkeypatch.setenv("LLM_REASONING_EFFORT", eff)
    body = _body(oc)
    assert body["reasoning_effort"] == eff.lower()


def test_invalid_effort_is_ignored(oc, monkeypatch, capsys):
    monkeypatch.setenv("LLM_REASONING_EFFORT", "extreme")
    body = _body(oc)
    assert "reasoning_effort" not in body
    assert "LLM_REASONING_EFFORT" in capsys.readouterr().err
