"""Session persistence: autosave, resume, export, import.

The whole live state of an interactive session is the `messages` list plus a
few settings. A session file is that, versioned, written atomically so a
crash never leaves a truncated file. Loading sanitizes: the message tail may
be mid-turn (assistant tool_calls without their tool results — rejected by
every OpenAI-compatible API), so anything incomplete is repaired or trimmed
before the context is ever sent.

Subagents are live threads and deliberately not serialized; they end with the
process. Permissions and thinking level travel with the file.
"""
import json
import os
import re
import tempfile
import time

VERSION = 1
DIR = os.path.join(os.path.expanduser("~"), ".harnais", "sessions")
CURRENT = "current.json"           # autosave target, overwritten every turn
MAX_FILE_BYTES = 50 * 1024 * 1024  # an import is data, but not that much data

_warned = False


def _warn(msg: str) -> None:
    """Persistence must never break the REPL: report once, keep going."""
    global _warned
    if not _warned:
        from harness.render import DIM, console
        console.print(f"[{DIM}]· session persistence: {msg}[/]")
        _warned = True


def _dir() -> str:
    os.makedirs(DIR, exist_ok=True)
    return DIR


def sanitize(messages: list) -> list:
    """Return a valid OpenAI message list from arbitrary parsed JSON.

    - drops anything that is not a dict or has no usable role/content
    - an assistant message with tool_calls is kept only if every call id is
      answered by a following tool message; otherwise its text (if any) is
      kept as a plain assistant message and the orphans are dropped
    - always returns at least one message
    """
    out: list = []
    i = 0
    while i < len(messages):
        m = messages[i]
        if not isinstance(m, dict):
            i += 1
            continue
        role = m.get("role")
        content = m.get("content")
        if role == "assistant" and isinstance(m.get("tool_calls"), list):
            ids = [tc.get("id") for tc in m["tool_calls"]
                   if isinstance(tc, dict) and isinstance(tc.get("id"), str)]
            j = i + 1
            answered: set[str] = set()
            while j < len(messages) and isinstance(messages[j], dict) \
                    and messages[j].get("role") == "tool":
                answered.add(messages[j].get("tool_call_id"))
                j += 1
            if ids and all(t in answered for t in ids):
                out.append(m)
                out.extend(messages[i + 1:j])
            elif isinstance(content, str) and content.strip():
                out.append({"role": "assistant", "content": content})
            i = j
            continue
        if role in ("user", "assistant") and isinstance(content, str) and content:
            out.append({"role": role, "content": content})
        i += 1
    return out or [{"role": "user", "content": "(restored session)"}]


def _validate(raw: bytes) -> list:
    """Parse and validate a session file. Raises ValueError with a reason."""
    if len(raw) > MAX_FILE_BYTES:
        raise ValueError("file too large to be a session")
    try:
        data = json.loads(raw)
    except (json.JSONDecodeError, UnicodeDecodeError) as e:
        raise ValueError(f"not valid JSON: {e}") from None
    if not isinstance(data, dict) or data.get("version") != VERSION:
        raise ValueError("unknown or missing session version")
    msgs = data.get("messages")
    if not isinstance(msgs, list):
        raise ValueError("'messages' is not a list")
    return msgs


def save(messages: list, name: str = CURRENT, settings: dict | None = None) -> str | None:
    """Atomically write messages to DIR/name. Returns the path or None."""
    path = os.path.join(_dir(), name)
    payload = {
        "version": VERSION,
        "saved_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "settings": settings or {},
        "messages": messages,
    }
    try:
        fd, tmp = tempfile.mkstemp(dir=DIR, prefix=".tmp-", suffix=".json")
        try:
            with os.fdopen(fd, "w") as f:
                json.dump(payload, f, ensure_ascii=False)
            os.replace(tmp, path)  # atomic: readers see old or new, never partial
        except BaseException:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise
        return path
    except OSError as e:
        _warn(f"could not save ({e})")
        return None


def load(path: str, settings_out: dict | None = None) -> list:
    """Load and sanitize a session file. Raises ValueError with a reason."""
    from harness.provider import SYSTEM  # deferred: provider pulls the client
    try:
        with open(path, "rb") as f:
            raw = f.read(MAX_FILE_BYTES + 1)
    except OSError as e:
        raise ValueError(f"cannot read file: {e}") from None
    msgs = _validate(raw)
    if settings_out is not None:
        try:
            settings_out.update(json.loads(raw).get("settings") or {})
        except (json.JSONDecodeError, UnicodeDecodeError):
            pass
    clean = sanitize(msgs)
    # The stored system prompt may predate the current one — always ours.
    if clean and clean[0].get("role") == "system":
        clean[0]["content"] = SYSTEM
    else:
        clean.insert(0, {"role": "system", "content": SYSTEM})
    return clean


def list_sessions() -> list[tuple[float, str]]:
    """Saved sessions newest-first: (mtime, filename). Tolerates a missing dir."""
    try:
        names = os.listdir(DIR)
    except OSError:
        return []
    out = []
    for n in names:
        if not n.endswith(".json") or n.startswith(".tmp-"):
            continue
        try:
            out.append((os.stat(os.path.join(DIR, n)).st_mtime, n))
        except OSError:
            continue
    return sorted(out, reverse=True)


def named(name: str) -> str:
    """Turn user input into a safe filename (used by /save)."""
    slug = re.sub(r"[^A-Za-z0-9_-]+", "-", name.strip()).strip("-").lower()
    return (slug or time.strftime("%Y%m%d-%H%M%S")) + ".json"
