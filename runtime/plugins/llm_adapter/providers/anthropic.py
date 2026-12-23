"""anthropic provider：Messages API → 归一化契约。"""

import os

from .base import PROVIDER_DEADLINE, _max_tokens, err_from_resp, norm, require_httpx


def chat(payload: dict) -> dict:
    require_httpx()
    import httpx

    base = os.environ.get("ANTHROPIC_BASE_URL", "https://api.anthropic.com").rstrip("/")
    key = os.environ.get("ANTHROPIC_API_KEY", "")
    model = os.environ.get("LLM_MODEL", "claude-3-5-sonnet-latest")
    headers = {"x-api-key": key, "anthropic-version": "2023-06-01"}

    system_parts, messages = [], []
    for m in payload.get("messages", []):
        role, content = m.get("role"), m.get("content")
        if role == "system":
            if content:
                system_parts.append(content)
        elif role == "tool":
            messages.append({"role": "user", "content": [{"type": "tool_result", "tool_use_id": m.get("tool_call_id", ""), "content": content or ""}]})
        elif m.get("tool_calls"):
            blocks = []
            if content:
                blocks.append({"type": "text", "text": content})
            blocks += [{"type": "tool_use", "id": tc["id"], "name": tc["name"], "input": tc.get("arguments", {})} for tc in m["tool_calls"]]
            messages.append({"role": "assistant", "content": blocks})
        else:
            # R3：图片附件 → content 块数组（base64 source）。文本附件由 agent-loop
            # 内嵌进 content，不在此处理。无附件保持纯字符串（不破坏既有请求形状）。
            images = [
                a
                for a in (m.get("attachments") or [])
                if isinstance(a, dict) and a.get("data_b64")
            ]
            if images:
                blocks = [{"type": "text", "text": content or ""}]
                blocks += [
                    {
                        "type": "image",
                        "source": {"type": "base64", "media_type": a.get("mime", "image/png"), "data": a["data_b64"]},
                    }
                    for a in images
                ]
                messages.append({"role": role or "user", "content": blocks})
            else:
                messages.append({"role": role or "user", "content": content or ""})

    # 4096 was a hardcoded guess: a reasoning model spends the whole cap on thinking and
    # returns empty content. LLM_MAX_TOKENS overrides it; unset keeps 4096.
    cap = _max_tokens(payload)
    body: dict = {"model": model, "max_tokens": cap or 4096, "messages": messages}
    # Prompt caching（显式断点）：Anthropic 需显式声明 cache_control。两个断点——
    # ① system 末尾（稳定前缀：基础提示词 + 技能附录；动态看板/画像已由 agent-loop
    #    移到消息尾部，不再污染 system 前缀）；② 最后一条消息的最后一个 content block
    #    （覆盖完整历史，下一轮追加的新内容只需重算尾部）。
    # LLM_PROMPT_CACHE=off 可关闭（老代理/网关不认 cache_control 时用）。
    cache_on = os.environ.get("LLM_PROMPT_CACHE", "1").strip().lower() not in ("0", "off", "false", "no")
    if system_parts:
        sys_text = "\n".join(system_parts)
        if cache_on:
            body["system"] = [{"type": "text", "text": sys_text, "cache_control": {"type": "ephemeral"}}]
        else:
            body["system"] = sys_text
    if cache_on and messages:
        last = messages[-1]
        content = last.get("content")
        if isinstance(content, str) and content:
            last["content"] = [{"type": "text", "text": content, "cache_control": {"type": "ephemeral"}}]
        elif isinstance(content, list) and content and isinstance(content[-1], dict):
            content[-1] = {**content[-1], "cache_control": {"type": "ephemeral"}}
    tools = payload.get("tools")
    if tools:
        body["tools"] = [{"name": t["name"], "description": t.get("description", ""), "input_schema": t.get("parameters", {})} for t in tools]

    resp = httpx.post(f"{base}/v1/messages", json=body, headers=headers, timeout=httpx.Timeout(PROVIDER_DEADLINE, connect=10.0))
    if resp.status_code >= 400:
        return err_from_resp("anthropic", resp.status_code, resp.text)
    data = resp.json()
    text, calls = [], []
    for block in data.get("content", []):
        if block.get("type") == "text":
            text.append(block.get("text", ""))
        elif block.get("type") == "tool_use":
            calls.append({"id": block["id"], "name": block["name"], "arguments": block.get("input", {})})
    finish = data.get("stop_reason", "stop")
    return norm("\n".join(text) or None, calls, data.get("model", model), "tool_calls" if calls else finish)


_ANTHROPIC_MODELS = [
    "claude-3-5-sonnet-latest",
    "claude-3-5-haiku-latest",
    "claude-3-opus-latest",
    "claude-3-haiku-20240307",
]


def models(payload: dict) -> dict:
    return {"ok": True, "models": list(_ANTHROPIC_MODELS)}


PROVIDER = {"name": "anthropic", "chat": chat, "models": models, "capabilities": {"stream": False, "tools": True, "images": True, "embed": False, "models": True}, "requires_env": ["ANTHROPIC_API_KEY"]}
