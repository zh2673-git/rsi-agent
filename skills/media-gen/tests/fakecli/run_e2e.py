"""端到端离线测试：假 CLI + 本地 http.server，验证「提交 → 轮询 → 下载 → 落盘」整链。

与 run_contract.py 的分工：
- run_contract.py 只测 cli_adapter 的**解析**（不落文件、不联网）；
- 本文件再往上走一层，测 image_gen.py / video_poll.py 这两个**技能工具真跑一遍**，
  产物要真落成文件、字节数要对得上、相对路径要能被产物卡引用。

关键做法：假 CLI 吐的 URL 指向本地起的 http.server（FAKE_MEDIA_BASE），
于是「下载」这一步也是真的（真 HTTP GET、真写盘），只是内容是我们自己放的桩。
这样就把「CLI 解析错 → 地址取不到 → 落盘失败」这条最容易在真机上炸的链路，
在没有账号、没有额度、不碰用户登录态的前提下钉死了。

跑法：python skills/media-gen/tests/fakecli/run_e2e.py
"""

import json
import os
import shutil
import socket
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.abspath(os.path.join(HERE, "..", "..", "tools"))
FAILS = []
PASSED = 0

# 1x1 PNG / 极小 mp4 桩（真 HTTP 下载，内容不重要，字节要能对上）
PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d4948445200000001000000010806000000"
    "1f15c4890000000a49444154789c6300010000050001"
    "0d0a2db40000000049454e44ae426082")
MP4 = b"\x00\x00\x00\x18ftypmp42" + b"\x00" * 64


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        path = self.path.split("?")[0]
        blob = PNG if path.endswith(".png") else MP4 if path.endswith(".mp4") else None
        if blob is None:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(blob)))
        self.end_headers()
        self.wfile.write(blob)

    def log_message(self, *a):  # 静音
        pass


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def check(name, cond, detail=""):
    global PASSED
    if cond:
        PASSED += 1
        print("  ok   %s" % name)
    else:
        FAILS.append(name)
        print("  FAIL %s %s" % (name, detail))


def call_tool(script, payload, env):
    """按技能工具子进程契约调一次：stdin JSON → stdout JSON。"""
    p = subprocess.run([sys.executable, os.path.join(TOOLS, script)],
                       input=json.dumps(payload), capture_output=True,
                       encoding="utf-8", errors="replace", timeout=180, env=env)
    try:
        return json.loads((p.stdout or "").strip())
    except ValueError:
        return {"ok": False, "error": {"message": "非 JSON 输出: " + (p.stdout or "")[:300]
                                       + " | stderr: " + (p.stderr or "")[:300]}}


def main():
    port = free_port()
    srv = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = "http://127.0.0.1:%d" % port

    out = os.path.join(HERE, "_out")
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out, exist_ok=True)

    env = dict(os.environ)
    env.update({
        "MEDIA_CLI_KLING": os.path.join(HERE, "kling.cmd"),
        "MEDIA_CLI_JIMENG": os.path.join(HERE, "jimeng.cmd"),
        "FAKE_MEDIA_BASE": base,
        "FAKE_SCENARIO": "ok",
        "AGENT_OUTPUT_DIR": out,      # 产物落到测试目录，别污染 outputs/
        # 4 层：fakecli → tests → media-gen → skills → 工作区根
        "WORKSPACE_ROOT": os.path.abspath(os.path.join(HERE, "..", "..", "..", "..")),
        "PYTHONIOENCODING": "utf-8",
    })

    try:
        for site in ("kling", "jimeng"):
            print("\n== %s：image_gen 整链（CLI → URL → 下载 → 落盘）" % site)
            env["MEDIA_IMAGE_BASE_URL"] = "https://cli-only.invalid/" + site
            env["MEDIA_VIDEO_BASE_URL"] = "https://cli-only.invalid/" + site

            got = call_tool("image_gen.py", {"args": {"prompt": "a cat on a desk"}}, env)
            check("%s 生图 ok=true" % site, got.get("ok") is True, str(got)[:300])
            res = got.get("result") or {}
            path = res.get("path") or ""
            check("%s 落盘文件存在" % site, path and os.path.isfile(path), path)
            if path and os.path.isfile(path):
                check("%s 字节数 > 0" % site, os.path.getsize(path) > 0,
                      str(os.path.getsize(path)))
                check("%s 路径相对工作区" % site, not os.path.isabs(path), path)
                check("%s 扩展名是图片" % site,
                      path.lower().endswith((".png", ".jpg", ".jpeg", ".webp")), path)
            check("%s 标明来源 cli" % site, str(res.get("via", "")).startswith("cli:"),
                  str(res.get("via")))

            print("\n== %s：video 两段链路（submit → poll → 下载 → 落盘）" % site)
            got = call_tool("video_submit.py", {"args": {"prompt": "a cat running"}}, env)
            check("%s 提交 ok=true" % site, got.get("ok") is True, str(got)[:300])
            task_id = ((got.get("result") or {}).get("task_id") or "")
            check("%s 提交返回 task_id" % site, bool(task_id), str(got)[:200])

            got = call_tool("video_poll.py", {"args": {"task_id": task_id}}, env)
            check("%s 轮询 ok=true" % site, got.get("ok") is True, str(got)[:300])
            res = got.get("result") or {}
            check("%s 状态 succeeded" % site, res.get("status") == "succeeded", str(res)[:200])
            vpath = res.get("path") or ""
            check("%s 视频落盘存在" % site, vpath and os.path.isfile(vpath), str(vpath))
            if vpath and os.path.isfile(vpath):
                check("%s 视频字节数 = 桩大小" % site, os.path.getsize(vpath) == len(MP4),
                      "%d vs %d" % (os.path.getsize(vpath), len(MP4)))
                check("%s 视频扩展名 mp4" % site, vpath.lower().endswith(".mp4"), vpath)

        # 未配置时应当给 MEDIA_NOT_CONFIGURED，而不是悄悄去连 .invalid 域名
        print("\n== 未配置：错误码要准确")
        env.pop("MEDIA_IMAGE_BASE_URL", None)
        env.pop("MEDIA_VIDEO_BASE_URL", None)
        got = call_tool("image_gen.py", {"args": {"prompt": "x"}}, env)
        check("生图未配置 → MEDIA_NOT_CONFIGURED",
              ((got.get("error") or {}).get("code") == "MEDIA_NOT_CONFIGURED"), str(got)[:200])
        got = call_tool("video_submit.py", {"args": {"prompt": "x"}}, env)
        check("生视频未配置 → MEDIA_NOT_CONFIGURED",
              ((got.get("error") or {}).get("code") == "MEDIA_NOT_CONFIGURED"), str(got)[:200])
    finally:
        srv.shutdown()
        shutil.rmtree(out, ignore_errors=True)

    print("\n%d passed, %d failed" % (PASSED, len(FAILS)))
    if FAILS:
        print("failed: " + json.dumps(FAILS, ensure_ascii=False, indent=2))
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
