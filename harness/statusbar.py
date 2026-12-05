"""Anchored status bar: model · directory · thinking mode, pinned to the
bottom line of the terminal.

Why this works while the model is streaming (and not just between turns):
the bottom line is reserved with a kernel-level ANSI scroll region
(DECSTBM). The terminal refuses to scroll that line, so no matter how much
output arrives — streamed markdown, tool panels, the prompt — it can never
cover the bar. The bar is drawn once at startup and only rewritten when
something may have touched it (after console.clear, on terminal resize,
after config changes); there is no redraw loop, so it adds no flicker and
no cursor traffic during streaming.

Everything here is a no-op when stdout is not a TTY (headless runs, pipes).
"""
import os
import sys
import threading

from harness.config import cfg

_active = False
_lock = threading.Lock()
_last_size: tuple[int, int] | None = None
_last_drawn: str | None = None  # last bar text actually written (dirty check)

_HOME = os.path.expanduser("~")

WHITE_BAR = "\x1b[1;30;107m"  # bold black on bright white

_thread_local = threading.local()


def _write_raw(s: str) -> None:
    """Write straight to the real stdout. Must never go through sys.stdout:
    rich Live swaps sys.stdout for a FileProxy that routes writes back into
    console.print, which would re-enter repaint and self-deadlock."""
    out = sys.__stdout__
    if out is None:
        return
    try:
        out.write(s)
        out.flush()
    except (OSError, ValueError):
        pass  # terminal went away mid-run


def bar_sequence() -> str:
    """ANSI sequence that draws the bar, for embedding in other writers
    (e.g. healing prompt_toolkit's erases within the same write)."""
    if not _active:
        return ""
    cols, rows = _term_size()
    text = _text()[:cols].ljust(cols)
    return f"\x1b7\x1b[{rows};1H{WHITE_BAR}{text}\x1b[0m\x1b8"


def repaint() -> None:
    """Redraw the bar on the reserved line. Always writes: prompt_toolkit
    erases to end-of-display while rendering, so a 'content unchanged'
    check would wrongly skip redrawing after such an erase. The write is
    ~100 bytes, safe to repeat at streaming refresh rates."""
    global _last_drawn, _last_size
    if not _active:
        return
    # re-entrancy guard: our write path can trigger console.print (e.g. a
    # FileProxy flush); never recurse.
    if getattr(_thread_local, "in_repaint", False):
        return
    _thread_local.in_repaint = True
    try:
        cols, rows = _term_size()
        text = _text()[:cols].ljust(cols)
        with _lock:
            # save cursor · go to the bar line · draw · restore cursor
            _write_raw(f"\x1b7\x1b[{rows};1H{WHITE_BAR}{text}\x1b[0m\x1b8")
        _last_drawn = text
        _last_size = (cols, rows)
    finally:
        _thread_local.in_repaint = False


def _term_size() -> tuple[int, int]:
    """(columns, rows) of the controlling terminal."""
    try:
        cols, rows = os.get_terminal_size(sys.stdout.fileno())
    except (OSError, ValueError, AttributeError):
        return 80, 24
    return cols, rows


def active() -> bool:
    return _active


def toolbar_text() -> str:
    """Bar content for prompt_toolkit's bottom_toolbar (prompt phase)."""
    return _text()


def _text() -> str:
    """Bar content: model · directory · thinking level."""
    thinking = cfg.get("thinking_level") or "off"
    cwd = os.getcwd()
    if cwd.startswith(_HOME):
        cwd = "~" + cwd[len(_HOME):]
    return f" {cfg.get('model', '?')}  ·  {cwd}  ·  thinking: {thinking} "


def _write_region(rows: int) -> None:
    # DECSTBM homes the cursor on virtually every terminal — save/restore
    # around it, or the next print starts at the top of the screen and
    # overwrites the whole transcript (looks exactly like /clear).
    _write_raw(f"\x1b7\x1b[1;{rows - 1}r\x1b8")  # scroll region: rows 1..H-1


def enable() -> None:
    """Reserve the bottom line and draw the bar. Call once, in interactive
    mode, before the REPL loop starts."""
    global _active, _last_size, _last_drawn
    if not sys.stdout.isatty() or os.environ.get("TERM") == "dumb":
        return
    cols, rows = _term_size()
    if rows < 4:
        return  # too small to reserve a line sensibly
    with _lock:
        _write_region(rows)
    _active = True
    _last_size = (cols, rows)
    _last_drawn = None
    repaint()


def disable() -> None:
    """Release the scroll region so the terminal behaves normally on exit."""
    global _active, _last_drawn
    if not _active:
        return
    _active = False
    _last_drawn = None
    with _lock:
        cols, rows = _term_size()
        _write_raw(f"\x1b[{rows};1H\x1b[r\n")  # below region, then reset


def pause() -> None:
    """Release the scroll region for the prompt phase: prompt_toolkit's diff
    renderer walks the cursor with relative moves and is incompatible with
    an active region (its CPR-racy first render scrolls the transcript
    away). With full margins it behaves like in any normal REPL."""
    if not _active:
        return
    with _lock:
        _write_raw("\x1b7\x1b[r\x1b8")  # reset margins, keep cursor in place


def unpause() -> None:
    """Re-reserve the bottom line after the prompt phase and redraw the
    bar (prompt_toolkit's exit erase may have wiped it)."""
    global _last_size
    if not _active:
        return
    cols, rows = _term_size()
    if rows < 4:
        disable()
        return
    with _lock:
        _write_region(rows)
    _last_size = (cols, rows)
    repaint()


def sync() -> None:
    """Re-check the terminal size (cheap; call between turns). After a
    resize, re-reserve the region and redraw the bar."""
    global _last_size
    if not _active:
        return
    cols, rows = _term_size()
    if (cols, rows) == _last_size:
        return
    if rows < 4:
        disable()
        return
    with _lock:
        _write_region(rows)
    _last_size = (cols, rows)
    repaint()


def invalidate() -> None:
    """Mark the bar as possibly erased (e.g. console.clear() wiped the
    screen): force the next repaint to actually write."""
    global _last_drawn
    with _lock:
        _last_drawn = None
