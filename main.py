"""A minimal terminal AI coding harness — but pretty.

Talk to an OpenAI-compatible model. It can run shell commands via a tool loop.
Requires Python 3.10+.

Usage: ./venv/bin/python main.py
"""
import json
import os
import signal
import subprocess
import sys
import termios
import time
import tty

from openai import OpenAI, OpenAIError
from prompt_toolkit import PromptSession
from prompt_toolkit.completion import Completer, Completion, WordCompleter
from prompt_toolkit.formatted_text import ANSI
from prompt_toolkit.validation import Validator
from rich.console import Console, Group
from rich.live import Live
from rich.markdown import Markdown
from rich.padding import Padding
from rich.panel import Panel
from rich.text import Text

console = Console()


def load_env(path: str = ".env") -> None:
    """Fill missing os.environ entries from a KEY=value .env file."""
    try:
        for line in open(path):
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            key, _, value = line.partition("=")
            os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))
    except OSError:
        pass  # no .env file is fine


load_env()
try:
    with open("config.json") as f:
        cfg = json.load(f)
except (OSError, json.JSONDecodeError) as e:
    sys.exit(f"config.json is missing or invalid: {e}")
client = OpenAI(base_url=cfg["base_url"],
                api_key=os.environ.get("HARNESS_API_KEY") or cfg["api_key"])
THINK_ARG = cfg.get("thinking_arg", "reasoning_effort")  # body field your provider reads
MAX_ROUNDS = cfg.get("max_tool_rounds", 10)
LEVELS = ["off", "low", "medium", "high"]

# The single tool we give the model: run a shell command.
TOOLS = [{
    "type": "function",
    "function": {
        "name": "bash",
        "description": "Run a shell command and return its output.",
        "parameters": {
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"],
        },
    },
}]

SYSTEM = """You are a coding assistant working in a Linux terminal.
You can run shell commands with the `bash` tool to inspect files and make changes.
Prefer small, precise changes. Show command output when relevant."""

# ── Look & feel ──────────────────────────────────────────────────────────────
ACCENT = "medium_purple"
DIM = "grey37"

BANNER = Text.from_markup(
    rf"""[{ACCENT}]
                                         ██ ██
██╗  ██╗ █████╗ ██████╗ ███╗   ██╗ █████╗ ██╗███████╗
██║  ██║██╔══██╗██╔══██╗████╗  ██║██╔══██╗██║██╔════╝
███████║███████║██████╔╝██╔██╗ ██║███████║██║███████╗
██╔══██║██╔══██║██╔══██╗██║╚██╗██║██╔══██║██║╚════██║
██║  ██║██║  ██║██║  ██║██║ ╚████║██║  ██║██║███████║
╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═══╝╚═╝  ╚═╝╚═╝╚══════╝

[/{ACCENT}][{DIM}]   {cfg['model']} · /exit to quit[/{DIM}]
"""
)


def show_tool(command: str, output: str) -> None:
    """A compact panel per executed command: the command plus an output summary."""
    lines = output.splitlines()
    if len(lines) <= 6:
        preview = output or "(no output)"
    else:
        preview = "\n".join([*lines[:6], f"  … {len(lines) - 6} more lines"])
    console.print(Panel(
        Group(
            Text(f"$ {command}", style="italic " + ACCENT),
            Text(preview, style="white"),
        ),
        title="[⚙ shell]", title_align="left", border_style=DIM, padding=(0, 1),
    ))


def note_thinking(text: str, started: float) -> None:
    """Print the full thinking, in grey, and leave it on screen."""
    console.print()
    console.print(Text("◌ " + text.strip(), style=DIM))
    console.print(f"[{DIM}]◌ thought for {time.time() - started:.0f}s[/]")
    console.print()


