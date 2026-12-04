"""Subagent system: background agents spawned and monitored by the main agent.

Each subagent is a headless-style tool loop running in its own thread with
its own message history. The main agent spawns them with the `spawn_subagent`
tool, gives them a task + context, and polls with `subagent_status`.

Permissions: subagents default to `subagent_permissions` from config.json.
When a subagent hits a command its mode doesn't auto-approve, it pauses and
the request is surfaced as a y/n prompt on the main window (via
pump_permissions(), called between main-agent turns and on the next prompt).
"""
import json
import threading
import time
import uuid

from harness.guard import Guard
from harness import tools
from harness.config import cfg
from harness.render import ACCENT, DIM, console
from harness.tools import run_bash

# Default permission mode for subagents (config.json: "subagent_permissions").
DEFAULT_MODE = cfg.get("subagent_permissions", "excluded")
if DEFAULT_MODE not in tools.MODES:
    DEFAULT_MODE = "excluded"

SUBAGENT_ROUNDS = int(cfg.get("headless_max_rounds", 40))

SUBAGENT_SYSTEM = """You are a subagent working in a Linux terminal, spawned by a \
main coding agent to complete one focused task. You have a `bash` tool.
Work autonomously until the task is complete — nobody will answer questions, \
so make reasonable decisions yourself. Finish with a concise summary of what \
you did and the result."""

TASK_NOTE = ("You are subagent '{name}'. Stay on your task only; "
             "the main agent handles everything else.")

# Called (set by the UI) whenever any subagent changes state, so the
# bottom-bar list refreshes live.
_on_change = lambda: None


def set_notify(fn) -> None:
    global _on_change
    _on_change = fn


class Subagent:
    def __init__(self, name: str, task: str, context: str | None):
        self.id = uuid.uuid4().hex[:8]
        self.name = name
        self.task = task
        self.context = context
        self.mode = DEFAULT_MODE
        self.status = "running"          # running | waiting | done | error
        self.result: str | None = None
        self.pending_command: str | None = None   # set while waiting on y/n
        self.granted = False
        self.event = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def status_line(self) -> str:
        extra = ""
        if self.status == "waiting":
            extra = f" — needs approval: {self.pending_command[:50]}"
        elif self.status == "done":
            extra = f" ({time.strftime('%H:%M:%S')})"
        return f"[{self.id}] {self.name}: {self.status}{extra}"

    # ── the agent loop (runs in its own thread) ──────────────────────────────
    def _run(self) -> None:
        # deferred import: provider imports this module, so it can't be top-level
        from harness.provider import SYSTEM, TOOLS, client

        messages = [{"role": "system", "content": SYSTEM + "\n\n" + SUBAGENT_SYSTEM},
                    {"role": "user", "content": TASK_NOTE.format(name=self.name)
                     + ("\n\n<context>\n" + self.context + "\n</context>" if self.context else "")
                     + "\n\n<task>\n" + self.task + "\n</task>"}]
        guard = Guard(SUBAGENT_ROUNDS)
        while guard.next_round():
            nudge = guard.wrap_up_needed()
            if nudge:
                messages.append({"role": "system", "content": nudge})
            extra = {}
            try:
                resp = client.chat.completions.create(
                    model=cfg["model"], messages=messages, tools=TOOLS,
                    stream=False, extra_body=extra)
            except Exception as e:
                self.status, self.result = "error", f"provider error: {e}"
                _on_change()
                return
            msg = resp.choices[0].message
            content = msg.content or ""
            tool_calls = msg.tool_calls or []
            if not tool_calls:
                self.status, self.result = "done", content.strip() or "(no summary)"
                _on_change()
                return
            messages.append({
                "role": "assistant", "content": content or None,
                "tool_calls": [{"id": c.id, "type": "function",
                                "function": {"name": c.function.name,
                                             "arguments": c.function.arguments}}
                               for c in tool_calls]})
            for call in tool_calls:
                try:
                    args = json.loads(call.function.arguments)
                except (json.JSONDecodeError, TypeError) as e:
                    output = f"(bad tool arguments: {e})"
                    command = ""
                else:
                    command = args.get("command", "") if isinstance(args, dict) else str(args)
                    output = self._run_command(command)
                messages.append({"role": "tool", "tool_call_id": call.id,
                                 "content": guard.check(command, output)})
        self.status = "error"
        self.result = f"stopped after {SUBAGENT_ROUNDS} tool rounds"
        _on_change()

    def _run_command(self, command: str) -> str:
        """Run one bash command under this agent's permission mode; if it isn't
        auto-approved, pause and ask on the main window."""
        if self.mode == "override":
            return run_bash(command)
        if self.mode == "excluded":
            auto_ok = not command.startswith(tools.EXCLUDED_PREFIXES)
        else:  # "allow"
            auto_ok = command.startswith(tools.SAFE_PREFIXES)
        if not auto_ok:
            self.pending_command = command
            self.status = "waiting"
            _on_change()
            self.event.wait()  # main window answers via pump_permissions()
            if not self.granted:
                self.status = "running"
                self.pending_command = None
                return ("(denied by user: use a different approach that doesn't "
                        "need this permission)")
        self.status = "running"
        self.pending_command = None
        return run_bash(command)


