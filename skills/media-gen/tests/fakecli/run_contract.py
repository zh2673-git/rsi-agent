"""离线契约测试：用假 CLI 钉死 cli_adapter 的解析分支（零网络、零额度、零登录）。

跑法（在仓库根目录）：
    python skills/media-gen/tests/fakecli/run_contract.py

为什么值得有（这是登录前唯一能做的实证）：可灵 / 即梦要真人登录才能调真接口，
而「登录成功却看不到模型 / 任务永远 running」这类事故，根因全是**字段名写错**——
适配器读顶层而 CLI 包了信封、或读 `body.data` 而真值在 `body.data.data`。
真登录不能替用户做，所以用一个形状与真 CLI 完全一致的假 CLI，把适配器这一侧钉死：
真 CLI 的每个字段名都在 skills/media-gen/tests/fakecli/fake.py 顶部按 dist 源码核过。

覆盖四条链路 × 两家 = 「登录态 → 模型清单 → 提交 → 轮询 → 产物 URL」，
外加两个失败分支（未登录 / 任务失败），确保错误路径也给得出人话。
"""

import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.join(HERE, "..", "..", "tools")
sys.path.insert(0, os.path.abspath(TOOLS))

# 先固定环境：让 resolve_bin 只可能命中假 CLI，绝不落到真凭据上
os.environ["MEDIA_CLI_KLING"] = os.path.join(HERE, "kling.cmd")
os.environ["MEDIA_CLI_JIMENG"] = os.path.join(HERE, "jimeng.cmd")
os.environ["MEDIA_IMAGE_BASE_URL"] = "https://cli-only.invalid/kling"
os.environ["MEDIA_VIDEO_BASE_URL"] = "https://cli-only.invalid/kling"

import cli_adapter  # noqa: E402

FAILS = []
PASSED = 0


def check(name, cond, detail=""):
    global PASSED
    if cond:
        PASSED += 1
        print("  ok   %s" % name)
    else:
        FAILS.append(name)
        print("  FAIL %s %s" % (name, detail))


def use(site):
    """把两条通道都指向同一家（image/video 各自可指不同站，这里测试内统一）。"""
    os.environ["MEDIA_IMAGE_BASE_URL"] = "https://cli-only.invalid/" + site
    os.environ["MEDIA_VIDEO_BASE_URL"] = "https://cli-only.invalid/" + site


def scenario(name):
    os.environ["FAKE_SCENARIO"] = name


def section(title):
    print("\n== " + title)


