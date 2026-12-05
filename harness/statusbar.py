"""Anchored status bar + anchored input row: the bottom of the terminal is
reserved with a kernel-level ANSI scroll region (DECSTBM).

Layout (rows, top to bottom):
    1 .. H-1-GAP-INPUT   scroll region — the transcript (scrolls)
    H-3                  the input row — prompt_toolkit draws the prompt here
    H-2, H-1             blank gap rows
    H                    the status bar

Because the terminal refuses to scroll reserved rows, nothing that flows
through the region — streamed markdown, tool panels, notes — can ever
cover the input row, the gap or the bar. That makes the typing prompt
*independent and anchored* like the bar itself: it stays visible and at
the same row while the model is working, and text typed during streaming
is rendered in place by prompt_toolkit (which redraws only on keystrokes —
there is no redraw loop and no cursor-position traffic during streaming).

All harness output goes through region_write(): it positions the cursor on
the region's bottom row, writes, and parks the cursor back on the input
row. Every writer positions absolutely, so prompt_toolkit's own redraws
(keystrokes) interleave safely from any thread. rich's Live view fits the
protocol too: a refresh chunk erases and rewrites exactly its own frame,
whose last line sits on the region bottom row — no drift, no ghosts.

Everything here is a no-op when stdout is not a TTY (headless runs, pipes).
"""
import os
import sys
import threading
from typing import Callable

from harness.config import cfg

GAP_ROWS = 2        # blank rows kept between the input row and the bar
INPUT_ROWS = 1      # rows reserved for the typing prompt (below the region)
SEPARATE_GAP = 2    # blank rows between the generation zone and the input row;
                    # they double as status lines (queued notes / committed line)

_active = False
_lock = threading.Lock()
_last_size: tuple[int, int] | None = None
_last_drawn: str | None = None  # last bar text actually written (dirty check)

# Set by the UI: serializes terminal writes with prompt_toolkit's renderer
# (see set_write_scheduler).
_scheduler = None

# Next row (1-indexed) that region_write should start writing at — one
# below the last transcript line, capped at the region bottom.
_content_row = 1
# Bottom row of the live streaming view while one is on screen (None = none).
_frame_bottom: int | None = None
_frame_mode = False  # True while a rich Live view owns region_write

_HOME = os.path.expanduser("~")

WHITE_BAR = "\x1b[1;30;107m"  # bold black on bright white

_thread_local = threading.local()


def reserved_rows() -> int:
    """Rows below prompt_toolkit's area (gap + bar). Its screen is this much
    shorter, so its bottom row — where the prompt is drawn — is the input row."""
    return GAP_ROWS + 1


def content_reserved_rows() -> int:
    """Rows below the transcript region (separation gap + input row + gap + bar)."""
    return GAP_ROWS + INPUT_ROWS + SEPARATE_GAP + 1


def _notes_row(rows: int) -> int:
    """Status line (queued prompts, y/n asks): directly under the generation zone."""
    return rows - 3 - GAP_ROWS  # input row - 2


def _commit_row(rows: int) -> int:
    """Status line showing the just-committed message while it runs."""
    return rows - 2 - GAP_ROWS  # input row - 1


def _write_raw(s: str) -> None:
    """Write straight to the real stdout. Must never go through sys.stdout:
    that is the harness proxy, which would loop back into region_write."""
    out = sys.__stdout__
    if out is None:
        return
    try:
        out.write(s)
        out.flush()
    except (OSError, ValueError):
        pass  # terminal went away mid-run


def _term_size() -> tuple[int, int]:
    """(columns, rows) of the controlling terminal."""
    try:
        cols, rows = os.get_terminal_size(sys.stdout.fileno())
    except (OSError, ValueError, AttributeError):
        return 80, 24
    return cols, rows


def _region_bottom(rows: int) -> int:
    return rows - 1 - GAP_ROWS - INPUT_ROWS - SEPARATE_GAP


def _input_row(rows: int) -> int:
    return rows - 1 - GAP_ROWS


def active() -> bool:
    return _active


def set_write_scheduler(fn) -> None:
    """Install `fn(callback)`, which runs `callback()` serialized with
    prompt_toolkit's renderer (the UI marshals writes onto the app's event
    loop and re-syncs pt's cursor bookkeeping afterwards). Without it,
    writes go straight to the terminal — fine when no prompt is running."""
    global _scheduler
    _scheduler = fn


def _emit(write: "Callable[[], None]") -> None:
    if _scheduler is not None:
        _scheduler(write)
    else:
        write()


