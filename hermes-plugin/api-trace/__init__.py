"""api-trace: one JSON line per turn, model API call and tool call, read by agent-client.

Install on the Hermes host: copy this folder to ``~/.hermes/plugins/api-trace/``, then
``hermes plugins doctor ~/.hermes/plugins/api-trace --ci`` and ``hermes plugins enable api-trace``
(the running gateway picks it up; after editing the code, disable and enable it again). It records
every session on that host, not only agent-client's; ``hermes plugins disable api-trace`` stops it.

The lines go to ``<hermes home>/plugin-data/api-trace/events.jsonl`` (0600; renamed to
``events.1.jsonl`` past 64 MB, so ``tail -F`` keeps following). Every line has
``{"v": 1, "t": epoch, "ev": kind, "sid": session, "turn": turn, "req": api request}`` (turn and
request ids without their ``<sid>:`` prefixes; ``task`` only when it is not the session) plus the
fields of its kind:

- ``turn_start`` / ``turn_end``: the user message / the final answer.
- ``api_req``: model, provider, sizes, and the request itself. To keep the file small, the system
  prompt (``sys``) is written only when it changed for the session (``sys_hash`` always), and
  the messages only from where they differ from the session's previous request: ``base`` earlier
  messages are the same as last time, ``new`` holds the rest. A system message in ``new`` whose
  text is that prompt is written as ``{"role": "system", "sys_ref": sys_hash}``. The tools on offer
  likewise only when they changed: ``tool_names``, and ``tool_defs`` (name, description and
  parameters of each).
- ``api_res``: duration, time to first chunk, finish reason, usage, text, reasoning, tool calls.
- ``api_err``: status, retry state and the error.
- ``tool_start`` / ``tool_end``: tool name, call id, arguments; status, duration, result.

Text goes through Hermes's secret redaction (``security.redact_secrets`` decides), strings are
capped at 64k chars and inline images are replaced by their size. Hooks fail open.
"""
from __future__ import annotations

import hashlib
import json
import logging
import os
import threading
import time
from collections import OrderedDict
from typing import Any

logger = logging.getLogger(__name__)

NAME = "api-trace"
ROTATE_BYTES = 64 * 1024 * 1024
MAX_STRING = 64_000
MAX_SESSIONS = 200
SENSITIVE_KEYS = {"api_key", "authorization", "proxy_authorization", "cookie", "set_cookie"}

_ctx = None
_write_lock = threading.Lock()
_state_lock = threading.Lock()
# session id -> {"hashes": [message digests of the last request], "sys": digest, "tools": digest}
_sessions: "OrderedDict[str, dict[str, Any]]" = OrderedDict()


def _redact(text: str) -> str:
    if _ctx is None:
        return text
    try:
        return _ctx.redact_text(text)
    except Exception:
        return text


def _sensitive(key: str) -> bool:
    lowered = key.lower().replace("-", "_")
    return lowered in SENSITIVE_KEYS or lowered.endswith("_api_key")


def _clean(value: Any, depth: int = 0) -> Any:
    """A JSON-safe copy: strings capped and redacted, inline images and bytes replaced by sizes."""
    if depth > 12:
        return "<depth limit>"
    if value is None or isinstance(value, (bool, int, float)):
        return value
    if isinstance(value, str):
        if value.startswith("data:") and ";base64," in value[:120]:
            return f"<{value[5:value.find(';')]}, {len(value)} chars>"
        if len(value) > MAX_STRING:
            value = value[:MAX_STRING] + f"…[{len(value) - MAX_STRING} more chars]"
        return _redact(value)
    if isinstance(value, (bytes, bytearray)):
        return f"<{len(value)} bytes>"
    if isinstance(value, dict):
        return {str(k): "<redacted>" if _sensitive(str(k)) else _clean(v, depth + 1)
                for k, v in value.items()}
    if isinstance(value, (list, tuple, set)):
        return [_clean(v, depth + 1) for v in value]
    if hasattr(value, "model_dump"):
        try:
            return _clean(value.model_dump(mode="json"), depth + 1)
        except Exception:
            pass
    if hasattr(value, "__dict__"):
        try:
            return _clean({k: v for k, v in vars(value).items() if not str(k).startswith("_")},
                          depth + 1)
        except Exception:
            pass
    return _redact(str(value)[:MAX_STRING])


