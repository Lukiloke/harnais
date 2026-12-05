"""End-to-end test for the anchored status bar.

Runs the interactive harness under a pseudo-terminal against the fake
server, renders the ANSI output through pyte (a real terminal emulator),
and asserts the bar's *visible* state — which is what byte-grep can't do:
  1. the bottom line is reserved with an ANSI scroll region at startup,
  2. the bar (model · dir · thinking) is visibly on the last row,
  3. the bar is STILL visible while typing — the original bug was that
     prompt_toolkit's end-of-display erase wiped it after startup,
  4. the bar survives a full streamed answer,
  5. /think changes are picked up by the bar immediately,
  6. exit releases the scroll region cleanly.

Run from the repo root:  ./venv/bin/python tests/test_statusbar.py
"""
import json
import os
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import fcntl

import pyte

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))

from fake_server import make_server  # noqa: E402

ROWS, COLS = 30, 100
BAR_ROW = ROWS - 1                        # 0-indexed last screen row
GAP_ROWS = 2                              # blank rows kept above the bar
REGION = f"\x1b[1;{ROWS - 1 - GAP_ROWS}r".encode()  # rows 1..H-1-GAP
CPR_REQ = b"\x1b[6n"                      # cursor-position request
CPR_ANS = "\x1b[5;1R".encode()            # our canned answer (like a real terminal)


