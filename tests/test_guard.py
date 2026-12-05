"""Unit tests for the Guard's round budget (harness/guard.py).

Run from the repo root:  ./venv/bin/python tests/test_guard.py
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from harness.guard import Guard  # noqa: E402


def rounds_until_stop(g: Guard, novel: bool) -> int:
    """Drive the guard, simulating rounds whose results are novel (or not)."""
    out = []
    while g.next_round() and g.round <= 500:
        out.append(g.check("cmd", f"out-{g.round}" if novel else "same"))
    return len(out)


def test_stops_at_base_budget_when_stuck():
    """Repeating results = no progress: no extension past the base budget."""
    g = Guard(5)
    n = rounds_until_stop(g, novel=False)
    assert n == 5, n


def test_extends_while_progressing():
    """Novel results keep coming: budget extends until the hard cap."""
    g = Guard(5)
    n = rounds_until_stop(g, novel=True)
    assert n == 15, n  # base 5, extended twice (3x hard cap)


def test_progress_requires_novel_results():
    """No results at all (or all repeats) never earns an extension."""
    g = Guard(5)
    for _ in range(5):
        assert g.next_round()
        g.check("cmd", "same")  # repeated result: not novel
    assert not g.next_round(), "stuck agent got an extension"


def test_wrap_up_nudge_fires_again_after_extension():
    g = Guard(6, nudge_before=2)
    for i in range(6):  # exhaust the first budget, novel results each round
        assert g.next_round()
        g.check("cmd", f"out-{i}")
    assert g.wrap_up_needed() is not None
    assert g.wrap_up_needed() is None  # once per budget
    # round 7 is past the budget -> extension, fresh nudge allowance
    assert g.next_round()
    assert g.max_rounds == 12
    # still far from the new cap: no nudge yet (plenty of budget left)
    assert g.wrap_up_needed() is None
    # near the new cap (round >= 12 - 2): the nudge fires again
    while g.round < g.max_rounds - g.nudge_before:
        assert g.next_round()
        g.check("cmd", f"out-{g.round}")
    assert g.wrap_up_needed() is not None, "extended budget got no new nudge"


def test_check_flags_repeats():
    g = Guard(10)
    first = g.check("ls", "files")
    second = g.check("ls", "files")
    assert first == "files"
    assert "warning: you already ran" in second


def test_session_settings_roundtrip_cwd():
    """_settings() records the cwd; _apply_settings() restores it."""
    import tempfile
    import harness.main as hm

    old_cwd = os.getcwd()
    other = tempfile.mkdtemp(prefix="harnais-cwd-")
    try:
        os.chdir(other)
        settings = hm._settings()
        assert settings["cwd"] == other, settings
        os.chdir(old_cwd)
        hm._apply_settings(settings)
        assert os.getcwd() == other, os.getcwd()
        # a missing directory is skipped without raising
        hm._apply_settings({"cwd": "/nonexistent/harnais-test-dir"})
        assert os.getcwd() == other
        # old session files without cwd keep the current directory
        hm._apply_settings({})
        assert os.getcwd() == other
    finally:
        os.chdir(old_cwd)


def run_all():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_"):
            fn()
            print(f"ok {name}")


if __name__ == "__main__":
    run_all()
