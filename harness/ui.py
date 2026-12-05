import os

from prompt_toolkit import PromptSession
from prompt_toolkit.completion import Completer, Completion, WordCompleter
from prompt_toolkit.key_binding import KeyBindings
from prompt_toolkit.formatted_text import ANSI
from prompt_toolkit.output import create_output
from prompt_toolkit.validation import Validator

from harness import statusbar
from harness.config import LEVELS
from harness.render import console
from harness.tools import MODES

# ── Input ────────────────────────────────────────────────────────────────────
COMMANDS = ["/exit", "/clear", "/continue", "/help", "/think", "/permissions",
            "/subagents", "/save", "/resume", "/sessions", "/export", "/import"]


class CommandCompleter(Completer):
    """Complete commands; /think and /permissions also complete their argument."""

    def get_completions(self, document, event):
        text = document.text_before_cursor
        if text.startswith("/subagents "):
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


def _common_prefix(names):
    return os.path.commonprefix(names)


class PathCompleter(Completer):
    """Tab-completion for files and folders.

    - Tab with a partial filename inserts the longest prefix shared by all
      matches (so "re" completes to "read" when readme.md/records/ both
      match), then a second Tab opens the menu to pick with ↑↓.
    - Directories get a trailing slash and completing one lets you keep
      tabbing into them.
    """

    def get_completions(self, document, event):
        text = document.text_before_cursor
        # Complete the last word only; command lines are handled above.
        if text.startswith("/"):
            return
        fragment = text.rsplit(" ", 1)[-1]

        # Split into dir part (already typed path) and name prefix.
        dirname, prefix = os.path.split(fragment)
        base = dirname or "."
        if not os.path.isdir(base):
            return

        try:
            entries = sorted(os.scandir(base), key=lambda e: (not e.is_dir(), e.name.lower()))
        except OSError:
            return

        matches = []
        for entry in entries:
            if entry.name.startswith(prefix):
                is_dir = entry.is_dir()
                matches.append((entry.name + ("/" if is_dir else ""), is_dir))

        if not matches:
            return

        names = [m[0] for m in matches]
        common = _common_prefix(names)
        # Several matches still share letters beyond what was typed:
        # extend the fragment to that point first (shell-style).
        if len(matches) > 1 and len(common) > len(prefix):
            yield Completion(common, start_position=-len(prefix))
            return

        for name, is_dir in matches:
            yield Completion(
                name,
                start_position=-len(prefix),
                display=name,
                display_meta="dir" if is_dir else "file",
            )


def make_prompt(session):
    """Prompt bar: an accent triangle, your text, command completion.
    Empty input is rejected, so Enter on an empty box does nothing."""
    bar = "\x1b[35m▸\x1b[0m "  # purple play-triangle
    while True:
        try:
            # Prompt phase: release the scroll region. prompt_toolkit's diff
            # renderer walks the cursor with relative moves based on its own
            # screen model — with a region active, its (CPR-racy) first
            # render walks into the region bottom and scrolls the transcript
            # away. With full margins it behaves like in any normal REPL.
            # The bar line is protected from pt's erases by the healing
            # wrapper installed in make_session.
            statusbar.pause()
            try:
                return session.prompt(ANSI(bar))
            finally:
                statusbar.unpause()  # streaming phase: bar line reserved again
        except KeyboardInterrupt:
            # Ctrl+C with typed text clears the line; on an empty box it quits
            if session.app.current_buffer.text.strip():
                console.print()
                continue
            raise


class _ChainedCompleter(Completer):
    """Commands for /-lines, files and folders for everything else."""

    def __init__(self):
        self.commands = CommandCompleter()
        self.paths = PathCompleter()

    def get_completions(self, document, event):
        if document.text_before_cursor.startswith("/"):
            yield from self.commands.get_completions(document, event)
        else:
            yield from self.paths.get_completions(document, event)


def _completion_key_bindings() -> KeyBindings:
    """Tab = open menu (or accept highlighted entry), ↑↓ = scroll.
    Enter keeps its normal meaning (submit the line)."""
    kb = KeyBindings()

    @kb.add("tab")
    def _(event):
        buf = event.app.current_buffer
        if buf.complete_state:
            # Menu already open: accept the highlighted completion.
            buf.apply_completion(buf.complete_state.current_completion)
        else:
            # Open the menu with the first entry highlighted.
            buf.start_completion(select_first=True)

    return kb


def make_session() -> PromptSession:
    """One session for the whole run: this is what makes ↑↓ history work."""
    out = create_output()
    if statusbar.active():
        # prompt_toolkit erases to end-of-screen (\x1b[J) while rendering,
        # which wipes the status-bar line on every keystroke. Its own
        # bottom_toolbar can't help here: it pins itself to the screen
        # bottom by scrolling the transcript up on every render — that felt
        # exactly like /clear. Instead, heal the erases inside the output
        # wrapper: after every erase pt writes, append a bar redraw within
        # the same write (no flash, no extra hook). The scroll region
        # already keeps the line from scrolling; this keeps it from being
        # erased.
        real_write = out.write_raw

        def write_raw_with_bar_healing(data: str) -> None:
            real_write(data)
            if "\x1b[J" in data:
                real_write(statusbar.bar_sequence())

        out.write_raw = write_raw_with_bar_healing
    return PromptSession(
        output=out,
        completer=_ChainedCompleter(),
        key_bindings=_completion_key_bindings(),
        validator=Validator.from_callable(
            lambda s: bool(s.strip()), error_message="", move_cursor_to_end=True
        ),
        validate_while_typing=False,
        # pt's default (8) makes its renderer walk the cursor below the
        # prompt to reserve completion-menu space — every walk that crosses
        # the bottom row scrolls the whole transcript up, which over a
        # session feels like the screen keeps clearing itself. With 0, the
        # menu simply overlays the bottom rows instead of pushing content.
        reserve_space_for_menu=0,
    )
