"""video_submit —— 生视频提交（两段式第一段，tools PLAN §九 M2）。

异步提交生视频任务后立即返回 task_id（视频生成 1-10 分钟级，超出技能工具超时契约，
故拆 submit/poll 两段贴合 ReAct 循环）。查询用配套 video_poll 工具。

通道（改前必读）：`proto` 决定提交怎么发——
- `async-task` / `openai-video` / `dashscope-native` → 走 HTTP（下面的 submit_url/model/key）
- `cli-kling` / `cli-jimeng` → 走 cli_adapter，翻成 `kling text_to_video` /
  `jimeng video generate --no-wait`，只拿 task_id 就返回（同一个 task_id 交给 video_poll）。
  proto 由 media_presets.proto_for_media 现算（按 base_url 反查预设），不落 config.json。

协议：stdin {"args":{...}} → stdout {"ok":true,"result":{"task_id","note"}} | {"ok":false,...}。

配置（**每次调用现读 config.json 的 media.video 段**，缺字段回落 MEDIA_VIDEO_* env，
故面板保存即生效、无需重启 host）：
- submit_url（必需，HTTP 通道）：提交端点；相对路径（如 /v1/video/submit）以
  base_url 为基拼接——站点差异以配置适配，不做代码级 provider
- model / key（可选）

参数：prompt（必填）/ model（可覆盖）/ duration、size 等标量参数原样透传给端点。
"""

import json
import sys
import os

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _common import (  # noqa: E402
    MediaToolError, emit, http_json, media_section, read_args, resolve_url, wire_err, wire_ok,
)
import cli_adapter  # noqa: E402
import media_presets  # noqa: E402


def _extra_defaults(sec: dict | None = None) -> dict:
    """W19 站点默认参数（media.video.extra）。

    merge 顺序：extra 默认 < prompt/model < agent 显式参数——站点个性（mode/size/
    model_name 等）以配置对齐，agent 显式传参可覆盖；非法 JSON 防御性忽略。
    """
    obj = (sec or {}).get("extra")
    if not isinstance(obj, dict):
        raw = os.environ.get("MEDIA_VIDEO_EXTRA", "").strip()
        if not raw:
            return {}
        try:
            obj = json.loads(raw)
        except ValueError:
            return {}
    if not isinstance(obj, dict):
        return {}
    return {k: v for k, v in obj.items() if not k.startswith("_")}


# 标量透传类型；容器仅放行元素全为标量的 list（防嵌套对象误用）
_PASS_TYPES = (str, int, float, bool)


def _passable(v) -> bool:
    """可透传类型：标量，或元素全为标量的 list（reference 模式的 images/audios 数组）。"""
    if isinstance(v, _PASS_TYPES):
        return True
    return isinstance(v, (list, tuple)) and all(isinstance(x, _PASS_TYPES) for x in v)


def main() -> int:
    args = read_args()
    sec = media_section("video")
    proto = media_presets.proto_for_media("video", sec)
    submit_url = str(sec.get("submit_url") or "").strip()
    base_url = str(sec.get("base_url") or "").strip()
    via_cli = proto.startswith("cli-")
    if not via_cli and not submit_url and not base_url:
        emit(wire_err(
            "生视频未配置：请在设置面板「媒体模型 · 生视频」填 submit_url/query_url/model/key"
            "（或 config.json media.video 段），保存即生效、无需重启。",
            code="MEDIA_NOT_CONFIGURED",
        ))
        return 0
    if not via_cli and not submit_url:
        emit(wire_err("缺少 submit_url（提交端点）；请在设置面板「媒体模型 · 生视频」补配置（保存即生效）",
                      code="MEDIA_NOT_CONFIGURED"))
        return 0
    prompt = str(args.get("prompt") or "").strip()
    if not prompt:
        emit(wire_err("缺少必填参数 prompt（视频内容描述）", code="MISSING_ARG"))
        return 0
    model = str(args.get("model") or sec.get("model") or "").strip()
    key = str(sec.get("key") or "").strip()

    try:
        if via_cli:
            got = cli_adapter.submit_video(prompt, model)
            emit(wire_ok({
                "task_id": str(got["task_id"]),
                "model": got["model"],
                "via": f"cli:{got['cli']}",
                "note": "任务已提交（CLI 登录态）。用 video_poll 传此 task_id 查询进度；"
                        "生成需 1-10 分钟，返回 running 时等 20-60s 再查，勿连续高频轮询。",
            }))
            return 0

        body = dict(_extra_defaults(sec))
        body["prompt"] = prompt
        if model:
            body["model"] = model
        for k, v in args.items():
            if k not in ("prompt", "model") and _passable(v):
                body[k] = v

        data = http_json("POST", resolve_url(submit_url, base_url),
                         key=key, body=body)
        task_id = _find_task_id(data)
        if not task_id:
            raise MediaToolError(
                f"提交成功但未找到任务 id（响应形态不识别）: {str(data)[:300]}",
                code="MEDIA_BAD_RESPONSE",
            )
        emit(wire_ok({
            "task_id": str(task_id),
            "note": "任务已提交。用 video_poll 传此 task_id 查询进度；生成需 1-10 分钟，"
                    "返回 running 时等 20-60s 再查，勿连续高频轮询。",
        }))
    except MediaToolError as exc:
        emit(wire_err(str(exc), code=exc.code))
    except Exception as exc:  # noqa: BLE001 - 失败回喂 LLM，不中断循环
        emit(wire_err(f"视频任务提交失败: {type(exc).__name__}: {exc}"))
    return 0


def _find_task_id(data) -> str:
    """宽容解析任务 id：顶层/一层嵌套下的 id / task_id / video_id / job_id。"""
    if not isinstance(data, dict):
        return ""
    candidates = ["task_id", "id", "video_id", "job_id"]
    for scope in (data, data.get("data"), data.get("result"), data.get("video")):
        if isinstance(scope, dict):
            for k in candidates:
                v = scope.get(k)
                if v:
                    return str(v)
    return ""


if __name__ == "__main__":
    sys.exit(main())
