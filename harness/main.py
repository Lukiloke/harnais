"""A minimal terminal AI coding harness — but pretty.

Talk to an OpenAI-compatible model. It can run shell commands via a tool loop.
Requires Python 3.10+.

Usage: ./venv/bin/python main.py
"""
from collections import deque
import json
import os
import sys
import threading
import time

if __package__ in (None, ""):  # run as a script (python harness/main.py)
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from harness import subagents
from harness.config import LEVELS, cfg
from harness.tools import MODES, save_mode
import harness.tools as tools
from harness.headless import main as headless_main
from harness.provider import SYSTEM, chat
from harness.render import BANNER, DIM, console
from harness import statusbar
from harness import sessions
from harness.ui import invalidate_prompt, make_output, make_prompt, make_session


def main() -> None:
    if "--headless" in sys.argv[1:]:
        headless_main(sys.argv)
        return
    console.clear()
    statusbar.enable()  # reserve transcript region + input row + gap + bar
    messages = [{"role": "system", "content": SYSTEM}]
    # one session for the whole run: this is what makes ↑↓ history work
    out = make_output()
    session = make_session(out)
    # Every harness write — main thread or chat worker — flows through
    # statusbar.region_write: it lands on the transcript's bottom row (inside
    # the scroll region) and the cursor ends parked on the input row, where
    # prompt_toolkit draws the prompt. The input row sits outside the kernel
    # scroll region, so streaming output can never scroll or overwrite it:
    # the typing prompt stays visible, fixed, and editable while the model
    # works — anchored exactly like the status bar.
    sys.stdout = sys.stderr = _TranscriptStdout()
    console.print(BANNER)  # through the region writer: tracks the content row
    if recent := sessions.list_sessions():
        age = time.time() - recent[0][0]
        console.print(f"[{DIM}]· saved session available: /session resume "
                      f"({recent[0][1]}, {age / 60:.0f} min old)[/]")
    try:
        _repl(messages, session)
    finally:
        statusbar.disable()
        sys.stdout, sys.stderr = sys.__stdout__, sys.__stderr__
        # leave a clean screen on exit (like leaving the alternate screen):
        # the transcript stays in the terminal's scrollback via shift+pgup
        sys.__stdout__.write("\x1b[2J\x1b[H")
        sys.__stdout__.flush()


class _TranscriptStdout:
    """sys.stdout while the REPL runs. Writers position absolutely (see
    statusbar.region_write), so this coexists with prompt_toolkit's own
    redraws no matter which thread wins a race."""

    def write(self, text: str) -> int:
        statusbar.region_write(text)
        return len(text)

    def flush(self) -> None:
        pass

    def isatty(self) -> bool:
        return True

    @property
    def encoding(self) -> str:
        return getattr(sys.__stdout__, "encoding", None) or "utf-8"

    def fileno(self) -> int:
        return sys.__stdout__.fileno()


class _TurnControl:
    """Owns the chat worker: one daemon thread that drains the queued turns
    while the main thread stays in the pinned prompt. Slash commands queued
    while busy are parked for the main thread — they may print pick-lists or
    clear the screen, so they never run in the worker. The thread lives for
    the whole run, waiting on `queue_updated` between turns, so queued
    prompts chain automatically without any user input.

    Queue items are (kind, text, needs_echo): lines committed while a turn
    was running were only shown on the status row, so the worker prints them
    into the transcript right before running them."""

    def __init__(self):
        self.thread: threading.Thread | None = None
        self.working = threading.Event()      # a turn is being processed
        self.interrupt_event = threading.Event()

    def busy(self) -> bool:
        return self.working.is_set()

    def interrupt(self) -> None:
        """Ctrl+C while busy: stop the current turn at the next safe point
        (stream chunk, tool boundary or permission wait). Queued prompts
        stay queued and run after it."""
        self.interrupt_event.set()

    def start(self, messages: list, queue, queue_updated,
              deferred: "deque[tuple[str, bool]]", session) -> None:
        def run():
            while True:
                queue_updated.wait()          # sleep until something is queued
                queue_updated.clear()
                while True:                   # drain everything queued right now
                    try:
                        kind, text, needs_echo = queue.popleft()
                    except IndexError:
                        break
                    if kind == "cmd":
                        deferred.append((text, needs_echo))
                        continue
                    self.interrupt_event = threading.Event()  # fresh per turn
                    self.working.set()
                    try:
                        if needs_echo:
                            console.print(f"▸ {text}")  # was only on the status row
                        console.print()  # space between your input line and the answer
                        prompt = "Continue." if text == "/continue" else text
                        chat(messages, prompt, interrupt=self.interrupt_event)
                        _autosave(messages)
                        statusbar.clear_gap_rows()  # status lines are transcript now
                        busy_agents = [a for a in subagents.AGENTS.values()
                                       if a.status in ("running", "waiting")]
                        if busy_agents:
                            console.print(f"[{DIM}]· subagents still working: "
                                          f"{', '.join(a.name for a in busy_agents)} — "
                                          f"listed in the bar below; ask me to check on them[/]")
                        console.print()
                        console.print()
                    except Exception as e:  # never let the worker die silently
                        statusbar.clear_gap_rows()
                        console.print(f"[red]turn failed: {e}[/red]")
                    finally:
                        self.working.clear()
                        invalidate_prompt(session)  # recolor the bar → idle

        self.thread = threading.Thread(target=run, daemon=True, name="chat")
        self.thread.start()