def region_write(text: str) -> None:
    """The one writer for harness output while the bar is active: positions
    the cursor on the transcript's bottom row, writes, and parks the cursor
    on the input row (unless the write is a partial line, e.g. an input()
    prompt — its echo must continue at the cursor). While a rich Live view
    is up, refresh chunks are anchored on the frame's own bottom row, which
    keeps the frame pixel-stable per rich's erase-and-rewrite protocol."""
    global _content_row, _frame_bottom
    if not _active:
        _write_raw(text)
        return
    if not text:
        return
    cols, rows = _term_size()
    r = _region_bottom(rows)
    input_row = _input_row(rows)
    k = text.count("\n")

    def write() -> None:
        global _content_row, _frame_bottom
        with _lock:
            if _frame_mode:
                u = text.count("\x1b[1A")  # position_cursor ups = old height - 1
                anchor = _frame_bottom if _frame_bottom is not None else min(_content_row, r)
                _write_raw(f"\x1b[{anchor};1H" + text)
                _frame_bottom = max(1, min(anchor + k - u, r))
                _content_row = min(_frame_bottom + 1, r)
            else:
                anchor = min(_content_row, r)
                _write_raw(f"\x1b[{anchor};1H" + text)
                _content_row = min(_content_row + k, r)
            if k and not _frame_mode:
                _write_raw(f"\x1b[{input_row};1H")  # park on the input row

    _emit(write)


def set_frame_mode(on: bool) -> None:
    """Mark the region_write stream as a rich Live view (while one streams)."""
    global _frame_mode, _frame_bottom
    _frame_mode = on
    if on:
        _frame_bottom = None  # first chunk anchors at the transcript bottom


def erase_frame(height: int) -> None:
    """Erase the live view's frame (height rows ending at its bottom row)
    once streaming is done; the final answer is printed in its place."""
    global _frame_bottom, _content_row
    if not _active or height <= 0 or _frame_bottom is None:
        return
    cols, rows = _term_size()
    top = max(1, _frame_bottom - height + 1)

    def write() -> None:
        global _content_row, _frame_bottom
        with _lock:
            _write_raw(f"\x1b[{top};1H\x1b[2K" + "\x1b[1B\x1b[2K" * (height - 1))
            _write_raw(f"\x1b[{_input_row(rows)};1H")
        _content_row = top
        _frame_bottom = None

    _emit(write)


def _write_status_line(row: int, text: str) -> None:
    """One ephemeral status line between the generation zone and the prompt
    (queued notes, the committed message). Cleared and rewritten in place;
    never scrolled, so the live frame above is never disturbed."""
    cols, rows = _term_size()
    seq = f"\x1b[{row};1H\x1b[2K\x1b[90m{text[:cols - 1]}\x1b[0m"
    _emit(lambda: _write_raw(seq + f"\x1b[{_input_row(rows)};1H"))


def clear_gap_rows() -> None:
    """Erase both status lines (called when their content enters the transcript)."""
    cols, rows = _term_size()
    seq = f"\x1b[{_notes_row(rows)};1H\x1b[2K\x1b[{_commit_row(rows)};1H\x1b[2K"
    _emit(lambda: _write_raw(seq + f"\x1b[{_input_row(rows)};1H"))


def note_write(text: str) -> None:
    """Transient note (queued prompts, y/n asks) on the notes row."""
    _write_status_line(_notes_row(_term_size()[1]), text)


def commit_input_line(text: str) -> None:
    """The prompt just exited with submitted text.

    While a response is streaming, the committed message is shown on its
    status row — nothing is inserted into the scrolling transcript (that
    would desync the live frame and duplicate answer parts). When idle, the
    message is written straight into the transcript at the content position.
    Either way the input row is cleared for the next prompt."""
    cols, rows = _term_size()
    input_row = _input_row(rows)
    if _frame_mode:
        _write_status_line(_commit_row(rows), "▸ " + text)
        return

    def write() -> None:
        global _content_row
        with _lock:
            anchor = min(_content_row, _region_bottom(rows))
            _write_raw(f"\x1b[{anchor};1H▸ {text}\n")
            _write_raw(f"\x1b[{input_row};1H\x1b[2K")
            _write_raw(f"\x1b[{input_row};1H")
        _content_row = min(_content_row + 1, _region_bottom(rows))

    _emit(write)


