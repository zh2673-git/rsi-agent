"""image_gen —— 生图技能工具（两条通道：OpenAI 兼容 HTTP / 登录式 CLI，tools PLAN §九 M1）。

协议：stdin 收 {"args":{...}}；stdout 回 {"ok":true,"result":{"path","bytes","note"}}
或 {"ok":false,"error":{"code","message"}}（技能工具子进程契约，ok 字段优先透传）。

通道（改前必读）：`proto` 决定请求怎么发——这不是「多一个 provider」，而是**换执行层**。
- `openai-image` / `async-task` / `dashscope-native` → 走 HTTP（下文的 base_url/model/key）
- `cli-kling` / `cli-jimeng` → 走 cli_adapter，把请求翻成 `kling text_to_image` /
  `jimeng image generate` 子进程；这两个站没有公开的图像 HTTP 协议，登录态只在 CLI 本机。
  proto 由 media_presets.proto_for_media 现算（按 base_url 反查预设），不落 config.json，
  这样预设升级（多了新协议）不会把用户钉在旧行为上。

配置（**每次调用现读 config.json 的 media.image 段**，缺字段回落 MEDIA_IMAGE_* env，
故面板保存即生效、无需重启 host）：
- base_url（必需）：OpenAI 兼容端点，如 https://api.siliconflow.cn/v1；
  登录式来源填 https://cli-only.invalid/<cli>（标识，不是真端点）
- model（可选）：缺省模型名；登录式来源留空时用当前账号第一个同类模型
- key（可选）：Bearer key

参数：prompt（必填）/ size / n / model（可覆盖缺省）。
产物：落盘产物目录（AGENT_OUTPUT_DIR 或 <工作区>/outputs），时间戳+主题 slug 命名。
"""

import sys
import os

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from _common import (  # noqa: E402
    MediaToolError, api_base, b64_decode_loose, emit, http_download, http_json,
    image_ext, media_section, read_args, save_media, wire_err, wire_ok,
)
import cli_adapter  # noqa: E402
import media_presets  # noqa: E402


def poll_task_images(task_id: str, base_url: str, key: str, budget_s: float = 90.0) -> list:
    """异步任务轮询（ModelScope 现行协议）：GET {base}/v1/tasks/{id} 需带
    X-ModelScope-Task-Type: image_generation 头（缺头会「task not found」——任务按类型分命名空间）。
    SUCCEED → output_images（url 列表）；FAILED → 报 errors.message；超预算 → 超时。"""
    url = api_base(base_url) + "/tasks/" + task_id
    extra = {"X-ModelScope-Task-Type": "image_generation"}
    deadline = time.monotonic() + budget_s
    while time.monotonic() < deadline:
        time.sleep(3.0)
        v = http_json("GET", url, key=key, headers=extra, timeout=30.0)
        st = str(v.get("task_status") or "").upper()
        if st == "SUCCEED":
            urls = v.get("output_images")
            if isinstance(urls, list) and urls:
                return urls
            raise MediaToolError(f"任务 SUCCEED 但缺 output_images: {str(v)[:200]}", code="MEDIA_BAD_RESPONSE")
        if st == "FAILED":
            msg = (v.get("errors") or {}).get("message") or "未知原因"
            raise MediaToolError(f"生图任务失败: {msg}", code="MEDIA_TASK_FAILED")
    raise MediaToolError(f"生图任务超时（>{budget_s:g}s 未完成）", code="MEDIA_TIMEOUT")


def main() -> int:
    args = read_args()
    sec = media_section("image")
    proto = media_presets.proto_for_media("image", sec)
    base_url = str(sec.get("base_url") or "").strip()
    key = str(sec.get("key") or "").strip()
    if not base_url:
        emit(wire_err(
            "生图未配置：请在设置面板「媒体模型 · 生图」选站点并填 api_key"
            "（或 config.json media.image 段）——保存即生效，无需重启。",
            code="MEDIA_NOT_CONFIGURED",
        ))
        return 0
    prompt = str(args.get("prompt") or "").strip()
    if not prompt:
        emit(wire_err("缺少必填参数 prompt（画面描述）", code="MISSING_ARG", ))
        return 0
    model = str(args.get("model") or sec.get("model") or "").strip()
    # 登录式通道允许留空模型：模型名由服务端声明，取当前账号第一个同类模型
    if not model and not proto.startswith("cli-"):
        emit(wire_err("缺少模型名：请在配置中设 media.image.model，或调用时传 model 参数", code="MISSING_ARG"))
        return 0

    try:
        if proto.startswith("cli-"):
            emit(wire_ok(_gen_via_cli(prompt, model, args)))
            return 0
        emit(wire_ok(_gen_via_http(prompt, model, args, base_url, key, proto)))
    except MediaToolError as exc:
        emit(wire_err(str(exc), code=exc.code))
    except Exception as exc:  # noqa: BLE001 - 失败回喂 LLM，不中断循环
        emit(wire_err(f"生图失败: {type(exc).__name__}: {exc}"))
    return 0