def _digest(value: Any) -> str:
    raw = json.dumps(value, sort_keys=True, ensure_ascii=False, default=str)
    return hashlib.blake2b(raw.encode("utf-8", "replace"), digest_size=8).hexdigest()


def _get(obj: Any, key: str) -> Any:
    if isinstance(obj, dict):
        return obj.get(key)
    return getattr(obj, key, None)


def _short(value: Any, sid: str) -> str:
    """Hermes ids repeat the session id (``<sid>:<sid>:d6c3f5ec:api:1``): drop those prefixes."""
    value = str(value or "")
    while sid and value.startswith(sid + ":"):
        value = value[len(sid) + 1:]
    return value


def _emit(ev: str, kw: dict[str, Any], **fields: Any) -> None:
    sid = kw.get("session_id") or ""
    task = kw.get("task_id") or ""
    line = {"v": 1, "t": round(time.time(), 3), "ev": ev, "sid": sid,
            "turn": _short(kw.get("turn_id"), sid), "req": _short(kw.get("api_request_id"), sid),
            "task": None if task == sid else task}
    line.update(fields)
    line = {k: v for k, v in line.items() if v is not None}
    data = (json.dumps(line, ensure_ascii=False, default=str) + "\n").encode("utf-8", "replace")
    from plugins.plugin_storage import plugin_data_dir
    folder = plugin_data_dir(NAME)
    path = folder / "events.jsonl"
    with _write_lock:
        try:
            os.chmod(folder, 0o700)
            if path.stat().st_size + len(data) > ROTATE_BYTES:
                os.replace(path, folder / "events.1.jsonl")
        except FileNotFoundError:
            pass
        # One O_APPEND write per line, so the ACP process and the gateway can share the file.
        fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        try:
            os.write(fd, data)
        finally:
            os.close(fd)


def _fail_open(fn):
    def hook(**kw: Any) -> None:
        try:
            fn(kw)
        except Exception:
            logger.debug("api-trace: %s failed", fn.__name__, exc_info=True)
        return None
    hook.__name__ = fn.__name__
    return hook


@_fail_open
def _turn_start(kw: dict[str, Any]) -> None:
    _emit("turn_start", kw, user=_clean(kw.get("user_message")), model=kw.get("model"),
          platform=kw.get("platform") or None, first=kw.get("is_first_turn"),
          parent=kw.get("parent_session_id") or None,
          history=len(kw.get("conversation_history") or []))


@_fail_open
def _turn_end(kw: dict[str, Any]) -> None:
    _emit("turn_end", kw, answer=_clean(kw.get("assistant_response")))


def _tool_defs(request: Any) -> list[dict[str, Any]] | None:
    """The tools of the request body: name, description and parameters of each."""
    body = request.get("body") if isinstance(request, dict) else None
    tools = body.get("tools") if isinstance(body, dict) else None
    if not isinstance(tools, list):
        return None
    defs = []
    for tool in tools:
        fn = _get(tool, "function") or tool
        name = _get(fn, "name")
        if isinstance(name, str):
            defs.append({"name": name, "description": _get(fn, "description"),
                         "parameters": _get(fn, "parameters") or _get(fn, "input_schema")})
    return defs or None


def _tool_names(request: Any) -> list[str] | None:
    defs = _tool_defs(request)
    return [d["name"] for d in defs] if defs else None