def _repl(messages: list, session) -> None:
    queue: deque[tuple[str, str]] = deque()   # ("turn" | "cmd", text)
    queue_updated = threading.Event()
    deferred: deque[tuple[str, bool]] = deque()  # slash commands parked by the worker
    ctl = _TurnControl()

    def enqueue(kind: str, text: str, needs_echo: bool) -> None:
        queue.append((kind, text, needs_echo))
        queue_updated.set()
        if ctl.thread is None:
            ctl.start(messages, queue, queue_updated, deferred, session)

    while True:
        statusbar.sync()  # re-reserve the region after a terminal resize
        statusbar.park_cursor()  # cursor on the input row for the prompt
        while deferred:  # commands parked while busy: run inline, now
            parked, echo = deferred.popleft()
            if parked == "/exit":
                ctl.interrupt()
                return
            if echo:
                console.print(f"▸ {parked}")
            _slash_command(messages, parked)
            statusbar.clear_gap_rows()
        try:
            user = make_prompt(session, busy=ctl.busy, on_interrupt=ctl.interrupt)
        except (EOFError, KeyboardInterrupt):
            ctl.interrupt()
            return
        command = user.strip()
        if command == "/exit":
            ctl.interrupt()
            return
        if not command:
            # empty Enter while busy: deny a pending y/n, else pump subagents
            if (req := tools.pending_permission()) is not None:
                tools.answer_permission(req, False)
                statusbar.note_write(f"· denied: {req.command[:60]}")
            else:
                subagents.pump_permissions()
            continue
        if ctl.busy():
            # one y/n word answers a pending permission; anything else queues
            req = tools.pending_permission()
            low = command.lower()
            if req is not None and low in ("y", "yes", "n", "no"):
                tools.answer_permission(req, low.startswith("y"))
                statusbar.note_write(f"· {'allowed' if low.startswith('y') else 'denied'}: "
                                     f"{req.command[:60]}")
                continue
            statusbar.commit_input_line(command)
            enqueue("cmd" if command.startswith("/") and command != "/continue" else "turn",
                    command, needs_echo=True)
            statusbar.note_write(f"· queued (position {len(queue)}): {command[:60]}")
            continue
        if command == "/continue":
            statusbar.commit_input_line(command)
            enqueue("turn", command, needs_echo=False)
            continue
        if _slash_command(messages, command):
            statusbar.commit_input_line(command)
            continue
        statusbar.commit_input_line(command)
        enqueue("turn", command, needs_echo=False)


def _slash_command(messages: list, command: str) -> bool:
    """Run one slash command inline — main thread only. True = handled."""
    if command == "/clear":
        messages.clear()
        messages.append({"role": "system", "content": SYSTEM})
        console.clear()
        console.print(BANNER)
        console.print(f"[{DIM}]context cleared[/]")
        return True
    if command == "/think" or command.startswith("/think "):
        level = command[7:].strip()
        if level in LEVELS:
            cfg["thinking_level"] = None if level == "off" else level
            console.print(f"[{DIM}]thinking: {level}[/]")
        else:
            console.print(f"[{DIM}]usage: /think {'|'.join(LEVELS)}[/]")
        return True
    if command == "/permissions" or command.startswith("/permissions "):
        arg = command[13:].strip()
        if arg in MODES:
            tools.mode = arg
            save_mode()
            console.print(f"[{DIM}]permissions: {arg} (saved)[/]")
        else:
            console.print(f"[{DIM}]permissions: {tools.mode} · usage: /permissions {'|'.join(MODES)}[/]")
        return True
    if command == "/subagents" or command.startswith("/subagents "):
        arg = command[len("/subagents"):].strip()
        if arg.startswith("perm"):
            mode = arg[4:].strip()
            if mode in tools.MODES:
                subagents.DEFAULT_MODE = mode
                console.print(f"[{DIM}]subagent permissions: {mode}[/]")
            else:
                console.print(f"[{DIM}]usage: /subagents perm {'|'.join(tools.MODES)}[/]")
        else:
            if not subagents.AGENTS:
                console.print(f"[{DIM}]no subagents yet[/]")
            for a in subagents.AGENTS.values():
                console.print(f"[{DIM}]{a.status_line()}[/]")
            console.print(f"[{DIM}]default permissions: {subagents.DEFAULT_MODE} · "
                          f"change with /subagents perm {'|'.join(tools.MODES)}[/]")
        return True
    if command == "/session" or command.startswith("/session "):
        _do_session(messages, command[8:].strip())
        return True
    if command == "/help":
        console.print(f"[{DIM}]/exit quit · /clear screen · /continue resume · /think {'|'.join(LEVELS)} · /permissions {'|'.join(MODES)} · /session [resume|export <file>|import <file>] · ↑↓ history · Tab complete[/]")
        return True
    return False


