#!/usr/bin/env python
"""voice_bench.py —— voice 插件两路（ASR / 听；TTS / 说）的离线自检台。

为什么要它：语音全靠真实设备才看得见，出问题时"到底是没装依赖、还是配置没读到、
还是引擎选错了"分不开。这个脚本不经过宿主、不起子进程协议，直接进程内调
VoicePlugin.on_event()，把每一路的 status / 一次真实 synth 的字节数与耗时打出来。

用法：
    python scripts/voice_bench.py                 # 只看状态（两路引擎 + 可用性 + 说明）
    python scripts/voice_bench.py --say "你好"     # 额外真跑一次 TTS，报字节数/耗时/落盘路径
    python scripts/voice_bench.py --env            # 先打印当前 VOICE_* 环境变量（脱敏）

退出码：0 = 至少 TTS 或 ASR 有可用引擎；2 = 两路都不可用（面板会显示全 false）。
"""

import argparse
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
RUNTIME = os.path.abspath(os.path.join(HERE, "..", "runtime"))
sys.path.insert(0, os.path.join(RUNTIME, "plugins", "voice"))
sys.path.insert(0, RUNTIME)

try:
    import asr as voice_plugin  # runtime/plugins/voice/asr.py
except Exception as exc:  # noqa: BLE001
    print(f"IMPORT_FAIL {type(exc).__name__}: {exc}")
    print(f"提示： 确认 {os.path.join(RUNTIME, 'plugins', 'voice', 'asr.py')} 存在")
    sys.exit(1)

import json as _json
print(f"[plugin file] {getattr(voice_plugin, '__file__', '?')}")
if "voice.status" not in open(getattr(voice_plugin, "__file__", ""), encoding="utf-8").read():
    print("[warn] 载入的 asr.py 不含 voice.status 分支——多半是 sys.path 上有同名模块抢了名字")
    print("[sys.path 前 5] " + _json.dumps(sys.path[:5], ensure_ascii=False))

VOICE_ENVS = [
    "VOICE_ASR_ENGINE", "VOICE_TTS_ENGINE",
    "VOICE_ASR_MODEL", "VOICE_TTS_VOICE",
    "VOICE_CLOUD_BASE_URL", "VOICE_CLOUD_API_KEY",
    "VOICE_CLOUD_ASR_MODEL", "VOICE_CLOUD_TTS_MODEL", "VOICE_CLOUD_VOICE",
]


def mask(v: str) -> str:
    if not v:
        return "(空)"
    if len(v) <= 6:
        return "*" * len(v)
    return f"{v[:3]}…{v[-3:]}（{len(v)} 字符）"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--say", default="", help="真跑一次 TTS 合成这句话")
    ap.add_argument("--env", action="store_true", help="打印 VOICE_* 环境变量（key 脱敏）")
    ap.add_argument("--out", default="", help="TTS 音频落盘路径（默认只报字节数，不落盘）")
    args = ap.parse_args()

    if args.env:
        print("── VOICE_* 环境变量（来自 config.rs 的 voice 段，需重启 host 才刷新）──")
        for k in VOICE_ENVS:
            v = (os.environ.get(k) or "").strip()
            print(f"  {k:24s} = {mask(v) if 'KEY' in k else (v or '(空)')}")

    p = voice_plugin.VoicePlugin()

    t0 = time.time()
    st = p.on_event({"payload": {"op": "voice.status"}})
    print(f"── voice.status（{(time.time() - t0) * 1000:.0f} ms）──")
    print(json.dumps(st, ensure_ascii=False, indent=2))

    asr_ok = bool(st.get("engines", {}).get("local")) or bool(st.get("engines", {}).get("cloud"))
    tts_ok = bool(st.get("tts_engines", {}).get("local")) or bool(st.get("tts_engines", {}).get("cloud"))
    print()
    print(f"ASR 可用: {asr_ok}   引擎: {st.get('engine')}   note: {st.get('note')}")
    print(f"TTS 可用: {tts_ok}   引擎: {st.get('tts_engine')}   note: {st.get('tts_note')}")
    if not st.get("engines", {}).get("local"):
        print("  → 本地 ASR 不可用： pip install faster-whisper（或改选云端引擎并填 base_url/api_key）")
    if not st.get("tts_engines", {}).get("local"):
        print("  → 本地 TTS 不可用： 仅在 Windows 走 System.Speech；其他系统请用云端")

    if args.say:
        t1 = time.time()
        r = p.on_event({"payload": {"op": "tts.synth", "text": args.say}})
        ms = (time.time() - t1) * 1000
        b64 = r.get("audio_b64") or ""
        print()
        print(f"── tts.synth（{ms:.0f} ms）──")
        print(f"  ok={r.get('ok')} engine={r.get('engine')} mime={r.get('mime') or '-'} b64_chars={len(b64)} note={r.get('note') or '-'}")
        if b64 and args.out:
            import base64
            raw = base64.b64decode(b64)
            with open(args.out, "wb") as f:
                f.write(raw)
            print(f"  → 落盘 {args.out}（{len(raw)} 字节）")
        elif not b64:
            print("  → 没拿到音频：看上面的 note（多半是引擎不可用 / 云端未配置）")

    return 0 if (asr_ok or tts_ok) else 2


if __name__ == "__main__":
    sys.exit(main())
