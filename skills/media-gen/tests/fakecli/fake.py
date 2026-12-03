"""fake CLI shim（离线契约测试用，零网络、零额度）。

为什么要有它：可灵 / 即梦都要真人登录才能调真接口，而 cli_adapter 里
「探测登录态 → 拉模型 → 提交 → 轮询 → 取产物 URL」这几条解析分支最容易在**字段名**
上写错；错了的后果不是报错，而是「登录成功却看不到模型 / 任务永远 running」。
真登录不能替用户做，所以用一个假 CLI 把**适配器这一侧**的契约钉住。

★ 这个文件模拟的是**真 CLI 的真实输出形状**，不是我们的假设。每条都对着
  `.scratch/klip/node_modules/` 里 dist 源码核过（行号见下），改动本文件前先重核：

可灵 `@klingai/cli-cn/dist/cli.js`
  - `emit()` :274283       —— 默认 `JSON.stringify(v, null, 2)`，`--quiet` 时紧凑单行
  - `emitResult()` :274811 —— 输出 `{ok, status, body}` 三段信封（不是裸 body！）
  - `whoAmI` :664610 / `availableModelsEntry` :664952
        who_am_i 的 body 里 `availableModels`（或 `available_models`）是**以工具名为键的对象**，
        值可能是数组，也可能是 `{models:[...]}`；条目里模型名字段是 **`model`**
        （`normalizeModel` :668008 读 `rec.model`，另有 `alias` / `description`）
  - `emitSubmitMaybePoll` :718685 —— 带 `--poll=N` 时输出
        `{ok,status,body:{polled,timedOut,generations:[{generationId,status,result}],submission}}`
  - 不带 `--poll` 时就是 `{ok,status,body:{generationId,...}}`（只提交）
  - `query_tasks` :772750 —— `{ok,status,body:{status,works:[{url,...}]}}`，
        退出码只表示「查询成功」，任务成败看 body.status

即梦 `jimeng-cli/dist/cli/index.cjs`
  - `printCommandJson` :503381 —— 统一信封 `{object:"jimeng_cli_result", command, data, meta?}`
  - `token pool --json` :319800 —— `data:{summary:{total,enabledCount,liveCount,...}, items:[...]}`
  - `models list --json` :352971 —— `data:{object:"list", data:[{id,model_type,...}]}`（注意两层 data）
  - `image generate --json` :472408 —— `data:{data:[{url}], files:[...]}`
  - `video generate --no-wait --json` :479975 —— `data:<任务对象 {task_id,status,...}>`
  - `task get --json` :354880 → `outputTaskResult` :347663 → `printCommandJson(command, taskInfo)`
        故数字状态码在 **`data.status`**（taskInfo 被信封的 data 包一层），产物在 `data.data[].url`
  - 失败 :509608 —— rc=1 + `{object, command:"error", data:{message}}`（stdout，不是 stderr）

派发：`fake.py <cli> <args...>`；用 FAKE_SCENARIO 切场景：
  ok（默认）/ logged-out / task-failed
"""

import json
import os
import sys

SCENARIO = (os.environ.get("FAKE_SCENARIO") or "ok").strip()
# 产物 URL 的基址：默认是不可解析的 .invalid 域名；要跑「下载+落盘」整链时
# 把它指到本地 http.server，产物就能真落成文件（见 run_e2e.py）。
MEDIA_BASE = (os.environ.get("FAKE_MEDIA_BASE") or "https://fake.invalid").rstrip("/")


def out(obj, code=0):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False))
    sys.exit(code)


def arg_value(argv, name, default=""):
    """取 `--name value` 或 `--name=value`。"""
    for i, a in enumerate(argv):
        if a == name and i + 1 < len(argv):
            return argv[i + 1]
        if a.startswith(name + "="):
            return a.split("=", 1)[1]
    return default


def has_flag(argv, name):
    return name in argv or (name + "=true") in argv


