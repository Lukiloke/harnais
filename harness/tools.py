import json
import os
import signal
import subprocess

from rich.panel import Panel
from rich.text import Text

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


def run_bash(command: str) -> str:
    """Run a command, return stdout and stderr with the exit code (tail kept).
    The child runs in its own process group so timeout/interrupt can kill it all."""
    proc = subprocess.Popen(command, shell=True, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, errors="replace",
                            start_new_session=True)

    def kill_group():
        try:
            os.killpg(proc.pid, signal.SIGKILL)  # kills grandchildren too
        except ProcessLookupError:
            pass

    try:
        out, err = proc.communicate(timeout=60)
    except subprocess.TimeoutExpired:
        kill_group()
        out, err = proc.communicate()
    except KeyboardInterrupt:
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
    """Ask before running anything not on the safe list."""
    console.print(Panel(Text(command, style="italic " + ACCENT),
                        title="[run?]", title_align="left", border_style="red", padding=(0, 1)))
    try:
        return console.input(f"[{DIM}]run this? [y/N] [/]").strip().lower() in ("y", "yes")
    except EOFError:
        return False
