from prompt_toolkit import PromptSession
from prompt_toolkit.completion import Completer, Completion, WordCompleter
from prompt_toolkit.formatted_text import ANSI
from prompt_toolkit.validation import Validator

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


def make_prompt(session):
    """Prompt bar: an accent triangle, your text, command completion.
    Empty input is rejected, so Enter on an empty box does nothing."""
    bar = "\x1b[35m▸\x1b[0m "  # purple play-triangle
    while True:
        try:
            return session.prompt(ANSI(bar))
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
