"""Unit tests for session persistence (harness/sessions.py).

Run from the repo root:  ./venv/bin/python tests/test_sessions.py
"""
import json
import os
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from harness import sessions  # noqa: E402


def test_sanitize_drops_unanswered_tool_calls():
    msgs = [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "thinking", "tool_calls":
            [{"id": "c1", "type": "function",
              "function": {"name": "bash", "arguments": "{}"}}]},
        # process died here — no tool result for c1
    ]
    out = sessions.sanitize(msgs)
    assert [m["role"] for m in out] == ["user", "assistant"], out
    assert out[1] == {"role": "assistant", "content": "thinking"}
    assert "tool_calls" not in out[1]


def test_sanitize_keeps_complete_tool_exchange():
    msgs = [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": None, "tool_calls":
            [{"id": "c1", "type": "function",
              "function": {"name": "bash", "arguments": "{}"}},
             {"id": "c2", "type": "function",
              "function": {"name": "bash", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "one"},
        {"role": "tool", "tool_call_id": "c2", "content": "two"},
    ]
    assert sessions.sanitize(msgs) == msgs


def test_sanitize_partial_results_keeps_answered_drops_orphans():
    msgs = [
        {"role": "assistant", "content": "partial", "tool_calls":
            [{"id": "c1", "type": "function",
              "function": {"name": "bash", "arguments": "{}"}},
             {"id": "c2", "type": "function",
              "function": {"name": "bash", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "one"},
        # c2 never answered
        {"role": "user", "content": "next"},
    ]
    out = sessions.sanitize(msgs)
    assert out == [{"role": "assistant", "content": "partial"},
                   {"role": "user", "content": "next"}]


def test_sanitize_drops_garbage_and_orphan_tool_message():
    msgs = ["nope", 42, {"role": "tool", "tool_call_id": "x", "content": "orphan"},
            {"role": "assistant"}, {"content": "no role"},
            {"role": "user", "content": "real"}]
    assert sessions.sanitize(msgs) == [{"role": "user", "content": "real"}]


def test_sanitize_always_returns_something():
    assert sessions.sanitize([]) == [{"role": "user", "content": "(restored session)"}]
    assert sessions.sanitize([None, {}, []]) == \
        [{"role": "user", "content": "(restored session)"}]


def test_save_load_roundtrip_with_settings():
    with tempfile.TemporaryDirectory() as d:
        old, sessions.DIR = sessions.DIR, d
        try:
            msgs = [{"role": "system", "content": "old-system"},
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "hello"}]
            path = sessions.save(msgs, "t.json", {"thinking_level": "low",
                                                  "permissions": "excluded"})
            assert path and os.path.exists(path)
            out_settings: dict = {}
            loaded = sessions.load(path, out_settings)
            from harness.provider import SYSTEM
            assert loaded[0] == {"role": "system", "content": SYSTEM}  # forced
            assert loaded[1:] == msgs[1:]
            assert out_settings["thinking_level"] == "low"
        finally:
            sessions.DIR = old


def test_load_rejects_bad_files():
    with tempfile.TemporaryDirectory() as d:
        old, sessions.DIR = sessions.DIR, d
        try:
            cases = {
                "broken.json": b"{not json",
                "wrongversion.json": json.dumps(
                    {"version": 99, "messages": []}).encode(),
                "noversion.json": b"{}",
                "nomessages.json": json.dumps({"version": 1}).encode(),
            }
            for name, raw in cases.items():
                p = os.path.join(d, name)
                with open(p, "wb") as f:
                    f.write(raw)
                try:
                    sessions.load(p)
                    raise AssertionError(f"{name} should have failed")
                except ValueError:
                    pass
        finally:
            sessions.DIR = old


def test_save_is_atomic_and_cleans_temp():
    with tempfile.TemporaryDirectory() as d:
        old, sessions.DIR = sessions.DIR, d
        try:
            sessions.save([{"role": "user", "content": "a"}], "t.json")
            sessions.save([{"role": "user", "content": "b"}], "t.json")
            with open(os.path.join(d, "t.json")) as f:
                assert json.load(f)["messages"][0]["content"] == "b"
            assert not [n for n in os.listdir(d) if n.startswith(".tmp-")]
        finally:
            sessions.DIR = old


def test_list_sessions_and_named():
    with tempfile.TemporaryDirectory() as d:
        old, sessions.DIR = sessions.DIR, d
        try:
            assert sessions.list_sessions() == []
            sessions.save([], "a.json")
            sessions.save([], "b.json")
            names = [n for _, n in sessions.list_sessions()]
            assert names == ["b.json", "a.json"]  # newest first
            assert not [n for n in os.listdir(d) if n.startswith(".tmp-")]
        finally:
            sessions.DIR = old
    assert sessions.named("My Cool Session!!") == "my-cool-session.json"
    assert sessions.named("///").endswith(".json")  # falls back to timestamp


def test_autosave_name_from_first_prompt():
    msgs = [{"role": "system", "content": "s"},
            {"role": "user", "content": "Fix the failing tests!\nsecond line"}]
    n = sessions.autosave_name(msgs)
    stem = n[:-5]
    assert "fix-the-failing-tests" in stem, n
    assert len(stem.split("-")[0]) == 8  # date stamp prefix
    # non-string / missing content is skipped, timestamp-only fallback
    assert sessions.autosave_name([]).endswith(".json")
    assert sessions.autosave_name([{"role": "user"}, {"role": "user", "content": 5}]) \
        .endswith(".json")
    # no slug-worthy characters -> timestamp-only name
    bare = sessions.autosave_name([{"role": "user", "content": "///"}])
    import re as _re
    assert _re.fullmatch(r"\d{8}-\d{6}(?:-[\w-]+)?\.json", bare), bare
    assert bare == bare[:14] + bare[14:]  # timestamp-only: no slug segment
    assert len(bare) == 20 or bare[15] == "-"  # "YYYYMMDD-HHMMSS.json" is 20 chars


def test_find_exact_and_substring():
    with tempfile.TemporaryDirectory() as d:
        old, sessions.DIR = sessions.DIR, d
        try:
            sessions.save([], "20250107-1015-fix-the-tests.json")
            sessions.save([], "20250107-1100-other.json")
            # substring match finds the timestamped file
            assert sessions.find("fix-the-tests").endswith("fix-the-tests.json")
            assert sessions.find("fix").endswith("fix-the-tests.json")  # sorted first
            assert sessions.find("other").endswith("other.json")
            assert sessions.find("nope-xyz") is None
        finally:
            sessions.DIR = old


def run_all():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_"):
            fn()
            print(f"ok {name}")


if __name__ == "__main__":
    run_all()
