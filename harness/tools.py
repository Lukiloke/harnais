import json
import os
import signal
import subprocess
import threading

from rich.panel import Panel
from rich.text import Text

from harness import statusbar
from harness.render import ACCENT, DIM, console

# ── Tool loop ────────────────────────────────────────────────────────────────
def parse_tool_args(raw: str) -> tuple[dict, str | None]:
    """Parse a tool-call arguments JSON string. Returns (args, error) —
    exactly one of the two is usable."""
    try:
        args = json.loads(raw)
        if not isinstance(args, dict):
            raise TypeError("not an object")
        return args, None
    except (json.JSONDecodeError, TypeError) as e:
        return {}, f"(bad tool arguments: {e})"


def dispatch_tool(name: str, args: dict, run_command) -> tuple[str, str]:
    """Run one tool call and return (command, output).

    Subagent tools are handled centrally; everything else is bash, with the
    caller supplying `run_command` so each context (interactive y/n, headless
    deny, subagent pause-and-ask) keeps its own permission policy.
    """
    if name in ("spawn_subagent", "subagent_status"):
        from harness import subagents  # deferred: subagents imports this module
        return name, subagents.handle_tool(name, args)
    command = args.get("command", "")
    return command, run_command(command)


def run_bash(command: str, interrupt: threading.Event | None = None) -> str:
    """Run a command, return stdout and stderr with the exit code (tail kept).
    The child runs in its own process group so timeout/interrupt can kill it all.
    With `interrupt` (chat worker), the wait polls the event so a Ctrl+C on
    the main prompt can kill a running command mid-flight."""
    proc = subprocess.Popen(command, shell=True, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, errors="replace",
                            start_new_session=True)

    def kill_group():
        try:
            os.killpg(proc.pid, signal.SIGKILL)  # kills grandchildren too
        except ProcessLookupError:
            pass

    try:
        if interrupt is None:
            out, err = proc.communicate(timeout=60)
        else:
            waited = 0.0
            while True:
                try:
                    out, err = proc.communicate(timeout=0.25)
                    break
                except subprocess.TimeoutExpired:
                    if interrupt.is_set():
                        kill_group()
                        proc.communicate()
                        raise KeyboardInterrupt  # caller reports the interruption
                    waited += 0.25
                    if waited >= 60:
                        kill_group()
                        out, err = proc.communicate()
                        break
    except subprocess.TimeoutExpired:
        kill_group()
        out, err = proc.communicate()
    except KeyboardInterrupt:
        # Ctrl+C kills the command, then aborts the whole turn: re-raise so
        # chat()'s tool-loop handler ends the turn with context intact.
        kill_group()
        proc.communicate()
        raise
    text = "\n".join(filter(None, [(out or "").strip(),
                                   ("[stderr] " + err.strip()) if (err or "").strip() else ""]))
    text = text.strip() or "(no output)"
    if proc.returncode:
        text += f"\n[exit code: {proc.returncode}]"
    if len(text) > 4000:
        text = f"...[truncated, showing last 4000 of {len(text)} chars]\n" + text[-4000:]
    return text


# /permissions modes:
#   "allow"    — only SAFE_PREFIXES run free, anything else needs a y/n (default)
#   "excluded" — commands in EXCLUDED_PREFIXES are risky and need a y/n, the rest run free
#   "override" — everything is allowed, no prompts
MODES = ("allow", "excluded", "override")


def _load_mode() -> str:
    """Restore the persisted permission mode from config.json (default: allow)."""
    try:
        with open("config.json") as f:
            m = json.load(f).get("permissions", "allow")
        return m if m in MODES else "allow"
    except (OSError, json.JSONDecodeError):
        return "allow"


def save_mode() -> None:
    """Persist the current permission mode to config.json."""
    try:
        with open("config.json") as f:
            cfg = json.load(f)
    except (OSError, json.JSONDecodeError):
        cfg = {}
    cfg["permissions"] = mode
    with open("config.json", "w") as f:
        json.dump(cfg, f, indent=4)
        f.write("\n")


mode = _load_mode()

SAFE_PREFIXES = ("ls", "cat", "pwd", "echo", "grep", "find", "head", "tail",
                 "wc", "which", "date", "git status", "git log", "git diff", "git show")

# Risky commands: always require approval in "excluded" mode.
EXCLUDED_PREFIXES = ("rm", "mv", "dd", "mkfs", "shutdown", "reboot", "chmod", "chown",
                     "git push", "git reset", "git clean", "curl", "wget", "sudo")


def approved(command: str) -> bool:
    """True if the command may run without asking in the current mode."""
    if mode == "override":
        return True
    if mode == "excluded":
        return not command.startswith(EXCLUDED_PREFIXES)
    return command.startswith(SAFE_PREFIXES)


def confirm(command: str) -> bool:
    """Ask before running anything not on the safe list. Only used when no
    pinned prompt is active (direct chat() calls); the interactive worker
    path goes through request_permission() instead."""
    console.print(Panel(Text(command, style="italic " + ACCENT),
                        title="[run?]", title_align="left", border_style="red", padding=(0, 1)))
    try:
        return console.input(f"[{DIM}]run this? [y/N] [/]").strip().lower() in ("y", "yes")
    except (EOFError, KeyboardInterrupt):
        # Ctrl+C here declines just this command; the turn keeps going.
        return False


# ── Queued permission requests (chat worker → main prompt) ─────────────
# The chat worker can't read stdin (the pinned prompt owns the terminal),
# so a y/n question is parked here and answered on the main prompt.

class PermissionRequest:
    """One command waiting for a y/n answer on the main prompt."""

    def __init__(self, command: str):
        self.command = command
        self.granted = False
        self.event = threading.Event()


_pending: PermissionRequest | None = None
_pending_lock = threading.Lock()


def request_permission(command: str, interrupt: threading.Event | None = None) -> bool:
    """Worker side: show the command and block until the main prompt answers."""
    global _pending
    from prompt_toolkit.application import get_app_or_none  # noqa: deferred import
    app = get_app_or_none()
    if app is None or not getattr(app, "_is_running", False):
        return confirm(command)
    req = PermissionRequest(command)
    with _pending_lock:
        _pending = req
    # one-line ask on the status row above the prompt: a transcript insert
    # here would desync the live streaming frame. The answer arrives as the
    # next y/n input on the pinned prompt.
    statusbar.note_write(f"? run: {command[:70]}  [y/N]")
    while not req.event.wait(0.25):
        if interrupt is not None and interrupt.is_set():
            break  # the turn was interrupted: this counts as a denial
    with _pending_lock:
        if _pending is req:
            _pending = None
    return req.granted


def pending_permission() -> PermissionRequest | None:
    """Main-thread side: the request currently waiting for a y/n, if any."""
    with _pending_lock:
        return _pending


def answer_permission(req: PermissionRequest, yes: bool) -> None:
    """Main-thread side: grant or deny a waiting request."""
    req.granted = yes
    req.event.set()
