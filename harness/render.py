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


def note_thinking(text: str, started: float) -> None:
    """Print the full thinking, in grey, and leave it on screen."""
    text = text.strip() if text else ""
    if not text:
        return  # empty/whitespace thinking: nothing to show
    console.print()
    console.print(Text("◌ " + text, style=DIM))
    console.print(f"[{DIM}]◌ thought for {time.time() - started:.0f}s[/]")
    console.print()
