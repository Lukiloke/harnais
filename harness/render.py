import time

from rich.console import Console, Group
from rich.padding import Padding
from rich.panel import Panel
from rich.text import Text

from harness.config import cfg

console = Console()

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
╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═══╝╚═╝  ╚═╝╚══════╝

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


def status_band() -> Text:
    """One-line status band for the bottom of the screen during processing:
    model, permission modes, folder, and live subagent states."""
    import os

    from harness import subagents, tools

    base = "on #241b35 fg:#cfc3e6"          # dark purple, soft lilac
    alert = "on #4a1420 fg:#ff9d9d bold"    # red alert while approval pending

    home = os.path.expanduser("~")
    cwd = os.getcwd().replace(home, "~", 1)

    t = Text(style=base)
    t.append(f" {cfg['model']} │ perms:{tools.mode} │ think:{cfg.get('thinking_level') or 'off'}")
    if subagents.DEFAULT_MODE != tools.mode:
        t.append(f" │ sub:{subagents.DEFAULT_MODE}")
    if subagents.AGENTS:
        marks = {"running": "▸", "waiting": "⏸", "done": "✓", "error": "✗"}
        t.append(" │")
        for a in subagents.AGENTS.values():
            style = alert if a.status == "waiting" else base
            t.append(f" {marks[a.status]} {a.name}", style=style)
            if a.status not in ("done", "error"):
                t.append(f":{a.status}", style=style)
    if subagents.waiting_any():
        t.append("  ⏸ needs approval — press Enter, then answer", style=alert)
    t.append(f" │ {cwd}")
    if subagents.waiting_any():
        t.append("  ⏸ needs approval — press Enter, then answer", style=alert)
    t.append(f" │ {cwd}")
    if t.cell_len > console.width:
        t = t[:console.width]
    elif t.cell_len < console.width:
        t.pad_right(console.width - t.cell_len)
    return t


class Band:
    """Live-friendly renderable that re-renders the status band on refresh."""

    def __rich_console__(self, console, options):
        yield status_band()


def note_thinking(text: str, started: float) -> None:
    """Print the full thinking, in grey, and leave it on screen."""
    text = text.strip() if text else ""
    if not text:
        return  # empty/whitespace thinking: nothing to show
    console.print()
    console.print(Text("◌ " + text, style=DIM))
    console.print(f"[{DIM}]◌ thought for {time.time() - started:.0f}s[/]")
    console.print()
