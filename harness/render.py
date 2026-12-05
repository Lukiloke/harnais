import time

from rich.console import Console, ConsoleDimensions, Group
from rich.panel import Panel
from rich.text import Text

from harness import __version__, statusbar
from harness.config import cfg


class StatusConsole(Console):
    """Console that shares its territory with the anchored status bar and
    input row.

    content_reserved_rows() shorter than the terminal while the bar is
    active, so streamed Live output is trimmed above the reserved rows
    (input row + gap + bar) instead of overwriting them. The bar is redrawn
    after every print (cheap) so it survives clears and picks up config
    changes like /think instantly — including during streaming, because
    rich Live refreshes go through Console.print too. Interactive reads
    (y/n gates, pickers) get their echo row accounted for so the anchored
    input row never drifts."""

    @property
    def size(self) -> ConsoleDimensions:
        size = super().size
        if statusbar.active():
            return ConsoleDimensions(size.width,
                                     max(1, size.height - statusbar.content_reserved_rows()))
        return size

    def input(self, prompt="", **kwargs) -> str:
        result = super().input(prompt, **kwargs)
        statusbar.after_interactive_line()
        return result

    def print(self, *args, **kwargs) -> None:
        super().print(*args, **kwargs)
        statusbar.repaint()

    def clear(self, home: bool = True) -> None:
        statusbar.invalidate()  # a full clear wipes the bar line
        super().clear(home)


console = StatusConsole()

# ── Look & feel ──────────────────────────────────────────────────────────────
ACCENT = "medium_purple"
DIM = "grey37"

BANNER = Text.from_markup(
    rf"""[{ACCENT}]
                                         ██╗██╗
██╗  ██╗ █████╗ ██████╗ ███╗   ██╗ █████╗ ██╗███████╗
██║  ██║██╔══██╗██╔══██╗████╗  ██║██╔══██╗██║██╔════╝
███████║███████║██████╔╝██╔██╗ ██║███████║██║███████╗
██╔══██║██╔══██║██╔══██╗██║╚██╗██║██╔══██║██║╚════██║
██║  ██║██║  ██║██║  ██║██║ ╚████║██║  ██║██║███████║
╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═╝╚═╝  ╚═══╝╚═╝  ╚═╝╚══════╝

[/{ACCENT}][{DIM}]   {cfg['model']} · v{__version__} · /exit to quit[/{DIM}]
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
