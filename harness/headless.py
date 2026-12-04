"""Headless mode: run one task fully autonomously, print a summary.

No interactive prompts, no confirmation gates — the model runs its tool
loop from start to end and the final answer is written to stdout.

Usage:
    python harness/main.py --headless "fix the failing tests"
    python harness/main.py --headless "refactor X" --context notes.md
"""
import json
import os
import sys
import time

if __package__ in (None, ""):  # run as a script
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from harness.config import THINK_ARG, cfg
from harness.provider import SYSTEM, TOOLS, client, glue_tool_call
from harness.tools import run_bash

# Autonomous runs need more room than a chatty interactive session.
HEADLESS_ROUNDS = int(cfg.get("headless_max_rounds", 40))

SUMMARY_INSTRUCTION = (
    "Work fully autonomously until the task is complete. You will not be "
    "asked anything mid-run, so never stop to ask questions — make the "
    "reasonable decision yourself. When you are done, end with a final "
    "message that is a concise summary of exactly what you did and what "
    "the result was."
)


def _err(msg: str) -> None:
    print(f"harness: {msg}", file=sys.stderr)


def run_headless(prompt: str, context: str | None = None) -> str:
    """Execute the task end-to-end. Returns the model's final summary."""
    content = ""
    messages = [{"role": "system", "content": SYSTEM + "\n\n" + SUMMARY_INSTRUCTION}]
    user_parts = []
    if context:
        user_parts.append(f"<context>\n{context}\n</context>")
    user_parts.append(prompt)
    messages.append({"role": "user", "content": "\n\n".join(user_parts)})

    for _round in range(HEADLESS_ROUNDS):
        extra = {THINK_ARG: cfg["thinking_level"]} if cfg.get("thinking_level") else {}
        try:
            resp = client.chat.completions.create(
                model=cfg["model"],
                messages=messages,
                tools=TOOLS,
                stream=False,  # no UI to stream into; plain call is simpler
                extra_body=extra,
            )
        except Exception as e:  # provider/network errors: fail loudly, exit code
            _err(f"provider error: {e}")
            raise SystemExit(1)

        msg = resp.choices[0].message
        content = msg.content or ""
        tool_calls = msg.tool_calls or []

        if not tool_calls:
            return content.strip()  # done — model produced a final answer

        messages.append({
            "role": "assistant",
            "content": content or None,
            "tool_calls": [
                {"id": c.id, "type": "function",
                 "function": {"name": c.function.name, "arguments": c.function.arguments}}
                for c in tool_calls
            ],
        })
        for call in tool_calls:  # autonomous: every command runs, no confirm()
            try:
                args = json.loads(call.function.arguments)
                command = args.get("command", "") if isinstance(args, dict) else str(args)
            except (json.JSONDecodeError, TypeError) as e:
                command, output = "", f"(bad tool arguments: {e})"
            else:
                output = run_bash(command)
            # quiet progress line so callers can see it's alive
            print(f"  $ {command.splitlines()[0][:80]}" if command else "  (tool call)",
                  file=sys.stderr)
            messages.append({"role": "tool", "tool_call_id": call.id, "content": output})

    _err(f"stopped after {HEADLESS_ROUNDS} tool rounds without a final answer")
    return content.strip() or "(no summary)"


def main(argv: list[str]) -> None:
    args = argv[1:]
    context = None
    if "--context" in args:
        i = args.index("--context")
        if i + 1 >= len(args):
            _err("--context needs a file argument")
            raise SystemExit(2)
        path = args[i + 1]
        del args[i:i + 2]
        try:
            context = open(path).read()
        except OSError as e:
            _err(f"cannot read context file: {e}")
            raise SystemExit(2)
    if not args:
        _err('usage: main.py --headless "task" [--context file]')
        raise SystemExit(2)

    started = time.time()
    summary = run_headless(" ".join(args), context)
    print()
    print(summary)  # only the summary goes to stdout; progress goes to stderr
    print(f"\n[headless: done in {time.time() - started:.0f}s]", file=sys.stderr)


if __name__ == "__main__":
    main(sys.argv)
