import os

from prompt_toolkit import PromptSession
from prompt_toolkit.completion import Completer, Completion, WordCompleter
from prompt_toolkit.input import ansi_escape_sequences
from prompt_toolkit.key_binding import KeyBindings
from prompt_toolkit.formatted_text import ANSI
from prompt_toolkit.keys import Keys
from prompt_toolkit.output import create_output
from prompt_toolkit.validation import Validator

# Ctrl+Backspace arrives as \x08, which prompt_toolkit maps to the SAME key
# as plain Backspace (\x7f → ControlH) — indistinguishable downstream, which
# is why binding c-h would eat plain Backspace too. Remap \x08 to an unused
# key before any session is created, then bind word-delete to it (below).
ansi_escape_sequences.ANSI_SEQUENCES["\x08"] = Keys.F24  # unused key: alias for ctrl+backspace

from harness import statusbar, tools
from harness.config import LEVELS
from harness.render import console
from harness.tools import MODES

# ── Input ────────────────────────────────────────────────────────────────────
COMMANDS = ["/exit", "/clear", "/continue", "/help", "/think", "/permissions",
            "/subagents", "/session"]
SESSION_SUBS = ["resume", "export", "import"]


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
        if text.startswith("/session"):
            if " " not in text:
                yield Completion("session", start_position=-len("session"))
                return
            arg = text.split(" ", 1)[1]
            for sub in SESSION_SUBS:
                if sub.startswith(arg):
                    yield Completion(sub, start_position=-len(arg))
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


# Set by make_prompt for the duration of each prompt; read by the Ctrl+C
# key binding (the binding runs inside the live prompt, so it can clear
# the line or interrupt the chat worker without tearing the prompt down —
# that avoids the re-render race a prompt restart would cause).
_cc_state = {"busy": lambda: False, "on_interrupt": None}


def make_prompt(session, busy=None, on_interrupt=None):
    """The pinned prompt bar: an accent triangle, your text, completion.

    Lives on the input row, which is reserved outside the transcript's
    scroll region — nothing the model streams can scroll or overwrite it,
    so it stays visible and fixed while turns run, exactly like the status
    bar. Its color marks the state — purple idle · grey working · red y/n
    question pending.

    Enter on an empty box: rejected while idle, allowed while working
    (answers a pending permission or pumps subagent approvals).
    Ctrl+C (handled inside the running prompt): with text → clear the line;
    on an empty box while working → interrupt the current turn; on an
    empty box while idle → quit.
    """
    if busy is None:
        busy = lambda: False

    def message():
        if tools.pending_permission() is not None:
            return ANSI("\x1b[31m▸\x1b[0m ")  # red: y/n pending (worker waits)
        if busy():
            return ANSI("\x1b[90m▸\x1b[0m ")  # grey: turn running
        return ANSI("\x1b[35m▸\x1b[0m ")      # purple: idle

    def validator_ok(text: str) -> bool:
        return bool(text.strip()) or busy()

    validator = Validator.from_callable(
        validator_ok, error_message="", move_cursor_to_end=True)
    _cc_state["busy"] = busy
    _cc_state["on_interrupt"] = on_interrupt
    # message is a callable: pt re-evaluates it on every render, so the bar
    # recolors itself as the worker state changes. Ctrl+C is handled inside
    # the running prompt (see _cc_state above).
    return session.prompt(message, validator=validator)


def invalidate_prompt(session) -> None:
    """Recolor the bar now (call on state transitions, e.g. a turn ending)
    and re-baseline the scheduler's change detection."""
    global _last_prompt_state
    _last_prompt_state = _prompt_state()
    try:
        if session.app is not None:
            session.app.invalidate()
    except Exception:
        pass  # no live app to invalidate (e.g. shutting down)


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
    """Tab = open menu (or accept highlighted entry), ↑↓ = scroll,
    Ctrl+C = clear line · interrupt worker · quit (when idle+empty).
    Enter keeps its normal meaning (submit the line)."""
    kb = KeyBindings()

    @kb.add("tab")
    def _(event):
        buf = event.app.current_buffer
        completion = buf.complete_state.current_completion if buf.complete_state else None
        if completion is not None:
            # Menu already open with a highlighted entry: accept it.
            buf.apply_completion(completion)
        else:
            # Open the menu with the first entry highlighted.
            buf.start_completion(select_first=True)

    @kb.add(Keys.F24)
    def _(event):
        # Ctrl+Backspace (remapped from \x08 above): delete the word left of
        # the cursor, editor-style. Plain Backspace is untouched.
        buf = event.current_buffer
        pos = buf.document.find_start_of_previous_word(count=event.arg, WORD=False)
        if pos is None:  # no word before the cursor: delete everything
            pos = -buf.cursor_position
        buf.delete_before_cursor(-pos)

    @kb.add("c-delete")
    def _(event):
        # Ctrl+Delete: delete the word right of the cursor (editor-style).
        # pt parses the xterm sequence but ships no default binding.
        buf = event.current_buffer
        pos = buf.document.find_next_word_beginning(count=event.arg)
        if pos is not None:
            buf.delete(pos - buf.cursor_position)

    @kb.add("c-c")
    def _(event):
        buf = event.app.current_buffer
        if buf.text.strip():
            buf.reset()  # Ctrl+C with typed text clears the line
        elif _cc_state["busy"]() and _cc_state["on_interrupt"] is not None:
            _cc_state["on_interrupt"]()  # interrupt the running turn, keep prompting
        else:
            raise KeyboardInterrupt  # empty box while idle: quit

    return kb