# ── Registry ─────────────────────────────────────────────────────────────────
AGENTS: dict[str, Subagent] = {}


def spawn(name: str, task: str, context: str | None = None) -> Subagent:
    agent = Subagent(name, task, context)
    AGENTS[agent.id] = agent
    agent.thread.start()
    _on_change()
    return agent


def wait_all(timeout: float | None = None) -> None:
    """Block until every spawned subagent thread has finished (for headless)."""
    for a in list(AGENTS.values()):
        a.thread.join(timeout)


def waiting_any() -> bool:
    """True if any subagent is paused waiting for permission."""
    return any(a.status == "waiting" for a in AGENTS.values())


def handle_tool(name: str, args: dict) -> str:
    """Tool entry points called from the main agent's chat loop."""
    if name == "spawn_subagent":
        task = (args.get("task") or "").strip()
        if not task:
            return "(error: 'task' is required)"
        agent = spawn((args.get("name") or "subagent").strip() or "subagent",
                      task, (args.get("context") or "").strip() or None)
        return (f"Subagent '{agent.name}' started (id {agent.id}). It works in the "
                f"background; poll with subagent_status to monitor it and collect "
                f"its result when it's done.")
    if name == "subagent_status":
        if not AGENTS:
            return "No subagents have been spawned."
        lines = []
        for a in AGENTS.values():
            line = a.status_line()
            if a.result:
                line += f"\n  result: {a.result[:1500]}"
            lines.append(line)
        return "\n".join(lines)
    return f"(unknown tool: {name})"


def pump_permissions() -> None:
    """Main thread: ask y/n on the main window for every waiting subagent."""
    for agent in list(AGENTS.values()):
        if agent.status != "waiting" or agent.event.is_set():
            continue
        from harness.render import Panel, Text
        console.print(Panel(
            Text(f"{agent.name} (subagent) wants to run:", style=DIM)
            + Text(f"\n$ {agent.pending_command}", style="italic " + ACCENT),
            title="[run? subagent]", title_align="left", border_style="red",
            padding=(0, 1)))
        try:
            yes = console.input(f"[{DIM}]allow? [y/N] [/]").strip().lower() in ("y", "yes")
        except (EOFError, KeyboardInterrupt):
            yes = False
            console.print()
        agent.granted = yes
        agent.status = "running"
        agent.pending_command = None
        agent.event.set()
        _on_change()


def toolbar() -> list[tuple[str, str]]:
    """(kept for API compatibility) — the UI builds its own status band."""
    return []