def _settings() -> dict:
    """Settings that travel with the session file."""
    return {"model": cfg.get("model"), "thinking_level": cfg.get("thinking_level"),
            "permissions": tools.mode, "cwd": os.getcwd()}


_autosave_file: str | None = None


def _autosave(messages: list) -> None:
    """Autosave under a name derived from the first user prompt, chosen once
    per run so every turn of one conversation lands in the same file."""
    global _autosave_file
    if _autosave_file is None:
        _autosave_file = sessions.autosave_name(messages)
    sessions.save(messages, _autosave_file, _settings())


def _apply_settings(settings: dict) -> None:
    if "thinking_level" in settings and (
            settings["thinking_level"] in LEVELS or settings["thinking_level"] is None):
        cfg["thinking_level"] = settings["thinking_level"]
    if settings.get("permissions") in MODES:
        tools.mode = settings["permissions"]
    cwd = settings.get("cwd")
    if cwd and cwd != os.getcwd():
        if os.path.isdir(cwd):
            try:
                os.chdir(cwd)
                console.print(f"[{DIM}]· working directory: {cwd}[/]")
            except OSError as e:
                console.print(f"[{DIM}]· could not restore working directory: {e}[/]")
        else:
            console.print(f"[{DIM}]· session directory no longer exists: {cwd}[/]")


def _confirm(msg: str) -> bool:
    try:
        return input(f"{msg} [y/N] ").strip().lower() in ("y", "yes")
    except (EOFError, KeyboardInterrupt):
        return False


def _age(ts: float) -> str:
    s = int(time.time() - ts)
    for unit, div in (("d", 86400), ("h", 3600), ("m", 60)):
        if s >= div:
            return f"{s // div}{unit}"
    return f"{s}s"


def _do_session(messages: list, arg: str) -> None:
    """One entry point: /session resume|export|import."""
    sub, _, rest = arg.partition(" ")
    if sub == "resume":
        _do_resume(messages, rest.strip())
    elif sub == "export":
        _do_export(messages, rest.strip())
    elif sub == "import":
        _do_import(messages, rest.strip())
    else:
        console.print(f"[{DIM}]usage: /session resume [name] | export <file> | import <file>"
                      f" · autosaved every turn[/]")


def _do_resume(messages: list, name: str) -> None:
    if name:
        path = sessions.find(name)
        if not path:
            console.print(f"[{DIM}]no session matching '{name}'[/]")
            return
    else:
        found = sessions.list_sessions()
        if not found:
            console.print(f"[{DIM}]no saved sessions[/]")
            return
        for i, (ts, n) in enumerate(found[:15], 1):
            console.print(f"[{DIM}]{i:>2}. {n}  ({_age(ts)} old)[/]")
        try:
            pick = input("resume number [Enter to cancel] ").strip()
        except (EOFError, KeyboardInterrupt):
            print()
            return
        if not pick.isdigit() or not (1 <= int(pick) <= len(found[:15])):
            console.print(f"[{DIM}]cancelled[/]")
            return
        path = os.path.join(sessions.DIR, found[int(pick) - 1][1])
    interesting = len([m for m in messages if m.get("role") != "system"])
    if interesting and not _confirm(f"replace current context ({interesting} messages)?"):
        return
    settings: dict = {}
    try:
        loaded = sessions.load(path, settings)
    except ValueError as e:
        console.print(f"[red]cannot resume: {e}[/red]")
        return
    messages[:] = loaded  # in place: the caller keeps the same list object
    _apply_settings(settings)
    console.print(f"[{DIM}]resumed: {os.path.basename(path)} "
                  f"({len(loaded)} messages)[/]")


def _do_export(messages: list, path: str) -> None:
    if not path:
        console.print(f"[{DIM}]usage: /session export <file>[/]")
        return
    target = os.path.abspath(os.path.expanduser(path))
    try:
        with open(target, "w") as f:
            json.dump({"version": sessions.VERSION,
                       "saved_at": time.strftime("%Y-%m-%dT%H:%M:%S"),
                       "settings": _settings(), "messages": messages}, f,
                      ensure_ascii=False)
    except OSError as e:
        console.print(f"[red]cannot export: {e}[/red]")
        return
    console.print(f"[{DIM}]exported: {target}[/]")


def _do_import(messages: list, path: str) -> None:
    if not path:
        console.print(f"[{DIM}]usage: /session import <file>[/]")
        return
    source = os.path.abspath(os.path.expanduser(path))
    settings: dict = {}
    try:
        loaded = sessions.load(source, settings)
    except ValueError as e:
        console.print(f"[red]cannot import: {e}[/red]")
        return
    if not _confirm("replace current context?"):
        return
    messages[:] = loaded
    _apply_settings(settings)
    console.print(f"[{DIM}]imported: {source} ({len(loaded)} messages)[/]")


if __name__ == "__main__":
    main()