def test_statusbar_end_to_end() -> None:
    server = make_server()
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    tmp = tempfile.mkdtemp(prefix="harness-bar-")
    with open(os.path.join(tmp, "config.json"), "w") as f:
        json.dump({
            "base_url": f"http://127.0.0.1:{port}/v1",
            "model": "fake-model",
            "api_key": "test-key",
            "max_tool_rounds": 10,
            "thinking_level": "high",
            "thinking_arg": "reasoning_effort",
            "permissions": "override",
        }, f)

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    env = dict(os.environ, TERM="xterm-256color", LINES=str(ROWS), COLUMNS=str(COLS))
    proc = subprocess.Popen(
        [sys.executable, os.path.join(os.path.dirname(HERE), "main.py")],
        stdin=slave, stdout=slave, stderr=slave, cwd=tmp, env=env,
        start_new_session=True,
    )
    os.close(slave)

    # A real terminal emulator: the ground truth for what the user sees.
    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    raw = bytearray()
    answered = 0

    def pump(seconds: float = 0.2) -> None:
        """Drain the pty into the emulator, answering cursor-position
        requests with the emulator's actual cursor position, like a real
        terminal would."""
        nonlocal answered
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([master], [], [], 0.2)
            if r:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    return
                if not chunk:
                    return
                raw.extend(chunk)
                stream.feed(chunk)
            while raw.count(CPR_REQ) > answered:
                answered += 1
                os.write(master, f"\x1b[{screen.cursor.y + 1};{screen.cursor.x + 1}R".encode())

    def read_until(needle: bytes, timeout: float = 30) -> bool:
        """Pump until `needle` appears in the raw stream or the deadline hits."""
        end = time.time() + timeout
        while time.time() < end:
            if needle in raw:
                return True
            pump(0.2)
        return needle in raw

    def bar_visible(text: str) -> bool:
        return text in screen.display[BAR_ROW]

    def banner_row() -> int | None:
        """Index of the first banner-art row (the banner string starts with
        a blank line, so its art begins one row below the top)."""
        for i, row in enumerate(screen.display[:15]):
            if "██╗██╗" in row:
                return i
        return None

    def anchor_row() -> int | None:
        """Index of a mid-banner art line — scrolls off only after the
        upper art lines are gone."""
        for i, row in enumerate(screen.display[:20]):
            if "███████║" in row:
                return i
        return None

    def banner_tail_visible() -> bool:
        """The banner's last art line — gone only after a huge wipe."""
        return any("╚═╝  ╚═╝" in row for row in screen.display[:20])

    def gap_rows_blank() -> bool:
        """The GAP_ROWS rows between the prompt area and the bar must stay
        blank — that is the whole point of the reserved gap."""
        return all(not screen.display[r].strip()
                   for r in range(ROWS - 1 - GAP_ROWS, ROWS - 1))

    try:
        # 1 + 2: startup — region reserved, bar visibly on the last row
        assert read_until(REGION), "scroll region never set"
        pump(1.5)
        assert bar_visible("fake-model"), \
            f"bar not on last row at startup: {screen.display[BAR_ROW]!r}"
        assert bar_visible("thinking: high")
        start_banner = banner_row()
        assert start_banner is not None, "banner not on screen at startup"

        # 3: the bar must stay visible WHILE TYPING (the original bug: it
        # flashed at startup, then prompt_toolkit's end-of-display erase
        # wiped it and nothing restored it until the next print).
        for ch in b"tell me ":
            os.write(master, bytes([ch]))
            pump(0.12)
        assert bar_visible("fake-model"), \
            f"bar erased while typing: {screen.display[BAR_ROW]!r}"
        assert "tell me" in "".join(screen.display), "typed text not echoed"
        # the prompt phase must not scroll the transcript at all (pt's
        # renderer walks LFs at the bottom = scroll)
        assert banner_row() == start_banner, \
            f"prompt phase scrolled the banner: was row {start_banner + 1}"

        # 4: finish the input and stream a full answer; bar must survive it
        os.write(master, b"about python\r")
        assert read_until(b"programming"), "no streamed answer"
        # markdown must be rendered live, not just at the end: the streamed
        # text (raw md at the time of this assert) must not show literal
        # markdown syntax like '**' on screen
        pump(0.4)
        assert "**" not in "".join(screen.display), \
            "markdown rendered as raw text during streaming"
        pump(1.0)
        assert bar_visible("fake-model"), \
            f"bar lost after streaming: {screen.display[BAR_ROW]!r}"
        # the transcript must survive the turn: the banner tail must still
        # be on screen, and natural scrolling must stay small (pt's exit
        # render may scroll 1-2 rows; the old bugs wiped 10-17)
        assert banner_tail_visible(), "transcript wiped during the turn"
        a1 = anchor_row()
        assert a1 is not None and start_banner - a1 <= 4, \
            f"transcript scrolled/wiped excessively: anchor now at row {a1}"
        assert "tell me" in "".join(screen.display), \
            "earlier prompt text no longer on screen"
        assert gap_rows_blank(), \
            f"gap rows above the bar are not blank: " \
            f"{[screen.display[r] for r in range(ROWS - 1 - GAP_ROWS, ROWS - 1)]!r}"

        # 5: config change reflects on the bar right away
        os.write(master, b"/think low\r")
        assert read_until(b"thinking: low"), "bar did not update after /think"
        pump(1.0)
        assert bar_visible("thinking: low"), \
            f"bar shows old thinking level: {screen.display[BAR_ROW]!r}"

        # 6: fill the whole screen with output, then check the typing line
        # keeps its gap: the prompt must land at most on row H-1-GAP with
        # the GAP_ROWS rows above the bar still blank (the original ask)
        for _ in range(ROWS * 2):  # far more lines than the screen holds
            os.write(master, b"hello there\r")
            if not read_until(b"hello there", timeout=10):
                break
            pump(0.15)
        pump(1.5)
        prompt_row = next((i for i, row in enumerate(screen.display)
                           if row.strip().startswith("▸")), None)
        assert prompt_row is not None, "no typing prompt on screen"
        assert prompt_row <= ROWS - 1 - GAP_ROWS - 1, \
            f"prompt on row {prompt_row + 1}, too close to the bar"
        assert gap_rows_blank(), \
            f"gap rows above the bar are not blank after full-screen fill: " \
            f"{[screen.display[r] for r in range(ROWS - 1 - GAP_ROWS, ROWS - 1)]!r}"
        assert bar_visible("thinking: low"), "bar lost during full-screen fill"

        # 7: exit releases the region
        pump(2.0)
        os.write(master, b"\x04")  # Ctrl-D
        pump(5.0)
        proc.wait(timeout=10)
        assert proc.returncode == 0, f"exit code {proc.returncode}"
        assert b"\x1b[r" in raw, "scroll region never reset on exit"
    finally:
        if proc.poll() is None:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=5)
        os.close(master)
        server.shutdown()


if __name__ == "__main__":
    test_statusbar_end_to_end()
    print("PASS test_statusbar_end_to_end")