@_fail_open
def _api_req(kw: dict[str, Any]) -> None:
    sid = kw.get("session_id") or ""
    messages = list(kw.get("request_messages") or [])
    system = kw.get("system_prompt") or None
    hashes = [_digest(m) for m in messages]
    sys_hash = _digest(system) if system else None
    names = _tool_names(kw.get("request"))
    tools_hash = _digest(names) if names else None
    with _state_lock:
        state = _sessions.pop(sid, None) or {"hashes": [], "sys": None, "tools": None}
        _sessions[sid] = state
        while len(_sessions) > MAX_SESSIONS:
            _sessions.popitem(last=False)
        previous = state["hashes"]
        base = 0
        while base < min(len(previous), len(hashes)) and previous[base] == hashes[base]:
            base += 1
        sys_changed = sys_hash != state["sys"]
        tools_changed = tools_hash is not None and tools_hash != state["tools"]
        state.update(hashes=hashes, sys=sys_hash, tools=tools_hash or state["tools"])
    new = []
    for message in messages[base:]:
        if system and _get(message, "role") == "system" and _get(message, "content") == system:
            new.append({"role": "system", "sys_ref": sys_hash})
        else:
            new.append(_clean(message))
    started = kw.get("started_at")
    _emit("api_req", kw, model=kw.get("model"), provider=kw.get("provider"),
          base_url=_redact(kw.get("base_url") or "") or None, api_mode=kw.get("api_mode"),
          n=kw.get("api_call_count"), retry=kw.get("retry_count") or None,
          msgs=kw.get("message_count"), tools=kw.get("tool_count"),
          approx_tokens=kw.get("approx_input_tokens"), chars=kw.get("request_char_count"),
          max_tokens=kw.get("max_tokens"),
          started=round(started, 3) if isinstance(started, (int, float)) else None,
          sys_hash=sys_hash, sys=_clean(system) if system and sys_changed else None,
          tool_names=names if tools_changed else None,
          tool_defs=_clean(_tool_defs(kw.get("request"))) if tools_changed else None, base=base, new=new)


@_fail_open
def _api_res(kw: dict[str, Any]) -> None:
    message = kw.get("assistant_message")
    reasoning = None
    for key in ("reasoning_content", "reasoning"):
        value = _get(message, key)
        if isinstance(value, str) and value:
            reasoning = value
            break
    started, first = kw.get("started_at"), kw.get("first_chunk_at")
    ttfb = round(first - started, 3) if isinstance(first, (int, float)) and isinstance(
        started, (int, float)) else None
    duration = kw.get("api_duration")
    _emit("api_res", kw, duration=round(duration, 3) if isinstance(duration, (int, float)) else None,
          ttfb=ttfb, finish=kw.get("finish_reason"), model=kw.get("response_model"),
          usage=_clean(kw.get("usage")), ctx=kw.get("context_length"), msgs=kw.get("message_count"),
          content=_clean(_get(message, "content")), reasoning=_clean(reasoning),
          tool_calls=_clean(list(_get(message, "tool_calls") or [])) or None)


@_fail_open
def _api_err(kw: dict[str, Any]) -> None:
    duration = kw.get("api_duration")
    _emit("api_err", kw, status=kw.get("status_code"), retry=kw.get("retry_count"),
          max_retries=kw.get("max_retries"), retryable=kw.get("retryable"),
          reason=_clean(kw.get("reason")), error=_clean(kw.get("error")),
          duration=round(duration, 3) if isinstance(duration, (int, float)) else None)


@_fail_open
def _tool_start(kw: dict[str, Any]) -> None:
    _emit("tool_start", kw, name=kw.get("tool_name"), id=kw.get("tool_call_id"),
          args=_clean(kw.get("args")))


@_fail_open
def _tool_end(kw: dict[str, Any]) -> None:
    _emit("tool_end", kw, name=kw.get("tool_name"), id=kw.get("tool_call_id"),
          status=kw.get("status"), ms=kw.get("duration_ms"), result=_clean(kw.get("result")),
          error_type=kw.get("error_type"), error=_clean(kw.get("error_message")))


def register(ctx) -> None:
    global _ctx
    _ctx = ctx
    for name, fn in (("pre_llm_call", _turn_start), ("post_llm_call", _turn_end),
                     ("pre_api_request", _api_req), ("post_api_request", _api_res),
                     ("api_request_error", _api_err), ("pre_tool_call", _tool_start),
                     ("post_tool_call", _tool_end)):
        ctx.register_hook(name, fn)