def make_output():
    """The Output the prompt session renders with, wrapped so the status bar
    survives prompt_toolkit's end-of-display erases (see below)."""
    out = create_output()
    if statusbar.active():
        _install_write_scheduler()
        # Tell pt the screen is reserved_rows() shorter: its layout, its
        # completion menu and its screen-diff renderer all stay within
        # rows 1..H-1-GAP — the terminal's scroll region already enforces
        # the same bound for everything we print ourselves, so neither the
        # typing prompt nor any pt drawing can enter the gap rows or touch
        # the status bar, however full the screen is.
        from prompt_toolkit.output.base import Size
        real_get_size = out.get_size

        def shorter_size():
            s = real_get_size()
            return Size(rows=max(3, s.rows - statusbar.reserved_rows()),
                        columns=s.columns)

        out.get_size = shorter_size

        # prompt_toolkit erases to end-of-screen (\x1b[J) while rendering,
        # which would wipe the status-bar line on every keystroke. Its own
        # bottom_toolbar can't help here: it pins itself to the screen
        # bottom by scrolling the transcript up on every render — that felt
        # exactly like /clear. Instead, heal the erases inside the output
        # wrapper: after every erase pt writes, append a bar redraw within
        # the same write (no flash, no extra hook). (pt sends all control
        # sequences through write_raw.)
        real_write = out.write_raw

        def write_raw_with_bar_healing(data: str) -> None:
            real_write(data)
            if "\x1b[J" in data:
                real_write(statusbar.bar_sequence())

        out.write_raw = write_raw_with_bar_healing
    return out


_last_prompt_state = None  # (y/n pending, working) at the last render sync


def _prompt_state() -> tuple:
    """What the bar's color is derived from — changes only on transitions
    (turn starts/ends, permission asked/answered), never per streamed chunk."""
    return (tools.pending_permission() is not None, _cc_state["busy"]())


def _install_write_scheduler() -> None:
    """Serialize statusbar's terminal writes with prompt_toolkit's renderer.

    While a prompt is running, every statusbar write is marshaled onto the
    app's event loop: it runs *between* renders (never mid-diff, which
    would corrupt the typed line) and ends parked at the input row — pt's
    virtual origin — so pt's cursor bookkeeping is resynced to (0, 0).

    pt is re-rendered ONLY when the bar's state changes (idle · working ·
    y/n pending) — not per streamed chunk — so the prompt arrow never
    blinks while text is generating."""
    from prompt_toolkit.application import get_app_or_none
    from prompt_toolkit.data_structures import Point

    def schedule(write) -> None:
        app = get_app_or_none()
        if app is None or not app._is_running:
            write()  # no prompt live (between prompts): write straight away
            return

        def run() -> None:
            global _last_prompt_state
            write()
            statusbar.park_cursor(direct=True)
            app.renderer._cursor_pos = Point(x=0, y=0)  # cursor == virtual origin
            state = _prompt_state()
            if state != _last_prompt_state:
                _last_prompt_state = state
                app.invalidate()  # recolor the bar on transitions only

        app.loop.call_soon_threadsafe(run)

    statusbar.set_write_scheduler(schedule)


def make_session(output=None) -> PromptSession:
    """One session for the whole run: this is what makes ↑↓ history work."""
    out = output or make_output()
    return PromptSession(
        output=out,
        completer=_ChainedCompleter(),
        complete_while_typing=False,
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
