import json
import os
import time

from openai import OpenAI, OpenAIError
from rich.console import Group
from rich.live import Live
from rich.markdown import Markdown
from rich.padding import Padding
from rich.text import Text

from harness import subagents
from harness.config import MAX_ROUNDS, THINK_ARG, cfg
from harness.guard import Guard
from harness.render import DIM, console, note_thinking, show_tool, status_band
from harness.render import Band as BandRenderable
from harness.tools import MODES, approved, confirm, run_bash

client = OpenAI(base_url=cfg["base_url"],
                api_key=os.environ.get("HARNESS_API_KEY") or cfg["api_key"])

def _tool(name: str, description: str, props: dict, required: list) -> dict:
    return {"type": "function", "function": {"name": name, "description": description,
            "parameters": {"type": "object", "properties": props, "required": required}}}

# Tools the model gets: shell, plus subagent spawn/status.
TOOLS = [
    _tool("bash", "Run a shell command and return its output.",
          {"command": {"type": "string"}}, ["command"]),
    _tool("spawn_subagent",
          "Spawn a background subagent to work on one focused task autonomously. "
          "It runs with its own shell tool; use subagent_status to monitor it.",
          {"name": {"type": "string", "description": "short role name, e.g. 'test-fixer'"},
           "task": {"type": "string", "description": "self-contained instructions"},
           "context": {"type": "string", "description": "optional context: file paths, "
                      "findings, constraints the subagent needs"}},
          ["name", "task"]),
    _tool("subagent_status",
          "List all subagents with their status and results. Call this to monitor "
          "progress and collect finished results.", {}, []),
]

SYSTEM = """You are a coding assistant working in a Linux terminal.
You can run shell commands with the `bash` tool to inspect files and make changes.
You can delegate focused subtasks to background subagents with `spawn_subagent`:
give each one a clear, self-contained task plus any context it needs, then monitor
with `subagent_status` and collect results. Prefer small, precise changes.
Show command output when relevant."""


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
    guard = Guard(MAX_ROUNDS)
    band_live = None          # status band pinned at the bottom during tool runs

    def start_band():
        nonlocal band_live
        if band_live is None:
            band_live = Live(BandRenderable(), console=console, refresh_per_second=4)
            band_live.start()

    def stop_band():
        nonlocal band_live
        if band_live is not None:
            band_live.update("")
            band_live.stop()
            band_live = None

    while guard.next_round():
        stop_band()
        nudge = guard.wrap_up_needed()
        if nudge:
            messages.append({"role": "system", "content": nudge})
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
                    live.update(Group(
                        Text("◌ thinking…\n" + reasoning.strip(), style=DIM),
                        status_band()))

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
                    live.update(Group(Text(content), status_band()))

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
            start_band()  # band stays pinned while tools run and print above it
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
                    if not isinstance(args, dict):
                        raise TypeError("not an object")
                except (json.JSONDecodeError, TypeError) as e:
                    args, command, output = {}, "", f"(bad tool arguments: {e})"
                if call["name"] in ("spawn_subagent", "subagent_status"):
                    command = call["name"]
                    output = subagents.handle_tool(call["name"], args)
                else:
                    command = args.get("command", "")
                    denied = (not approved(command) and not confirm(command))
                    if denied:
                        output = "(denied by user)"
                    else:
                        try:
                            output = run_bash(command)
                        except KeyboardInterrupt:
                            output = "(interrupted by user)"
                show_tool(command, output)
                output = guard.check(command, output)
                # Feed the result back in OpenAI tool-message format.
                messages.append({"role": "tool", "tool_call_id": call["id"], "content": output})
            continue  # let the model answer with the tool results

        if not content:
            if reasoning:
                note_thinking(reasoning, started)  # stream died mid-thinking
            console.print("[red](empty response)[/red]")
        stop_band()
        return
    stop_band()
    console.print("[red]Stopped: too many tool rounds.[/red]")
