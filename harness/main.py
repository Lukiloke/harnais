"""A minimal terminal AI coding harness â but pretty.

Talk to an OpenAI-compatible model. It can run shell commands via a tool loop.
Requires Python 3.10+.

Usage: ./venv/bin/python main.py
"""
import os
import sys

if __package__ in (None, ""):  # run as a script (python harness/main.py)
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from harness.config import LEVELS, cfg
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
        if command == "/help":
            console.print(f"[{DIM}]/exit quit · /clear screen · /continue resume · /think {'|'.join(LEVELS)} · ↑↓ history · Tab complete[/]")
            continue
        if not command:
            continue
        console.print()  # space between your input line and the answer
        chat(messages, command)
        console.print()
        console.print()


if __name__ == "__main__":
    main()