def main():
    scenario("ok")

    # ── 1. 未安装分支：给出装法而不是抛栈 ─────────────────────────────────────
    # 注意：这个工作区里真 CLI 确实存在（.scratch/klip），所以「未安装」不能靠删 env
    # 制造——直接换掉 resolve_bin 才是在测 status() 的这个分支。
    section("未安装：给出装法而不是抛栈")
    real_resolve = cli_adapter.resolve_bin
    cli_adapter.resolve_bin = lambda cli: ""
    try:
        st = cli_adapter.status("kling")
        check("kling installed=False", st["installed"] is False, str(st))
        check("kling 提示里有 npm i -g", "npm i -g" in st["message"], st["message"])
        got = cli_adapter.models("kling")
        check("未安装时 models ok=False 不抛", got["ok"] is False, str(got)[:120])
    finally:
        cli_adapter.resolve_bin = real_resolve

    check("resolve_bin 对未知命令返回空串", cli_adapter.resolve_bin("no-such-cli-xyz") == "")

    # ── 2. 可灵：登录态 → 模型 → 图 → 视频 → 轮询 ────────────────────────────
    use("kling")
    section("可灵（who_am_i 信封 + 工具名键）")
    st = cli_adapter.status("kling")
    check("logged_in=True", st["logged_in"] is True, str(st))
    raw = st["raw"] or {}
    check("status() 保留完整信封（含 body）", isinstance(raw.get("body"), dict), str(raw)[:120])

    got = cli_adapter.models("kling")
    ids = [m["id"] for m in got["items"]]
    check("models ok", got["ok"] is True, got["message"])
    # 关键回归：模型名取自条目的 `model` 字段，不是显示别名
    check("取到 model 字段而非 alias",
          "kling-fake-image" in ids and "假图模型" not in ids, str(ids))
    check("重复模型去重", ids.count("kling-fake-image") == 1, str(ids))
    check("{models:[...]} 形态也能展开", "kling-fake-video" in ids, str(ids))
    kinds = {m["id"]: m["kind"] for m in got["items"]}
    check("工具名→kind 正确", kinds.get("kling-fake-image") == "image"
          and kinds.get("kling-fake-video") == "video", str(kinds))
    check("alias 进 name 供展示", any(m["name"] == "假图模型" for m in got["items"]), str(got["items"])[:200])

    img_only = cli_adapter.models("kling", "image")
    check("kind=image 过滤掉视频", all(m["kind"] == "image" for m in img_only["items"]),
          str([m["id"] for m in img_only["items"]]))

    sub = cli_adapter.submit_image("一只猫")
    check("生图拿到 url", sub["urls"] and sub["urls"][0].endswith(".png"), str(sub))
    check("生图自动选图模型", sub["model"] == "kling-fake-image", sub["model"])
    check("生图 task_id=generationId", sub["task_id"] == "gen-img-1", str(sub))

    sub = cli_adapter.submit_video("一只猫在跑")
    check("生视频返回 generationId", sub["task_id"] == "gen-vid-1", str(sub))
    check("生视频自动选视频模型", sub["model"] == "kling-fake-video", sub["model"])

    poll = cli_adapter.poll_task("gen-vid-1", "video")
    check("轮询 succeeded", poll["status"] == "succeeded", str(poll))
    check("轮询拿到 mp4", any(u.endswith(".mp4") for u in poll["urls"]), str(poll["urls"]))

    poll = cli_adapter.poll_task("gen-vid-unknown", "video")
    check("未完成→running", poll["status"] == "running", str(poll))

    # ── 3. 即梦：登录态 → 模型（两层 data）→ 图 → 视频 → 轮询 ────────────────
    use("jimeng")
    section("即梦（printCommandJson 信封 + 两层 data）")
    st = cli_adapter.status("jimeng")
    check("logged_in=True（token 池 total>0）", st["logged_in"] is True, str(st))
    check("消息里带池水位", "1/1" in st["message"], st["message"])

    got = cli_adapter.models("jimeng")
    ids = [m["id"] for m in got["items"]]
    check("models ok（body.data.data 两层）", got["ok"] is True, got["message"])
    check("取到两个模型", ids == ["jimeng-fake-image", "jimeng-fake-video"], str(ids))
    kinds = {m["id"]: m["kind"] for m in got["items"]}
    check("kind 读 model_type 而非猜文本", kinds.get("jimeng-fake-video") == "video"
          and kinds.get("jimeng-fake-image") == "image", str(kinds))

    sub = cli_adapter.submit_image("一只猫")
    check("即梦生图拿到 url", sub["urls"] and sub["urls"][0].endswith(".png"), str(sub))

    sub = cli_adapter.submit_video("一只猫在跑")
    check("即梦生视频返回 task_id", sub["task_id"] == "jm-vid-1", str(sub))

    poll = cli_adapter.poll_task("jm-vid-1", "video")
    check("即梦 status=50 → succeeded", poll["status"] == "succeeded", str(poll))
    check("即梦产物在 data.data[].url", any(u.endswith(".mp4") for u in poll["urls"]),
          str(poll["urls"]))

    # ── 4. 失败分支 ──────────────────────────────────────────────────────────
    section("失败分支：给得出人话")
    scenario("task-failed")
    poll = cli_adapter.poll_task("jm-vid-1", "video")
    check("即梦 status=40 → failed", poll["status"] == "failed", str(poll))
    check("失败原因来自 fail_code", "quota" in poll["error"].lower(), poll["error"])
    poll = cli_adapter.poll_task("gen-vid-1", "video")
    check("可灵 status=failed → failed", poll["status"] == "failed", str(poll))

    scenario("logged-out")
    st = cli_adapter.status("jimeng")
    check("空 token 池 → logged_in=False", st["logged_in"] is False, str(st))
    check("提示里教怎么登（token add）", "token add" in st["message"], st["message"])
    got = cli_adapter.models("jimeng")
    check("未登录时 models 不报栈，返回 ok=False", got["ok"] is False and got["items"] == [], str(got))
    st = cli_adapter.status("kling")
    check("可灵未登录 → logged_in=False", st["logged_in"] is False, str(st))

    # 未登录也不该崩：错误要能被上层翻成人话
    try:
        cli_adapter.best_model("jimeng", "video")
        check("未登录取模型应抛 MediaToolError", False, "没有抛")
    except cli_adapter.MediaToolError as exc:
        check("未登录取模型抛 CLI_NO_MODEL", exc.code == "CLI_NO_MODEL", str(exc.code))

    # ── 5. 非 CLI 通道不该被误走 ─────────────────────────────────────────────
    section("通道判定")
    os.environ["MEDIA_VIDEO_BASE_URL"] = "https://api.siliconflow.cn/v1"
    try:
        cli_adapter.submit_video("x")
        check("非 cli 通道应拒绝", False, "没有抛")
    except cli_adapter.MediaToolError as exc:
        check("非 cli 通道抛 MEDIA_NOT_CONFIGURED", exc.code == "MEDIA_NOT_CONFIGURED",
              str(exc.code))

    print("\n%d passed, %d failed" % (PASSED, len(FAILS)))
    if FAILS:
        print("failed: " + json.dumps(FAILS, ensure_ascii=False, indent=2))
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