def _download_all(urls: list, prompt: str, key: str) -> list:
    """逐个下载落盘；单个 URL 失败不连坐（CLI 常同时给带水印/无水印两份）。"""
    saved = []
    for u in urls:
        try:
            raw = http_download(u, key=key)
        except MediaToolError:
            continue
        path, nbytes = save_media(raw, image_ext(raw), prompt)
        saved.append({"path": path, "bytes": nbytes})
    if not saved:
        raise MediaToolError(f"图片下载失败（{len(urls)} 个地址都取不到）", code="MEDIA_NETWORK")
    return saved


def _gen_via_cli(prompt: str, model: str, args: dict) -> dict:
    """登录式通道：kling text_to_image / jimeng image generate，产物仍走统一落盘。"""
    got = cli_adapter.submit_image(prompt, model)
    saved = _download_all(got["urls"], prompt, "")
    return {
        "paths": [s["path"] for s in saved],
        "path": saved[0]["path"],
        "bytes": sum(s["bytes"] for s in saved),
        "model": got["model"],
        "via": f"cli:{got['cli']}",
        "note": "图片已落盘产物目录（来源为 CLI 登录态）。在最终回答中以相对路径引用给用户。",
    }


def _gen_via_http(prompt: str, model: str, args: dict, base_url: str, key: str,
                  proto: str) -> dict:
    """HTTP 通道：原 OpenAI 兼容逻辑，一行未改行为。"""
    body = {"model": model, "prompt": prompt}
    if args.get("size"):
        body["size"] = str(args["size"]).strip()
    if args.get("n"):
        try:
            body["n"] = max(1, min(4, int(args["n"])))
        except (TypeError, ValueError):
            raise MediaToolError("参数 n 需为 1-4 的整数", code="BAD_ARGS")

    # 提交即带头 X-ModelScope-Async-Mode: true（ModelScope 生图已全面异步，同步调用 400；
    # 其他 OpenAI 兼容端点忽略未知头，零影响）——响应形状三分支适配：
    # ① data 数组（OpenAI 同步，siliconflow 等）② images 数组（旧 ModelScope 同步）
    # ③ task_id（异步任务式：轮询 /tasks/{id} 取 output_images）
    data = http_json("POST", api_base(base_url) + "/images/generations",
                     key=key, body=body,
                     headers={"X-ModelScope-Async-Mode": "true"})
    items = None
    if isinstance(data, dict):
        cand = data.get("data") or data.get("images")
        if isinstance(cand, list) and cand:
            items = cand
        elif data.get("task_id"):
            urls = poll_task_images(str(data["task_id"]), base_url, key)
            items = [{"url": u} for u in urls]
    if not isinstance(items, list) or not items:
        raise MediaToolError(
            "响应缺少 data/images 数组且无 task_id（检查端点是否为生图接口）: " + str(data)[:200],
            code="MEDIA_BAD_RESPONSE")
    saved = []
    for item in items[: body.get("n", 1)]:
        if not isinstance(item, dict):
            continue
        if item.get("b64_json"):
            raw = b64_decode_loose(str(item["b64_json"]))
        elif item.get("url"):
            raw = http_download(str(item["url"]), key=key)
        else:
            raise MediaToolError(f"响应项既无 b64_json 也无 url: {str(item)[:200]}",
                                 code="MEDIA_BAD_RESPONSE")
        path, nbytes = save_media(raw, image_ext(raw), prompt)
        saved.append({"path": path, "bytes": nbytes})
    if not saved:
        raise MediaToolError("响应 data 中没有可用的结果项", code="MEDIA_BAD_RESPONSE")
    return {
        "paths": [s["path"] for s in saved],
        "path": saved[0]["path"],  # 单数别名：单张场景直接引用
        "bytes": sum(s["bytes"] for s in saved),
        "note": "图片已落盘产物目录，在最终回答中以相对路径引用给用户（产物卡可预览）。",
    }


if __name__ == "__main__":
    sys.exit(main())