# ── 可灵 ──────────────────────────────────────────────────────────────────
def kling(argv):
    sub = argv[0] if argv else ""
    if has_flag(argv, "--help"):
        out({"help": "fake kling"})

    if sub == "who_am_i":
        if SCENARIO == "logged-out":
            sys.stderr.write("未检测到有效登录态，请先运行 kling login\n")
            sys.exit(1)
        # availableModels：键=工具名；一个给数组、一个给 {models:[...]}，两种都要能吃
        out({"ok": True, "status": 200, "body": {
            "availableModels": {
                "text_to_image": [
                    {"model": "kling-fake-image", "alias": "假图模型",
                     "description": "离线契约测试用", "arguments": [{"name": "prompt", "required": True}]},
                    {"model": "kling-fake-image-2", "description": "第二个图模型"},
                ],
                "text_to_video": {"models": [
                    {"model": "kling-fake-video", "alias": "假视频模型", "description": "离线契约测试用"},
                ]},
                "image_to_image": [
                    {"model": "kling-fake-image", "description": "与 text_to_image 重名的同款"},
                ],
            },
            "account": {"id": "fake-user", "membership": "free"},
        }})

    if sub == "text_to_image":
        # 带 --poll=180：真 CLI 会轮询完再吐 generations[]
        out({"ok": True, "status": 200, "body": {
            "polled": True, "timedOut": False,
            "generations": [{"generationId": "gen-img-1", "status": "succeed",
                             "result": {"works": [{"url": "" + MEDIA_BASE + "/img/a.png",
                                                   "urlWithoutWatermark": "" + MEDIA_BASE + "/img/a-nw.png"}]}}],
            "submission": {"generationId": "gen-img-1", "creditsConsumed": 1},
        }})

    if sub == "text_to_video":
        out({"ok": True, "status": 200, "body": {"generationId": "gen-vid-1", "creditsConsumed": 2}})

    if sub == "query_tasks":
        tid = argv[1] if len(argv) > 1 else ""
        if SCENARIO == "task-failed":
            out({"ok": True, "status": 200, "body": {"status": "failed", "failMessage": "额度不足"}})
        if tid == "gen-vid-1":
            out({"ok": True, "status": 200, "body": {
                "status": "succeed",
                "works": [{"url": "" + MEDIA_BASE + "/vid/a.mp4",
                           "previewUrl": "" + MEDIA_BASE + "/vid/a-preview.mp4"}]}})
        out({"ok": True, "status": 200, "body": {"status": "processing"}})

    sys.stderr.write("fake kling: unknown command %r\n" % sub)
    sys.exit(2)


# ── 即梦 ──────────────────────────────────────────────────────────────────
def jm(command, data, meta=None, code=0):
    payload = {"object": "jimeng_cli_result", "command": command, "data": data}
    if meta:
        payload["meta"] = meta
    out(payload, code)


def jimeng(argv):
    sub = argv[0] if argv else ""
    if has_flag(argv, "--help"):
        out({"help": "fake jimeng"})

    if sub == "token":
        action = argv[1] if len(argv) > 1 else ""
        if action in ("pool", "list"):
            if SCENARIO == "logged-out":
                jm("token.pool", {"summary": {"total": 0, "enabledCount": 0, "liveCount": 0,
                                             "missingRegionCount": 0}, "items": []})
            jm("token.pool", {"summary": {"total": 1, "enabledCount": 1, "liveCount": 1,
                                          "missingRegionCount": 0},
                              "items": [{"token": "fake...1234", "region": "cn", "enabled": True,
                                         "live": True}]})

    if sub == "models":
        if SCENARIO == "logged-out":
            jm("error", {"message": "No token available. Provide --token or configure token-pool."}, code=1)
        # 注意：两层 data —— data.data 才是模型数组
        jm("models.list", {"object": "list", "data": [
            {"id": "jimeng-fake-image", "object": "model", "owned_by": "jimeng-cli",
             "model_type": "image", "availability": "discoverable", "description": "离线契约测试用"},
            {"id": "jimeng-fake-video", "object": "model", "owned_by": "jimeng-cli",
             "model_type": "video", "availability": "discoverable", "description": ""},
        ]}, meta={"region": "cn", "token": "fake..."})

    if sub == "image":
        if SCENARIO == "logged-out":
            jm("error", {"message": "No token available."}, code=1)
        jm("image.generate", {"data": [{"url": "" + MEDIA_BASE + "/img/j.png"}],
                              "files": ["/tmp/fake/jimeng-image-generate-1.png"]}, meta={"wait": True})

    if sub == "video":
        if SCENARIO == "logged-out":
            jm("error", {"message": "No token available."}, code=1)
        # 不带 wait 时返回任务对象（不是 url 字符串）
        jm("video.generate", {"task_id": "jm-vid-1", "type": "video", "status": 10,
                              "fail_code": None, "created": 1700000000, "data": None},
           meta={"wait": False, "mode": "text_to_video"})

    if sub == "task":
        if SCENARIO == "task-failed":
            jm("task.get", {"task_id": "jm-vid-1", "type": "video", "status": 40,
                            "fail_code": "quota_exceeded", "created": 1700000000, "data": None})
        if SCENARIO == "task-running":
            jm("task.get", {"task_id": "jm-vid-1", "type": "video", "status": 20,
                            "fail_code": None, "created": 1700000000, "data": None})
        jm("task.get", {"task_id": "jm-vid-1", "type": "video", "status": 50,
                        "fail_code": None, "created": 1700000000,
                        "data": [{"url": "" + MEDIA_BASE + "/vid/j.mp4"}]})

    jm("error", {"message": "unknown command %r" % sub}, code=1)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.stderr.write("fake-cli: need cli name (kling|jimeng)\n")
        sys.exit(2)
    name, rest = sys.argv[1], sys.argv[2:]
    if name == "kling":
        kling(rest)
    elif name == "jimeng":
        jimeng(rest)
    else:
        sys.stderr.write("fake-cli: unknown cli %r\n" % name)
        sys.exit(2)
