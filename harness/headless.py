"""Headless mode: run one task fully autonomously, print a summary.

No interactive prompts, no confirmation gates — the model runs its tool
loop from start to end and the final answer is written to stdout.

Usage:
    python harness/main.py --headless "fix the failing tests"
    python harness/main.py --headless "refactor X" --context notes.md
    python harness/main.py --headless "deploy" --permissions override

Permissions: headless defaults to `override` — every command runs, no
gates. Pass `--permissions <mode>` (allow|excluded|override) to restrict
it; because no human is there to answer y/n prompts, anything not
approved by that mode is denied and the denial is fed back to the model
so it can adapt.
"""
import json
import os
import sys
import time

if __package__ in (None, ""):  # run as a script
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from harness.config import THINK_ARG, cfg
from harness import subagents, tools
from harness.guard import Guard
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

    guard = Guard(HEADLESS_ROUNDS)
    while guard.next_round():
        nudge = guard.wrap_up_needed()
        if nudge:
            messages.append({"role": "system", "content": nudge})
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
        for call in tool_calls:
            try:
                args = json.loads(call.function.arguments)
                if not isinstance(args, dict):
                    raise TypeError("not an object")
            except (json.JSONDecodeError, TypeError) as e:
                command, output = "", f"(bad tool arguments: {e})"
            else:
                if call.function.name in ("spawn_subagent", "subagent_status"):
                    command = call.function.name
                    output = subagents.handle_tool(call.function.name, args)
                else:
                    command = args.get("command", "")
                    # headless has nobody to ask: deny what the mode doesn't approve
                    if not tools.approved(command):
                        output = (f"(denied: '{command.splitlines()[0][:60]}' is not "
                                  "permitted in headless mode; use a different approach)")
                    else:
                        output = run_bash(command)
            output = guard.check(command, output)
            print(f"  $ {command.splitlines()[0][:80]}" if command else "  (tool call)",
                  file=sys.stderr)
            messages.append({"role": "tool", "tool_call_id": call.id, "content": output})

    _err(f"stopped after {HEADLESS_ROUNDS} tool rounds without a final answer")
    return content.strip() or "(no summary)"


def main(argv: list[str]) -> None:
    args = [a for a in argv[1:] if a != "--headless"]

    # Headless is autonomous by default: every command runs, no gates.
    tools.mode = "override"
    if "--permissions" in args:
        i = args.index("--permissions")
        if i + 1 >= len(args) or args[i + 1] not in tools.MODES:
            _err(f"--permissions needs one of: {'|'.join(tools.MODES)}")
            raise SystemExit(2)
        tools.mode = args[i + 1]
        del args[i:i + 2]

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
        _err(f'usage: main.py --headless "task" [--context file] [--permissions {"|".join(tools.MODES)}]')
        raise SystemExit(2)

    started = time.time()
    summary = run_headless(" ".join(args), context)
    if subagents.AGENTS:
        print("waiting for subagents…", file=sys.stderr)
        subagents.wait_all()
    print()
    print(summary)  # only the summary goes to stdout; progress goes to stderr
    print(f"\n[headless: done in {time.time() - started:.0f}s]", file=sys.stderr)


if __name__ == "__main__":
    main(sys.argv)
