"""voice guest 插件（Python，Process 式 gRPC）——手机端语音转写 + 朗读合成。

线契约（全部 op，fail-open：语音失败绝不让对话中断，让用户改为打字）：
  {"op":"asr.status"}                      → {"ok":true,"engine":str,"available":bool,"note":str,
                                              "engines":{"local":bool,"cloud":bool},"model":str}
  {"op":"asr.transcribe","audio_b64":str,
   "mime"?:"audio/webm","language"?:str,
   "model"?:"small"}                       → {"ok":true,"text":str,"engine":str,"duration_hint":num}
  {"op":"tts.status"}                      → {"ok":true,"engine":str,"available":bool,"note":str,
                                              "engines":{"local":bool,"cloud":bool},"voice":str}
  {"op":"tts.synth","text":str,
   "voice"?:str,"format"?:"mp3"|"wav"}     → {"ok":true,"audio_b64":str,"mime":str,"engine":str}
  {"op":"voice.status"}                    → asr.status + tts 字段合并（一个请求看全两路）

引擎选择（**可在「设置 → 语音」面板里选**，面板写 config.json 的 voice 段，
host 启动时把它映射成同名 env；插件在**每次调用**时读 env，所以无需改代码）：
  VOICE_ASR_ENGINE = local | cloud | auto      （默认 auto：云端配好就用云端，否则本地）
  VOICE_TTS_ENGINE = local | cloud | auto
  VOICE_CLOUD_BASE_URL   例 https://api.openai.com/v1
  VOICE_CLOUD_API_KEY
  VOICE_CLOUD_ASR_MODEL  例 whisper-1 / gpt-4o-mini-transcribe
  VOICE_CLOUD_TTS_MODEL  例 tts-1
  VOICE_CLOUD_VOICE      例 alloy
  VOICE_TTS_VOICE        本地 SAPI 音色名（Windows，留空=系统默认）
  VOICE_ASR_MODEL        本地 faster-whisper 模型名（默认 small）

设计约束：
  - 云端只是**留接口**：未配 base_url/api_key 时 cloud 可用性= false，auto 自动回落本地；
  - 不引第三方依赖：本地 ASR = faster-whisper（未装则不可用），本地 TTS = Windows SAPI（pywin32/pywin32com 或 powershell），
    云端 = 标准库 urllib（multipart 手搓，不依赖 requests）；
  - 音频只落临时文件，转写完立即删除；不写入任何账本；
  - base64 上限 16MB（约 3 分钟 webm），超限直接 K413。
"""

import base64
import json
import os
import pathlib
import subprocess
import tempfile
import urllib.error
import urllib.request

from agent_kernel.guest import serve

MAX_AUDIO_B64 = 16 * 1024 * 1024
MAX_TEXT_CHARS = 2000
ALLOWED_ENGINES = ("local", "cloud", "auto")


def _err(message: str, code: str = "VOICE_ERROR") -> dict:
    return {"ok": False, "error": {"code": code, "message": message}}


def _env(name: str, default: str = "") -> str:
    return (os.environ.get(name) or default).strip()


def mime_to_suffix(mime: str) -> str:
    """mime → 临时文件后缀。WHY 单独提出来：iOS Safari 只产 audio/mp4（AAC），
    旧三元表达式只看 webm/wav，mp4 一律拿到 `.ogg` 后缀写进临时文件——
    faster-whisper 靠内容探测多半能读，但这是隐患，显式认容器才可预期。"""
    m = (mime or "").lower()
    if "webm" in m:
        return ".webm"
    if "wav" in m:
        return ".wav"
    if "mp4" in m or "m4a" in m or "aac" in m:
        return ".mp4"
    if "mpeg" in m or "mp3" in m:
        return ".mp3"
    return ".ogg"


def _engine(kind: str) -> str:
    """kind = asr | tts。每次调用现读 env —— 面板改了配置，重启后即生效，无需改代码。"""
    raw = _env(f"VOICE_{kind.upper()}_ENGINE", "auto").lower() or "auto"
    if raw not in ALLOWED_ENGINES:
        raw = "auto"
    if raw == "auto":
        return "cloud" if _cloud_ready() else "local"
    return raw


