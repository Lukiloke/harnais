"""A minimal terminal AI coding harness — but pretty.

Talk to an OpenAI-compatible model. It can run shell commands via a tool loop.
Requires Python 3.10+.

Usage: ./venv/bin/python main.py
"""
import json
import os
import sys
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
from harness.ui import make_prompt, make_session


def main() -> None:
    if "--headless" in sys.argv[1:]:
        headless_main(sys.argv)
        return
    console.clear()
    console.print(BANNER)
    statusbar.enable()  # anchored bottom bar: model · dir · thinking
    messages = [{"role": "system", "content": SYSTEM}]
    # one session for the whole run: this is what makes ↑↓ history work
    session = make_session()
    if recent := sessions.list_sessions():
        age = time.time() - recent[0][0]
        console.print(f"[{DIM}]· saved session available: /session resume "
                      f"({recent[0][1]}, {age / 60:.0f} min old)[/]")
    try:
        _repl(messages, session)
    finally:
        statusbar.disable()


def _repl(messages: list, session) -> None:
    while True:
        statusbar.sync()  # re-reserve the bar after a terminal resize
        try:
            user = make_prompt(session)
        except (EOFError, KeyboardInterrupt):
            break
        command = user.strip()
        if command == "/exit":
            break
        if command == "/clear":
            messages.clear()
            messages.append({"role": "system", "content": SYSTEM})
            console.clear()
            console.print(BANNER)
            console.print(f"[{DIM}]context cleared[/]")
            continue
        if command == "/think" or command.startswith("/think "):
            level = command[7:].strip()
            if level in LEVELS:
                cfg["thinking_level"] = None if level == "off" else level
                console.print(f"[{DIM}]thinking: {level}[/]")
            else:
                console.print(f"[{DIM}]usage: /think {'|'.join(LEVELS)}[/]")
            continue
        if command == "/continue":
            console.print()
            chat(messages, "Continue.")
            console.print()
            console.print()
            continue
        if command == "/permissions" or command.startswith("/permissions "):
            arg = command[13:].strip()
            if arg in MODES:
                tools.mode = arg
                save_mode()
                statusbar.invalidate()  # pick up new mode on the bottom bar
                console.print(f"[{DIM}]permissions: {arg} (saved)[/]")
            else:
                console.print(f"[{DIM}]permissions: {tools.mode} · usage: /permissions {'|'.join(MODES)}[/]")
            continue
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
            continue
        if command == "/session" or command.startswith("/session "):
            _do_session(messages, command[8:].strip())
            continue
        if command == "/help":
            console.print(f"[{DIM}]/exit quit · /clear screen · /continue resume · /think {'|'.join(LEVELS)} · /permissions {'|'.join(MODES)} · /session [resume|export <file>|import <file>] · ↑↓ history · Tab complete[/]")
            continue
        if not command:
            subagents.pump_permissions()  # Enter on empty box answers pending subagent requests
            continue
        subagents.pump_permissions()
        console.print()  # space between your input line and the answer
        chat(messages, command)
        _autosave(messages)
        busy = [a for a in subagents.AGENTS.values() if a.status in ("running", "waiting")]
        if busy:
            console.print(f"[{DIM}]· subagents still working: {', '.join(a.name for a in busy)} — listed in the bar below; ask me to check on them[/]")
        console.print()
        console.print()


def _settings() -> dict:
    """Settings that travel with the session file."""
    return {"model": cfg.get("model"), "thinking_level": cfg.get("thinking_level"),
            "permissions": tools.mode}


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
