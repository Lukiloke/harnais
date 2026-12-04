"""A minimal terminal AI coding harness — but pretty.

Talk to an OpenAI-compatible model. It can run shell commands via a tool loop.
Requires Python 3.10+.

Usage: ./venv/bin/python main.py
"""
import os
import sys

if __package__ in (None, ""):  # run as a script (python harness/main.py)
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from harness import subagents
from harness.config import LEVELS, cfg
from harness.tools import MODES, save_mode
import harness.tools as tools
from harness.headless import main as headless_main
from harness.provider import SYSTEM, chat
from harness.render import BANNER, DIM, console
from harness.ui import CommandCompleter, make_prompt, make_session


def main() -> None:
    if "--headless" in sys.argv[1:]:
        headless_main(sys.argv)
        return
    console.clear()
    console.print(BANNER)
    messages = [{"role": "system", "content": SYSTEM}]
    # one session for the whole run: this is what makes ↑↓ history work
    session = make_session()
    subagents.set_notify(session.app.invalidate)  # live bottom-bar updates
    while True:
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
        if command == "/help":
            console.print(f"[{DIM}]/exit quit · /clear screen · /continue resume · /think {'|'.join(LEVELS)} · /permissions {'|'.join(MODES)} · ↑↓ history · Tab complete[/]")
            continue
        if not command:
            subagents.pump_permissions()  # Enter on empty box answers pending subagent requests
            continue
        subagents.pump_permissions()
        console.print()  # space between your input line and the answer
        chat(messages, command)
        busy = [a for a in subagents.AGENTS.values() if a.status in ("running", "waiting")]
        if busy:
            console.print(f"[{DIM}]· subagents still working: {', '.join(a.name for a in busy)} — listed in the bar below; ask me to check on them[/]")
        console.print()
        console.print()


if __name__ == "__main__":
    main()
