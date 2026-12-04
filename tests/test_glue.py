"""Unit tests for the streamed tool-call reassembly (glue_tool_call).

Run from the repo root:  ./venv/bin/python tests/test_glue.py
"""
import os
import sys
from types import SimpleNamespace as Piece

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from harness.provider import glue_tool_call  # noqa: E402


def merge(pieces):
    calls = {}
    for p in pieces:
        glue_tool_call(calls, p)
    return calls


def test_multi_fragment_single_call():
    calls = merge([
        Piece(index=0, id="call_1", function=Piece(name="bash", arguments=None)),
        Piece(index=0, id=None, function=Piece(name=None, arguments='{"comm')),
        Piece(index=0, id=None, function=Piece(name=None, arguments='and": "ls"}')),
    ])
    assert calls == {0: {"id": "call_1", "name": "bash", "args": '{"command": "ls"}'}}, calls


def test_two_interleaved_calls_keep_index_order():
    calls = merge([
        Piece(index=0, id="a", function=Piece(name="bash", arguments='{"command"')),
        Piece(index=1, id="b", function=Piece(name="bash", arguments='{"command"')),
        Piece(index=0, id=None, function=Piece(name=None, arguments=': "ls"}')),
        Piece(index=1, id=None, function=Piece(name=None, arguments=': "pwd"}')),
    ])
    assert calls[0]["args"] == '{"command": "ls"}'
    assert calls[1]["args"] == '{"command": "pwd"}'
    assert sorted(calls) == [0, 1]


def test_missing_index_defaults_to_zero():
    calls = merge([Piece(index=None, id="x", function=Piece(name="bash", arguments="{}"))])
    assert calls[0] == {"id": "x", "name": "bash", "args": "{}"}


def test_fragment_without_function_is_ignored():
    calls = merge([Piece(index=0, id="x", function=None)])
    assert calls == {0: {"id": "x", "name": "", "args": ""}}


if __name__ == "__main__":
    for name, fn in sorted(globals().items()):
        if name.startswith("test_"):
            fn()
            print(f"PASS {name}")
    print("all tests passed")
