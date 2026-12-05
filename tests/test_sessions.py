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


def run_all():
    for name, fn in sorted(globals().items()):
        if name.startswith("test_"):
            fn()
            print(f"ok {name}")


if __name__ == "__main__":
    run_all()
