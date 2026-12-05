import os
import time

from rich.live import Live
from rich.markdown import Markdown
from rich.padding import Padding

from harness.config import MAX_ROUNDS, THINK_ARG, cfg
from harness.guard import Guard
from harness.render import DIM, console, note_thinking, show_tool
from harness.tools import approved, confirm, dispatch_tool, parse_tool_args, run_bash

_client = None


def client():
    """Lazily create the OpenAI client — avoids a ~300ms import + init at startup."""
    global _client
    if _client is None:
        from openai import OpenAI  # noqa: deferred heavy import
        _client = OpenAI(base_url=cfg["base_url"],
                         api_key=os.environ.get("HARNESS_API_KEY") or cfg["api_key"])
    return _client

def _tool(name: str, description: str, props: dict, required: list) -> dict:
    return {"type": "function", "function": {"name": name, "description": description,
            "parameters": {"type": "object", "properties": props, "required": required}}}


def run_tool_command(command: str) -> str:
    """Interactive bash policy: ask y/n for anything the mode doesn't approve."""
    if approved(command) or confirm(command):
        try:
            return run_bash(command)
        except KeyboardInterrupt:
            return "(interrupted by user)"
    return "(denied by user)"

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
    while guard.next_round():
        nudge = guard.wrap_up_needed()
        if nudge:
            messages.append({"role": "system", "content": nudge})
        extra = {THINK_ARG: cfg["thinking_level"]} if cfg.get("thinking_level") else {}
        try:
            stream = client().chat.completions.create(
                model=cfg["model"],
                messages=messages,
                tools=TOOLS,
                stream=True,
                extra_body=extra,
            )
        except KeyboardInterrupt:
            console.print(f"[{DIM}]· interrupted[/]")
            return  # keep the user message: context stays intact
        except Exception as e:
            code = getattr(e, "status_code", None)
            hint = " — context likely full, try /clear" if code == 400 else ""
            console.print(f"[{DIM}]· provider error{f' ({code})' if code else ''}: {e}{hint}[/]")
            return

        content = ""    # answer text, streamed and finally rendered as markdown
        reasoning = ""  # thinking tokens
        tool_calls: dict[int, dict] = {}  # index -> {id, name, args}
        live = None     # live view while the answer streams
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

                # Thinking tokens: collected; printed in full when the answer starts.
                r = getattr(delta, "reasoning_content", None)
                if r:
                    reasoning += r

                # Answer tokens: stream in place; the thinking note prints once.
                if delta.content:
                    if not content:
                        note_thinking(reasoning, started)  # full text, once
                    if live is None:
                        live = Live(console=console, refresh_per_second=15)
                        live.start()
                    content += delta.content
                    # Stream markdown, not raw text: the final print uses
                    # Markdown, so render the same thing live (same padding
                    # for identical alignment). refresh=False: rich's
                    # auto-refresh thread re-renders at its own cadence —
                    # re-parsing the whole markdown per chunk would burn CPU
                    # on long answers.
                    live.update(Padding(Markdown(content), (0, 0, 0, 2)),
                                refresh=False)

                # Tool call chunks arrive in pieces; glue them back together.
                for piece in delta.tool_calls or []:
                    glue_tool_call(tool_calls, piece)
        except KeyboardInterrupt:
            close_live()
            if content:
                # Keep what was generated: the model sees its own partial
                # answer next turn instead of starting from scratch.
                console.print(Padding(Markdown(content), (0, 0, 0, 2)))
                messages.append({"role": "assistant", "content": content + "\n\n(interrupted by user)"})
            console.print(f"[{DIM}]· interrupted[/]")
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
            try:
                for call in ordered:
                    args, err = parse_tool_args(call["args"])
                    if err:
                        command, output = "", err
                    else:
                        command, output = dispatch_tool(call["name"], args, run_tool_command)
                    show_tool(command, output)
                    output = guard.check(command, output)
                    # Feed the result back in OpenAI tool-message format.
                    messages.append({"role": "tool", "tool_call_id": call["id"], "content": output})
            except KeyboardInterrupt:
                # Ctrl+C mid-tool-loop: answer any tool calls we never ran so
                # the assistant tool_calls stay paired with tool results, then
                # end the turn with context intact.
                answered = {m["tool_call_id"] for m in messages[mark:] if m.get("role") == "tool"}
                for call in ordered:
                    if call["id"] not in answered:
                        messages.append({"role": "tool", "tool_call_id": call["id"],
                                         "content": "(interrupted by user)"})
                console.print(f"[{DIM}]· interrupted[/]")
                return
            continue  # let the model answer with the tool results

        if not content:
            if reasoning:
                note_thinking(reasoning, started)  # stream died mid-thinking
            console.print("[red](empty response)[/red]")
            return
        # Remember the answer: without this, the next turn's context has the
        # user's question but no reply, and the model re-explains everything
        # from scratch instead of building on what it already said.
        messages.append({"role": "assistant", "content": content})
        return
    console.print("[red]Stopped: too many tool rounds.[/red]")
