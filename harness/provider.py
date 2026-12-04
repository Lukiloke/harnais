import json
import os
import time

from openai import OpenAI, OpenAIError
from rich.live import Live
from rich.markdown import Markdown
from rich.padding import Padding
from rich.text import Text

from harness.config import MAX_ROUNDS, THINK_ARG, cfg
from harness.render import DIM, console, note_thinking, show_tool
from harness.tools import SAFE_PREFIXES, confirm, run_bash

client = OpenAI(base_url=cfg["base_url"],
                api_key=os.environ.get("HARNESS_API_KEY") or cfg["api_key"])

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
