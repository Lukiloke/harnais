from prompt_toolkit import PromptSession
from prompt_toolkit.completion import Completer, Completion, WordCompleter
from prompt_toolkit.formatted_text import ANSI, FormattedText
from prompt_toolkit.validation import Validator

from harness import subagents
from harness.config import LEVELS
from harness.render import console
from harness.tools import MODES

# ── Input ────────────────────────────────────────────────────────────────────
COMMANDS = ["/exit", "/clear", "/continue", "/help", "/think", "/permissions",
            "/subagents"]


class CommandCompleter(Completer):
    """Complete commands; /think and /permissions also complete their argument."""

    def get_completions(self, document, event):
        text = document.text_before_cursor
        if text.startswith("/subagents") and text.startswith("/subagents "):
            arg = text.split(" ", 1)[1]
            for mode in ("perm", *MODES):
                if mode.startswith(arg):
                    yield Completion(mode, start_position=-len(arg))
            return
        if (text.startswith("/think") or text.startswith("/permissions")) and " " in text:
            arg = text.split(" ", 1)[1]
            for level in (LEVELS if text.startswith("/think") else MODES):
                if level.startswith(arg):
                    yield Completion(level, start_position=-len(arg))
        else:
            yield from WordCompleter(COMMANDS, sentence=True).get_completions(document, event)


def _status_band():
    """Persistent band at the bottom: model, permissions, folder, subagents."""
    import os
    import shutil

    from harness.config import LEVELS, cfg
    from harness.tools import mode as main_mode

    bg = "bg:#241b35 fg:#cfc3e6"       # dark purple band, soft lilac text
    wait = "bg:#4a1420 fg:#ff9d9d bold"
    home = os.path.expanduser("~")
    cwd = os.getcwd().replace(home, "~", 1)
    width = shutil.get_terminal_size().columns

    marks = {"running": "▸", "waiting": "⏸", "done": "✓", "error": "✗"}
    agents = ""
    for a in subagents.AGENTS.values():
        agents += f" {marks[a.status]} {a.name}"
        if a.status not in ("done", "error"):
            agents += f":{a.status}"
    hint = "  ⏸ approval needed — press Enter, then answer" if subagents.waiting_any() else ""

    # drop-from-the-right priority: hint > subagents > model/perms > folder
    left = f" {cfg['model']} │ perms:{main_mode} │ think:{cfg.get('thinking_level') or 'off'}"
    if subagents.DEFAULT_MODE != main_mode:
        left += f" │ sub:{subagents.DEFAULT_MODE}"
    text = left
    room = width - len(left) - len(hint)
    room = width - len(left) - len(hint)
    if agents and room > len(agents) + 3:
        text += " │" + agents
    text += hint
    room = width - len(text) - 3
    if room > 0:
        if len(cwd) > room:
            cwd = ("…" + cwd[-(room - 1):]) if room > 2 else "…"
        text += f" │ {cwd}"
    text = text[:width].ljust(width)
    return FormattedText([(wait if subagents.waiting_any() else bg, text)])


def make_prompt(session):
    """Prompt bar: an accent triangle, your text, command completion.
    Empty input is rejected, so Enter on an empty box does nothing."""
    bar = "\x1b[35m▸\x1b[0m "  # purple play-triangle
    while True:
        try:
            return session.prompt(ANSI(bar), bottom_toolbar=_status_band)
        except KeyboardInterrupt:
            # Ctrl+C with typed text clears the line; on an empty box it quits
            if session.app.current_buffer.text.strip():
                console.print()
                continue
            raise


def make_session() -> PromptSession:
    """One session for the whole run: this is what makes ↑↓ history work."""
    return PromptSession(
        completer=CommandCompleter(),
        validator=Validator.from_callable(
            lambda s: bool(s.strip()), error_message="", move_cursor_to_end=True
        ),
        validate_while_typing=False,
    )
