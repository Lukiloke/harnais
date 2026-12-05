"""End-to-end test for the pinned prompt + queue (tests/test_statusbar.py's
sibling, run the same way — pseudo-terminal, fake server, pyte as ground truth):

  1. the typing prompt is ON SCREEN at the SAME ROW while a turn streams
     — it never disappears while the model is working (the original ask),
  2. a prompt submitted while busy is queued ("· queued") and runs after
     the current turn, in order,
  3. a worker permission request surfaces on the pinned prompt (red bar),
     and typing y grants it: the command runs and the turn finishes,
  4. exit releases the scroll region cleanly.

Run from the repo root:  ./venv/bin/python tests/test_queue.py
"""
import json
import os
import pty
import re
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
GAP_ROWS = 2
INPUT_ROWS = 1
SEPARATE_GAP = 2
INPUT_ROW = ROWS - 1 - GAP_ROWS - INPUT_ROWS
REGION = f"\x1b[1;{ROWS - 1 - GAP_ROWS - INPUT_ROWS - SEPARATE_GAP}r".encode()
CPR_REQ = b"\x1b[6n"


def test_queue_end_to_end() -> None:
    server = make_server()
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    tmp = tempfile.mkdtemp(prefix="harness-queue-")
    with open(os.path.join(tmp, "config.json"), "w") as f:
        json.dump({
            "base_url": f"http://127.0.0.1:{port}/v1",
            "model": "fake-model",
            "api_key": "test-key",
            "max_tool_rounds": 10,
            "thinking_level": "off",
            "permissions": "allow",  # y/n gate on the run path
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

    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    raw = bytearray()       # everything the app wrote (ANSI intact)
    plain = bytearray()     # ANSI-stripped, for text assertions
    _ansi = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]")
    answered = 0

    def pump(seconds: float = 0.2) -> None:
        nonlocal answered
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([master], [], [], 0.2)
            if r:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    return
                raw.extend(chunk)
                plain.extend(_ansi.sub(b"", chunk))
                stream.feed(chunk)
            while raw.count(CPR_REQ) > answered:
                answered += 1
                os.write(master, f"\x1b[{screen.cursor.y + 1};{screen.cursor.x + 1}R".encode())

    def read_until(needle: bytes, timeout: float = 30, ansi: bool = False) -> bool:
        """Wait until needle appears. `ansi=False` matches the stripped text;
        `ansi=True` matches the raw byte stream (control sequences)."""
        haystack = raw if ansi else plain
        end = time.time() + timeout
        while time.time() < end:
            if needle in haystack:
                return True
            pump(0.2)
        return needle in haystack

    def gap_rows_blank() -> bool:
        return all(not screen.display[r].strip()
                   for r in range(ROWS - 1 - GAP_ROWS, ROWS - 1))

    try:
        assert read_until(REGION, ansi=True), "scroll region never set"
        pump(1.5)

        # 1: submit and check the prompt stays on screen, at the same row,
        # for the whole streamed answer
        os.write(master, b"about python\r")
        assert read_until(b"to answer:"), "no streamed answer"
        pump(0.3)  # let a few streaming refreshes happen
        assert screen.display[INPUT_ROW].strip().startswith("▸"), \
            "typing prompt vanished while streaming"
        assert gap_rows_blank(), "gap rows not blank while streaming"
        assert read_until(b"That's the gist!"), "streamed answer never finished"
        pump(0.5)
        assert screen.display[INPUT_ROW].strip().startswith("▸"), \
            "prompt left the anchored input row during streaming"

        # 2: submit a second prompt mid-turn — it must queue and run after
        os.write(master, b"about go slowly\r")   # 'slowly' keeps the turn open
        assert read_until(b"to answer: about go slowly"), "turn 2 never started"
        os.write(master, b"about rust\r")        # submitted while busy → queued
        assert read_until(b"queued (position 1)"), "mid-turn prompt was not queued"
        assert read_until(b"to answer: about rust"), "queued prompt never ran"
        assert plain.index(b"to answer: about go slowly") < plain.index(b"to answer: about rust"), \
            "queued prompt ran before the current turn finished"
        pump(1.0)

        # 3: the run path makes the worker ask y/n on the pinned prompt
        if os.path.exists("/tmp/harness_probe"):
            os.remove("/tmp/harness_probe")
        os.write(master, b"please run something\r")
        assert read_until(b"harness_probe"), "permission question never appeared"
        pump(0.5)
        assert screen.display[INPUT_ROW].strip().startswith("▸"), \
            "prompt gone while y/n pending"
        os.write(master, b"y\r")                 # grant it
        assert read_until(b"ran fine"), "command never ran after grant"
        assert os.path.exists("/tmp/harness_probe"), "granted command did not execute"
        pump(1.0)

        # 4: exit releases the region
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
    test_queue_end_to_end()
    print("PASS test_queue_end_to_end")
