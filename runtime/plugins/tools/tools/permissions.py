"""声明式权限规则表（fail-closed）。

旧实现：核心路径写保护是硬编码黑名单（files.py 的 `_CORE_BLOCKLIST`），bash 只有前缀
白名单（`BASH_COMMAND_ALLOW`），都不能按角色/子代理收窄。本模块补一层**声明式规则**，
同时保留既有硬编码保护（两者叠加，任一拒绝即拒绝）：

规则来源（按序合并，列表追加）：
1. config.json 的 `tools.permissions` 对象（`CONFIG_FILE` 或 `<workspace>/config.json`）；
2. env `TOOL_PERMISSIONS`（JSON 对象字符串）；
3. env `AGENT_PERMISSIONS`（JSON 对象字符串；**只接受 write_deny / bash_deny**，
   用于给子代理追加更窄的拒绝规则，不能放宽）。

字段：
- `write_allow` / `write_deny`：工作区相对路径 glob（`fnmatch`，大小写不敏感，
  `**` 等价于跨层匹配，路径统一用 `/`）；
- `bash_allow` / `bash_deny`：命令正则（`re.search`，大小写不敏感）。

语义：
- deny 优先于 allow；
- 配置了 allow 列表时，未命中任一 allow 即拒绝（allow 缺省/空 = 不限制）；
- 规则 JSON 非法或正则非法 → 拒绝本次操作并给出明确错误（不静默放行）。
"""

from __future__ import annotations

import fnmatch
import functools
import json
import os
import re
from pathlib import Path

from . import ToolError, workspace_root

_ALL_KEYS = ("write_allow", "write_deny", "bash_allow", "bash_deny")
_DENY_ONLY_KEYS = ("write_deny", "bash_deny")


@functools.lru_cache(maxsize=8)
def _load_config_permissions(path_str: str, mtime_ns: int) -> dict:
    try:
        raw = json.loads(Path(path_str).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    tools = raw.get("tools") if isinstance(raw, dict) else None
    perm = tools.get("permissions") if isinstance(tools, dict) else None
    return perm if isinstance(perm, dict) else {}


def _config_permissions() -> dict:
    env = os.environ.get("CONFIG_FILE", "").strip()
    path = Path(env) if env else workspace_root() / "config.json"
    try:
        st = path.stat()
    except OSError:
        return {}
    return _load_config_permissions(str(path), st.st_mtime_ns)


def _merge(dst: dict, src: dict, keys: tuple[str, ...]) -> None:
    for k in keys:
        v = src.get(k)
        if isinstance(v, list):
            dst.setdefault(k, [])
            dst[k].extend(x.strip() for x in v if isinstance(x, str) and x.strip())
        elif isinstance(v, str) and v.strip():
            dst.setdefault(k, []).append(v.strip())


def rules() -> dict:
    """合并后的规则表；配置 JSON 非法时抛 ToolError（fail-closed）。"""
    out: dict = {k: [] for k in _ALL_KEYS}
    _merge(out, _config_permissions(), _ALL_KEYS)
    for env_key, keys in (
        ("TOOL_PERMISSIONS", _ALL_KEYS),
        ("AGENT_PERMISSIONS", _DENY_ONLY_KEYS),
    ):
        raw = os.environ.get(env_key, "").strip()
        if not raw:
            continue
        try:
            obj = json.loads(raw)
        except ValueError as exc:
            raise ToolError(
                f"{env_key} 不是合法 JSON: {exc}；权限规则解析失败按 fail-closed 拒绝本次操作",
                code="PERMISSION_CONFIG_ERROR",
            ) from None
        if not isinstance(obj, dict):
            raise ToolError(f"{env_key} 必须是 JSON 对象", code="PERMISSION_CONFIG_ERROR")
        _merge(out, obj, keys)
    return out


def _norm_rel(rel: str) -> str:
    s = rel.replace("\\", "/")
    while s.startswith("./"):
        s = s[2:]
    return s.lstrip("/").lower()


def check_write(rel_path: str) -> None:
    """写入前检查（工作区相对路径）：deny 命中即拒；有 allow 列表时须命中其一。"""
    r = rules()
    rel = _norm_rel(rel_path)
    for pat in r.get("write_deny") or []:
        if fnmatch.fnmatchcase(rel, pat.lower()):
            raise ToolError(
                f"写入被权限规则拒绝（write_deny 命中 '{pat}'）: {rel_path}",
                code="PERMISSION_DENIED",
                field="path",
            )
    allow = r.get("write_allow") or []
    if allow and not any(fnmatch.fnmatchcase(rel, pat.lower()) for pat in allow):
        shown = "、".join(allow[:10])
        raise ToolError(
            f"写入不在 write_allow 允许范围内: {rel_path}（允许: {shown}）",
            code="PERMISSION_DENIED",
            field="path",
        )


def check_bash(command: str) -> None:
    """命令执行前检查：bash_deny 任一命中即拒；有 bash_allow 时须命中其一。"""
    r = rules()
    for pat in r.get("bash_deny") or []:
        try:
            hit = re.search(pat, command, re.IGNORECASE)
        except re.error as exc:
            raise ToolError(
                f"bash_deny 正则非法 '{pat}': {exc}", code="PERMISSION_CONFIG_ERROR", field="command"
            ) from None
        if hit:
            raise ToolError(
                f"bash 命令被权限规则拒绝（bash_deny 命中 '{pat}'）: {command.strip()[:200]}",
                code="PERMISSION_DENIED",
                field="command",
            )
    allow = r.get("bash_allow") or []
    if not allow:
        return
    for pat in allow:
        try:
            if re.search(pat, command, re.IGNORECASE):
                return
        except re.error as exc:
            raise ToolError(
                f"bash_allow 正则非法 '{pat}': {exc}", code="PERMISSION_CONFIG_ERROR", field="command"
            ) from None
    raise ToolError(
        f"bash 命令不在 bash_allow 允许范围内: {command.strip()[:200]}",
        code="PERMISSION_DENIED",
        field="command",
    )