# ── Tool loop ────────────────────────────────────────────────────────────────
def run_bash(command: str) -> str:
    """Run a command, return stdout and stderr with the exit code (tail kept).
    The child runs in its own process group so timeout/interrupt can kill it all."""
    proc = subprocess.Popen(command, shell=True, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, errors="replace",
                            start_new_session=True)

    def kill_group():
        try:
            os.killpg(proc.pid, signal.SIGKILL)  # kills grandchildren too
        except ProcessLookupError:
            pass

    try:
        out, err = proc.communicate(timeout=60)
    except subprocess.TimeoutExpired:
        kill_group()
        out, err = proc.communicate()
    except KeyboardInterrupt:
        kill_group()
        proc.communicate()
        raise
    text = "\n".join(filter(None, [(out or "").strip(),
                                   ("[stderr] " + err.strip()) if (err or "").strip() else ""]))
    text = text.strip() or "(no output)"
    if proc.returncode:
        text += f"\n[exit code: {proc.returncode}]"
    if len(text) > 4000:
        text = f"...[truncated, showing last 4000 of {len(text)} chars]\n" + text[-4000:]
    return text


# Commands the model may run without asking. Anything else needs a y/n.
SAFE_PREFIXES = ("ls", "cat", "pwd", "echo", "grep", "find", "head", "tail",
                 "wc", "which", "date", "git status", "git log", "git diff", "git show")


def confirm(command: str) -> bool:
    """Ask before running anything not on the safe list."""
    console.print(Panel(Text(command, style="italic " + ACCENT),
                        title="[run?]", title_align="left", border_style="red", padding=(0, 1)))
    try:
        return console.input(f"[{DIM}]run this? [y/N] [/]").strip().lower() in ("y", "yes")
    except EOFError:
        return False


def glue_tool_call(tool_calls: dict, piece) -> None:
    """Merge one streamed tool-call fragment into the reassembly dict."""
    idx = piece.index if piece.index is not None else 0
    call = tool_calls.setdefault(idx, {"id": "", "name": "", "args": ""})
    if piece.id:
        call["id"] = piece.id
    if piece.function:
        call["name"] += piece.function.name or ""
        call["args"] += piece.function.arguments or ""


