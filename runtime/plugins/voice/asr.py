"""voice guest 插件（Python，Process 式 gRPC）——手机端实时语音转写。

线契约：
  {"op":"asr.status"}                      → {"ok":true,"engine":str,"available":bool,"note":str}
  {"op":"asr.transcribe","audio_b64":str,
   "mime"?:"audio/webm","language"?:str,
   "model"?:"small"}                      → {"ok":true,"text":str,"engine":str,"duration_hint":num}
                                             失败一律 fail-open：{"ok":true,"text":"","note":...}
                                             （语音失败不能把对话打断，让用户改为打字）

设计约束：
  - 不引第三方网络调用：faster-whisper 本地模型，未安装/未下载时降级为 available=false；
  - 音频只落临时文件，转写完立即删除；不写入任何账本；
  - base64 上限 16MB（约 3 分钟 webm），超限直接 400。
"""

import base64
import os
import tempfile

from agent_kernel.guest import serve

MAX_AUDIO_B64 = 16 * 1024 * 1024
DEFAULT_MODEL = os.environ.get("VOICE_ASR_MODEL", "small")


def _err(message: str, code: str = "VOICE_ERROR") -> dict:
    return {"ok": False, "error": {"code": code, "message": message}}


def _engine_available() -> tuple:
    try:
        import faster_whisper  # noqa: F401

        return True, "faster-whisper 已安装"
    except Exception as exc:  # noqa: BLE001 - 缺少依赖是常态，降级即可
        return False, f"faster-whisper 不可用: {type(exc).__name__}"


class VoicePlugin:
    def manifest(self) -> dict:
        return {"id": "voice", "version": "0.1.0", "api_version": "0.1"}

    def init(self, config) -> None:
        pass

    def on_event(self, envelope: dict) -> dict:
        payload = envelope.get("payload") or {}
        op = payload.get("op", "asr.status")
        if op == "asr.status":
            ok, note = _engine_available()
            return {"ok": True, "engine": "faster-whisper", "available": ok, "note": note, "model": DEFAULT_MODEL}
        if op == "asr.transcribe":
            return self._transcribe(payload)
        return _err(f"unknown op: {op}", code="K400")

    def _transcribe(self, payload: dict) -> dict:
        ok, note = _engine_available()
        if not ok:
            return {"ok": True, "text": "", "engine": "none", "note": note}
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
        suffix = ".webm" if "webm" in mime else ".wav" if "wav" in mime else ".ogg"
        language = payload.get("language") or None
        model_name = str(payload.get("model") or DEFAULT_MODEL)
        tmp_path = ""
        try:
            fd, tmp_path = tempfile.mkstemp(suffix=suffix, prefix="rsi-asr-")
            with os.fdopen(fd, "wb") as f:
                f.write(raw)
            from faster_whisper import WhisperModel

            model = _get_model(model_name)
            segments, info = model.transcribe(tmp_path, language=language, vad_filter=True)
            text = "".join(seg.text for seg in segments).strip()
            return {
                "ok": True,
                "text": text,
                "engine": "faster-whisper",
                "model": model_name,
                "note": f"lang={getattr(info, 'language', '')}",
            }
        except Exception as exc:  # noqa: BLE001 - 转写失败收敛为可读提示，不抛
            return {"ok": True, "text": "", "engine": "faster-whisper", "note": f"转写失败: {type(exc).__name__}: {exc}"}
        finally:
            if tmp_path:
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass

    def destroy(self) -> None:
        pass


_MODEL_CACHE: dict = {}


def _get_model(name: str):
    """同一模型实例复用（加载一次 ~2-5s，每次重建会把手机等待拉长）。"""
    if name not in _MODEL_CACHE:
        from faster_whisper import WhisperModel

        _MODEL_CACHE[name] = WhisperModel(name, device="cpu", compute_type="int8")
    return _MODEL_CACHE[name]


if __name__ == "__main__":
    serve(VoicePlugin(), max_workers=2)