def _cloud_ready() -> bool:
    return bool(_env("VOICE_CLOUD_BASE_URL")) and bool(_env("VOICE_CLOUD_API_KEY"))


# ── 本地 ASR：faster-whisper ────────────────────────────────────────────────
_MODEL_CACHE: dict = {}
_VOICE_CACHE: dict = {}
_WARM_LOCK: dict = {}

# 中文场景用简体提示词：whisper 在粤语/繁体训练语料上常吐繁体（「三點」「語音延遲」），
# 用简体 prompt 当解码前缀可把输出拉回简体；实测耗时与不加 prompt 持平（1.52s → 1.62s）。
ZH_PROMPT = "以下是普通话的日常对话，可能夹带英文术语，请用简体中文原样转写，不要翻译。"
DEFAULT_ASR_MODEL = "small"


def _local_asr_available() -> tuple:
    try:
        import faster_whisper  # noqa: F401

        return True, "faster-whisper 已安装"
    except Exception as exc:  # noqa: BLE001 - 缺少依赖是常态，降级即可
        return False, f"faster-whisper 不可用: {type(exc).__name__}"


def _resolve_model(name: str) -> str:
    """模型名可以是 faster-whisper 的名字（small/base/tiny），也可以直接是本地目录。

    目录存在就原样交给 WhisperModel ——离线机 / 只下了某一份权重时不用再走 HF 下载。
    """
    name = (name or DEFAULT_ASR_MODEL).strip() or DEFAULT_ASR_MODEL
    try:
        if os.path.isdir(name):
            return name
    except OSError:
        pass
    return name


def _get_model(name: str):
    """同一模型实例复用（加载一次 ~2-5s，每次重建会把手机等待拉长）。"""
    name = _resolve_model(name)
    if name not in _MODEL_CACHE:
        from faster_whisper import WhisperModel

        _MODEL_CACHE[name] = WhisperModel(name, device="cpu", compute_type="int8")
    return _MODEL_CACHE[name]


def _warm_model(name: str) -> None:
    """后台预热：guest 启动后先把模型加载进 _MODEL_CACHE。

    不预热的话「第一句」要多付 3-4s 的加载时间（转写本身只要 1.5s），
    用户体感就是「第一次说话特别慢」。
    """
    name = _resolve_model(name)
    if name in _MODEL_CACHE or _WARM_LOCK.get(name):
        return
    _WARM_LOCK[name] = True
    try:
        import threading

        t = threading.Thread(target=_get_model, args=(name,), daemon=True)
        t.start()
    except Exception:  # noqa: BLE001 - 预热失败不影响正常调用
        _WARM_LOCK.pop(name, None)


def _local_transcribe(raw: bytes, suffix: str, language, model_name: str) -> dict:
    tmp_path = ""
    try:
        fd, tmp_path = tempfile.mkstemp(suffix=suffix, prefix="rsi-asr-")
        with os.fdopen(fd, "wb") as f:
            f.write(raw)
        model_name = _resolve_model(model_name)
        model = _get_model(model_name)
        lang = (str(language).lower() if language else "") or ""
        zh = lang in ("", "zh", "zh-cn", "zh-tw", "chinese", "auto")
        opts = dict(
            language=language or None,
            vad_filter=True,
            beam_size=1,                        # 贪心解码：短句快 ~1.5-2x，中文短指令精度够用
            condition_on_previous_text=False,   # 防止上一段错字滚雪球 / 复读循环
            temperature=0.0,
        )
        if zh:
            opts["initial_prompt"] = ZH_PROMPT
        segments, info = model.transcribe(tmp_path, **opts)
        text = "".join(seg.text for seg in segments).strip()
        return {
            "ok": True,
            "text": text,
            "engine": "local:faster-whisper",
            "model": model_name,
            "note": f"lang={getattr(info, 'language', '')}",
        }
    except Exception as exc:  # noqa: BLE001 - 转写失败收敛为可读提示，不抛
        return {
            "ok": True,
            "text": "",
            "engine": "local:faster-whisper",
            "note": f"转写失败: {type(exc).__name__}: {exc}",
        }
    finally:
        if tmp_path:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass


# ── 云端 ASR / TTS：OpenAI 兼容 /audio/* 端点 ────────────────────────────────
def _cloud_transcribe(raw: bytes, mime: str, language, model_name: str) -> dict:
    """POST {base_url}/audio/transcriptions （multipart/form-data，手搓，不引 requests）。"""
    base = _env("VOICE_CLOUD_BASE_URL").rstrip("/")
    key = _env("VOICE_CLOUD_API_KEY")
    model = model_name or _env("VOICE_CLOUD_ASR_MODEL", "whisper-1")
    boundary = "----rsiVoiceBoundary" + base64.b16encode(os.urandom(8)).decode()
    parts = []

    def add_field(name: str, value: str) -> None:
        parts.append(
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n".encode()
        )

    add_field("model", model)
    if language:
        add_field("language", str(language))
    parts.append(
        (
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.bin\"\r\n"
            f"Content-Type: {mime}\r\n\r\n"
        ).encode()
        + raw
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    body = b"".join(parts)
    req = urllib.request.Request(
        f"{base}/audio/transcriptions",
        data=body,
        method="POST",
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": f"multipart/form-data; boundary={boundary}",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            payload = json.loads(resp.read().decode("utf-8", "replace") or "{}")
        return {
            "ok": True,
            "text": str(payload.get("text") or "").strip(),
            "engine": "cloud:openai-compatible",
            "model": model,
            "note": "cloud",
        }
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", "replace")[:200]
        return {"ok": True, "text": "", "engine": "cloud:openai-compatible", "note": f"云端 {exc.code}: {detail}"}
    except Exception as exc:  # noqa: BLE001
        return {"ok": True, "text": "", "engine": "cloud:openai-compatible", "note": f"云端失败: {type(exc).__name__}: {exc}"}


def _cloud_synth(text: str, voice: str, fmt: str) -> dict:
    """POST {base_url}/audio/speech → 二进制音频，回 base64。"""
    base = _env("VOICE_CLOUD_BASE_URL").rstrip("/")
    key = _env("VOICE_CLOUD_API_KEY")
    model = _env("VOICE_CLOUD_TTS_MODEL", "tts-1")
    body = json.dumps(
        {"model": model, "input": text, "voice": voice or _env("VOICE_CLOUD_VOICE", "alloy"), "response_format": fmt}
    ).encode()
    req = urllib.request.Request(
        f"{base}/audio/speech",
        data=body,
        method="POST",
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            audio = resp.read()
            ctype = resp.headers.get("Content-Type") or ("audio/mpeg" if fmt == "mp3" else f"audio/{fmt}")
        return {
            "ok": True,
            "audio_b64": base64.b64encode(audio).decode("ascii"),
            "mime": ctype,
            "engine": "cloud:openai-compatible",
            "voice": voice,
        }
    except Exception as exc:  # noqa: BLE001
        return {"ok": True, "audio_b64": "", "mime": "", "engine": "cloud:openai-compatible", "note": f"云端 TTS 失败: {type(exc).__name__}: {exc}"}


# ── 本地 TTS：Windows SAPI（System.Speech，走 powershell，无需 pip 依赖）──────
def _local_tts_available() -> tuple:
    if os.name != "nt":
        return False, "本地 TTS 仅支持 Windows（System.Speech）"
    return True, "System.Speech（Windows SAPI）"


def _installed_voices() -> list:
    """[(name, culture)]，进程内缓存一次（查一次 powershell ~0.3s）。"""
    if "voices" in _VOICE_CACHE:
        return _VOICE_CACHE["voices"]
    ps = (
        "Add-Type -AssemblyName System.Speech;"
        "$s = New-Object System.Speech.Synthesis.SpeechSynthesizer;"
        "$s.GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name + '|' + $_.VoiceInfo.Culture.Name };"
        "$s.Dispose();"
    )
    out: list = []
    try:
        encoded = base64.b64encode(ps.encode("utf-16-le")).decode("ascii")
        proc = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
            capture_output=True,
            timeout=20,
            check=False,
        )
        for line in (proc.stdout or b"").decode("utf-8", "replace").splitlines():
            if "|" in line:
                name, culture = line.split("|", 1)
                out.append((name.strip(), culture.strip()))
    except Exception:  # noqa: BLE001 - 查不到就当没装中文音色，沿用配置
        out = []
    _VOICE_CACHE["voices"] = out
    return out


def _pick_voice(text: str, voice: str) -> str:
    """中文文本配了非中文音色（如 Zira/David）时自动换本机中文音色。

    为什么必须在插件里兜：SAPI 用英文音色读中文不报错，只吐 46 字节的空 WAV，
    前端拿到空 audio_b64 就退回浏览器 speechSynthesis（整段合成 + 排队），
    表现就是「回答早就出来了，声音要等好几秒才响」。
    """
    if not any("\u4e00" <= ch <= "\u9fff" for ch in text):
        return voice
    zh = [n for n, c in _installed_voices() if c.lower().startswith("zh")]
    if not zh:
        return voice
    if voice in zh:
        return voice
    for n in zh:
        if "huihui" in n.lower():
            return n
    return zh[0]


def _local_synth(text: str, voice: str, fmt: str) -> dict:
    """用 System.Speech 合成 WAV，回 base64。走 -EncodedCommand 避免引号注入。"""
    fd, tmp_path = tempfile.mkstemp(suffix=".wav", prefix="rsi-tts-")
    os.close(fd)
    safe_text = text.replace("'", "''")
    select = ""
    if voice:
        select = f"$s.SelectVoice('{voice.replace(chr(39), chr(39) * 2)}');"
    ps = (
        "Add-Type -AssemblyName System.Speech;"
        "$s = New-Object System.Speech.Synthesis.SpeechSynthesizer;"
        f"{select}"
        f"$s.SetOutputToWaveFile('{tmp_path.replace(chr(39), chr(39) * 2)}');"
        f"$s.Speak('{safe_text}');"
        "$s.Dispose();"
    )
    encoded = base64.b64encode(ps.encode("utf-16-le")).decode("ascii")
    try:
        proc = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
            capture_output=True,
            timeout=60,
            check=False,
        )
        raw = pathlib.Path(tmp_path).read_bytes() if os.path.exists(tmp_path) else b""
        if len(raw) < 2048:
            # 空 WAV（只有 44-46 字节头）= 音色读不了这段文本；换中文音色重试一次
            alt = _pick_voice(text, "")
            if alt and alt != voice:
                os.unlink(tmp_path) if os.path.exists(tmp_path) else None
                return _local_synth(text, alt, fmt)
            err = (proc.stderr or b"").decode("utf-8", "replace")[:200]
            return {"ok": True, "audio_b64": "", "mime": "", "engine": "local:sapi", "note": f"本地 TTS 无输出: {err}"}
        return {
            "ok": True,
            "audio_b64": base64.b64encode(raw).decode("ascii"),
            "mime": "audio/wav",
            "engine": "local:sapi",
            "voice": voice,
        }
    except Exception as exc:  # noqa: BLE001
        return {"ok": True, "audio_b64": "", "mime": "", "engine": "local:sapi", "note": f"本地 TTS 失败: {type(exc).__name__}: {exc}"}
    finally:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass


class VoicePlugin:
    def manifest(self) -> dict:
        return {"id": "voice", "version": "0.2.0", "api_version": "0.1"}

    def init(self, config) -> None:
        # 预热本地 ASR 模型（VOICE_ASR_MODEL 默认 small）：第一句不必再等 3-4s 加载。
        # 云端引擎 / 没装 faster-whisper 时 _warm_model 自己会静默跳过。
        try:
            if _engine("asr") == "local":
                _warm_model(_env("VOICE_ASR_MODEL", DEFAULT_ASR_MODEL))
        except Exception:  # noqa: BLE001 - 预热失败不影响转写本身
            pass

    def on_event(self, envelope: dict) -> dict:
        payload = envelope.get("payload") or {}
        op = payload.get("op", "asr.status")
        if op == "asr.status":
            return self._asr_status()
        if op == "tts.status":
            return self._tts_status()
        if op == "voice.status":
            return {**self._asr_status(), **{f"tts_{k}": v for k, v in self._tts_status().items() if k != "ok"}}
        if op == "asr.transcribe":
            return self._transcribe(payload)
        if op == "tts.synth":
            return self._synth(payload)
        return _err(f"unknown op: {op}", code="K400")

    def _asr_status(self) -> dict:
        local_ok, local_note = _local_asr_available()
        engine = _engine("asr")
        cloud_ok = _cloud_ready()
        model = _env("VOICE_CLOUD_ASR_MODEL", "whisper-1") if engine == "cloud" else _env("VOICE_ASR_MODEL", DEFAULT_ASR_MODEL)
        available = cloud_ok if engine == "cloud" else local_ok
        note = f"cloud → {_env('VOICE_CLOUD_BASE_URL') or '未配置'}" if engine == "cloud" else local_note
        return {
            "ok": True,
            "engine": engine,
            "available": bool(available),
            "note": note,
            "model": model,
            "engines": {"local": bool(local_ok), "cloud": bool(cloud_ok)},
        }

    def _tts_status(self) -> dict:
        local_ok, local_note = _local_tts_available()
        engine = _engine("tts")
        cloud_ok = _cloud_ready()
        available = cloud_ok if engine == "cloud" else local_ok
        voice = _env("VOICE_CLOUD_VOICE", "alloy") if engine == "cloud" else _env("VOICE_TTS_VOICE", "")
        note = f"cloud → {_env('VOICE_CLOUD_BASE_URL') or '未配置'}" if engine == "cloud" else local_note
        return {
            "ok": True,
            "engine": engine,
            "available": bool(available),
            "note": note,
            "voice": voice,
            "engines": {"local": bool(local_ok), "cloud": bool(cloud_ok)},
        }

    def _transcribe(self, payload: dict) -> dict:
        b64 = payload.get("audio_b64")
        if not isinstance(b64, str) or len(b64) < 16:
            return _err("audio_b64 缺失或过短", code="K400")
        if len(b64) > MAX_AUDIO_B64:
            return _err("音频超过 16MB 上限", code="K413")
        try:
            raw = base64.b64decode(b64, validate=True)
        except Exception as exc:  # noqa: BLE001
            return _err(f"audio_b64 非法: {exc}", code="K400")
        mime = str(payload.get("mime") or "audio/webm")
        suffix = mime_to_suffix(mime)
        language = payload.get("language") or None
        engine = _engine("asr")
        if engine == "cloud":
            if not _cloud_ready():
                return {"ok": True, "text": "", "engine": "cloud", "note": "云端 ASR 未配置 base_url/api_key（面板「语音」里填）"}
            return _cloud_transcribe(raw, mime, language, str(payload.get("model") or ""))
        ok, note = _local_asr_available()
        if not ok:
            return {"ok": True, "text": "", "engine": "local", "note": note}
        model_name = str(payload.get("model") or _env("VOICE_ASR_MODEL", DEFAULT_ASR_MODEL))
        return _local_transcribe(raw, suffix, language, model_name)

    def _synth(self, payload: dict) -> dict:
        text = str(payload.get("text") or "").strip()
        if not text:
            return _err("text 为空", code="K400")
        if len(text) > MAX_TEXT_CHARS:
            text = text[:MAX_TEXT_CHARS]
        fmt = str(payload.get("format") or "mp3").lower()
        if fmt not in ("mp3", "wav", "opus", "aac", "flac"):
            fmt = "mp3"
        voice = str(payload.get("voice") or "")
        engine = _engine("tts")
        if engine == "cloud":
            if not _cloud_ready():
                return {"ok": True, "audio_b64": "", "mime": "", "engine": "cloud", "note": "云端 TTS 未配置 base_url/api_key"}
            return _cloud_synth(text, voice, fmt)
        ok, note = _local_tts_available()
        if not ok:
            return {"ok": True, "audio_b64": "", "mime": "", "engine": "local", "note": note}
        return _local_synth(text, _pick_voice(text, voice or _env("VOICE_TTS_VOICE", "")), "wav")

    def destroy(self) -> None:
        pass


if __name__ == "__main__":
    serve(VoicePlugin(), max_workers=2)