def park_cursor(direct: bool = False) -> None:
    """Put the cursor on the input row, where prompt_toolkit draws the
    prompt (cheap, idempotent — call before every prompt). `direct=True`
    bypasses the write scheduler (used inside the scheduler callback)."""
    if not _active:
        return
    cols, rows = _term_size()
    seq = f"\x1b[{_input_row(rows)};1H"
    if direct:
        _write_raw(seq)
    else:
        _emit(lambda: _write_raw(seq))


def after_interactive_line() -> None:
    """An interactive read (y/n, picker) just finished; its echo consumed one
    row below the input row. Account for it, then re-park the cursor."""
    global _content_row
    if not _active:
        return
    cols, rows = _term_size()
    r = _region_bottom(rows)
    if _content_row < r:
        _content_row += 1
    park_cursor()  # routes through _emit like every other write


def bar_sequence() -> str:
    """ANSI sequence that draws the bar, for embedding in other writers
    (e.g. healing prompt_toolkit's erases within the same write)."""
    if not _active:
        return ""
    cols, rows = _term_size()
    text = _text()[:cols].ljust(cols)
    # park on the input row afterwards (never DECSC/DECRC: some terminals
    # clamp the restored position into the scroll margins, which would walk
    # the cursor off the anchored input row)
    return f"\x1b[{rows};1H{WHITE_BAR}{text}\x1b[0m\x1b[{_input_row(rows)};1H"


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
            # go to the bar line · draw · park on the input row (see above)
            _write_raw(f"\x1b[{rows};1H{WHITE_BAR}{text}\x1b[0m\x1b[{_input_row(rows)};1H")
        _last_drawn = text
        _last_size = (cols, rows)
    finally:
        _thread_local.in_repaint = False


def toolbar_text() -> str:
    """Bar content for prompt_toolkit's bottom_toolbar (prompt phase)."""
    return _text()


def _text() -> str:
    """Bar content: model · directory · thinking · permissions."""
    thinking = cfg.get("thinking_level") or "off"
    cwd = os.getcwd()
    if cwd.startswith(_HOME):
        cwd = "~" + cwd[len(_HOME):]
    from harness import tools as _tools  # noqa: deferred: tools imports render
    perm = _tools.mode
    return f" {cfg.get('model', '?')}  ·  {cwd}  ·  thinking: {thinking}  ·  perm: {perm} "


def _write_region(rows: int) -> None:
    # DECSTBM homes the cursor on virtually every terminal — re-position
    # explicitly afterwards, or the next print starts at the top of the
    # screen and overwrites the whole transcript (looks exactly like /clear).
    # The region ends above the separation gap, so neither the transcript
    # nor the cursor can ever enter the gap/status rows, the input row, or
    # the bar line — the typing prompt is anchored exactly like the bar.
    _write_raw(f"\x1b[1;{_region_bottom(rows)}r")
    _write_raw(f"\x1b[{_input_row(rows)};1H")


def enable() -> None:
    """Reserve the bottom rows and draw the bar. Call once, in interactive
    mode, before the REPL loop starts."""
    global _active, _last_size, _last_drawn, _content_row
    if not sys.stdout.isatty() or os.environ.get("TERM") == "dumb":
        return
    cols, rows = _term_size()
    if rows < content_reserved_rows() + 1:
        return  # too small to reserve rows sensibly
    with _lock:
        _write_region(rows)
    _active = True
    _last_size = (cols, rows)
    _last_drawn = None
    _content_row = 1
    repaint()


def disable() -> None:
    """Release the scroll region so the terminal behaves normally on exit."""
    global _active, _last_drawn, _frame_bottom, _frame_mode
    if not _active:
        return
    _active = False
    _last_drawn = None
    _frame_bottom = None
    _frame_mode = False
    with _lock:
        cols, rows = _term_size()
        _write_raw(f"\x1b[{rows};1H\x1b[r\n")  # below region, then reset


def sync() -> None:
    """Re-check the terminal size (cheap; call between turns). After a
    resize, re-reserve the region and redraw the bar."""
    global _last_size, _content_row, _frame_bottom
    if not _active:
        return
    cols, rows = _term_size()
    if (cols, rows) == _last_size:
        return
    if rows < content_reserved_rows() + 1:
        disable()
        return
    with _lock:
        _write_region(rows)
    _last_size = (cols, rows)
    r = _region_bottom(rows)
    _content_row = min(_content_row, r)
    if _frame_bottom is not None:
        _frame_bottom = min(_frame_bottom, r)
    repaint()


def invalidate() -> None:
    """Mark the bar as possibly erased (e.g. console.clear() wiped the
    screen): force the next repaint to actually write."""
    global _last_drawn
    with _lock:
        _last_drawn = None