def chat(messages: list, user: str | None = None) -> None:
    """One user turn: stream the answer, execute tool calls, repeat until done."""
    mark = len(messages)  # Ctrl+C rolls everything from this turn back
    if user:
        messages.append({"role": "user", "content": user})
    for _ in range(MAX_ROUNDS):
        extra = {THINK_ARG: cfg["thinking_level"]} if cfg.get("thinking_level") else {}
        try:
            stream = client.chat.completions.create(
                model=cfg["model"],
                messages=messages,
                tools=TOOLS,
                stream=True,
                extra_body=extra,
            )
        except KeyboardInterrupt:
            console.print(f"[{DIM}]· interrupted, removed from context[/]")
            del messages[mark:]
            return
        except OpenAIError as e:
            code = getattr(e, "status_code", None)
            hint = " — context likely full, try /clear" if code == 400 else ""
            console.print(f"[{DIM}]· provider error{f' ({code})' if code else ''}: {e}{hint}[/]")
            return

        content = ""    # answer text, streamed and finally rendered as markdown
        reasoning = ""  # thinking tokens
        tool_calls: dict[int, dict] = {}  # index -> {id, name, args}
        live = None     # grey live view while thinking
        live_kind = None  # what the live view shows: "think" or "answer"
        started = time.time()

        def close_live():
            nonlocal live
            if live is not None:
                live.update("")  # blank the frame so stop() reprints nothing
                live.stop()
                live = None

        try:
            for chunk in stream:
                if not chunk.choices:
                    continue  # final usage-only chunk
                delta = chunk.choices[0].delta

                # Thinking tokens: grey live block, printed once when done.
                r = getattr(delta, "reasoning_content", None)
                if r:
                    reasoning += r
                    if live is None:
                        live = Live(Text("◌ thinking…", style=DIM), console=console,
                                    refresh_per_second=15)
                        live_kind = "think"
                        live.start()
                    live.update(Text("◌ thinking…\n" + reasoning.strip(), style=DIM))

                # Answer tokens: stream in place; the thinking note prints once.
                if delta.content:
                    if live is not None and live_kind != "answer":
                        close_live()
                        note_thinking(reasoning, started)
                    if live is None:
                        live = Live(console=console, refresh_per_second=15)
                        live_kind = "answer"
                        live.start()
                    content += delta.content
                    live.update(Text(content))

                # Tool call chunks arrive in pieces; glue them back together.
                for piece in delta.tool_calls or []:
                    glue_tool_call(tool_calls, piece)
        except KeyboardInterrupt:
            close_live()
            del messages[mark:]  # cancelled turn leaves no trace in context
            console.print(f"[{DIM}]· interrupted, removed from context[/]")
            return
        finally:
            close_live()

        # Render the finished answer as markdown, once.
        if content:
            console.print(Padding(Markdown(content), (0, 0, 0, 2)))

        if tool_calls:
            # keep the model's intended order: by stream index, not opaque id
            ordered = [tool_calls[i] for i in sorted(tool_calls)]
            messages.append({
                "role": "assistant",
                "content": content or None,
                "tool_calls": [
                    {"id": c["id"], "type": "function",
                     "function": {"name": c["name"], "arguments": c["args"]}}
                    for c in ordered
                ],
            })
            for call in ordered:
                try:
                    args = json.loads(call["args"])
                    command = args.get("command", "") if isinstance(args, dict) else str(args)
                except (json.JSONDecodeError, TypeError) as e:
                    command, output = "", f"(bad tool arguments: {e})"
                else:
                    denied = (not command.startswith(SAFE_PREFIXES)
                              and not confirm(command))
                    if denied:
                        output = "(denied by user)"
                    else:
                        try:
                            output = run_bash(command)
                        except KeyboardInterrupt:
                            output = "(interrupted by user)"
                show_tool(command, output)
                # Feed the result back in OpenAI tool-message format.
                messages.append({"role": "tool", "tool_call_id": call["id"], "content": output})
            continue  # let the model answer with the tool results

        if not content:
            if reasoning:
                note_thinking(reasoning, started)  # stream died mid-thinking
            console.print("[red](empty response)[/red]")
        return
    console.print("[red]Stopped: too many tool rounds.[/red]")


# ── Input ────────────────────────────────────────────────────────────────────
COMMANDS = ["/exit", "/clear", "/continue", "/help", "/think"]


class CommandCompleter(Completer):
    """Complete commands; /think also completes its level argument."""

    def get_completions(self, document, event):
        text = document.text_before_cursor
        if text.startswith("/think") and " " in text:
            arg = text.split(" ", 1)[1]
            for level in LEVELS:
                if level.startswith(arg):
                    yield Completion(level, start_position=-len(arg))
        else:
            yield from WordCompleter(COMMANDS, sentence=True).get_completions(document, event)


def make_prompt(session):
    """Prompt bar: an accent triangle, your text, command completion.
    Empty input is rejected, so Enter on an empty box does nothing."""
    bar = "\x1b[35m▸\x1b[0m "  # purple play-triangle
    while True:
        try:
            return session.prompt(ANSI(bar))
        except KeyboardInterrupt:
            # Ctrl+C with typed text clears the line; on an empty box it quits
            if session.app.current_buffer.text.strip():
                console.print()
                continue
            raise


def main() -> None:
    console.clear()
    console.print(BANNER)
    messages = [{"role": "system", "content": SYSTEM}]
    # one session for the whole run: this is what makes ↑↓ history work
    session = PromptSession(
        completer=CommandCompleter(),
        validator=Validator.from_callable(
            lambda s: bool(s.strip()), error_message="", move_cursor_to_end=True
        ),
        validate_while_typing=False,
    )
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
