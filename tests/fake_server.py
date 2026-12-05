"""Fake OpenAI-compatible server for testing the harness offline.

Handles both streaming (SSE) and non-streaming (JSON) chat completions â
the interactive harness streams, headless mode does not.

Behaviour (driven by the last user message):
  contains "fail"  -> HTTP 500 (provider-error path)
  contains "run"   -> first response is a `bash` tool call, then a final answer
  otherwise        -> streams/plain-sends thinking + a markdown answer
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import time


def sse(delta):
    return json.dumps({"choices": [{"index": 0, "delta": delta}]})


def plain(message, finish):
    return json.dumps({
        "id": "chatcmpl-fake",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": "fake",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if body.get("stream"):
            return self._stream(body)
        return self._plain(body)

    # ── non-streaming (headless) ─────────────────────────────────────────────
    def _plain(self, body):
        roles = [m["role"] for m in body["messages"]]
        last = body["messages"][-1]["content"] or ""
        tool_round = "tool" in roles

        if "Tool budget exhausted" in str(body["messages"]):
            message = {"role": "assistant",
                       "content": "Summary: attempted the task, stopped at the tool budget."}
            payload = plain(message, "stop").encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if "fail" in last:
            self.send_response(500)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error": {"message": "boom"}}')
            return

        nudged = any(m["role"] == "system" and "round(s) left" in (m["content"] or "")
                     for m in body["messages"])
        repeat_warn = any(m["role"] == "tool" and "warning: you already ran"
                          in (m["content"] or "") for m in body["messages"])
        with open("/tmp/fake_trace", "a") as tr:
            tr.write(f"nudge={nudged} repeat={repeat_warn}\n")

        if "loop" in str(body["messages"]) and not nudged:
            message = {"role": "assistant", "content": None, "tool_calls": [{
                "id": "call_loop", "type": "function",
                "function": {"name": "bash", "arguments": '{"command": "echo same"}'},
            }]}
            finish = "tool_calls"
        elif "spawn" in last and not tool_round:
            message = {"role": "assistant", "content": None, "tool_calls": [{
                "id": "call_spawn", "type": "function",
                "function": {"name": "spawn_subagent", "arguments":
                             '{"name": "scout", "task": "run probe", '
                             '"context": "cwd is a test repo"}'},
            }]}
            finish = "tool_calls"
        elif "check" in last and not tool_round:
            message = {"role": "assistant", "content": None, "tool_calls": [{
                "id": "call_status", "type": "function",
                "function": {"name": "subagent_status", "arguments": "{}"},
            }]}
            finish = "tool_calls"
        elif "run" in last and not tool_round:
            message = {"role": "assistant", "content": None, "tool_calls": [{
                "id": "call_1", "type": "function",
                "function": {"name": "bash",
                             "arguments": '{"command": "touch /tmp/harness_probe"}'},
            }]}
            finish = "tool_calls"
        else:
            message = {"role": "assistant",
                       "content": f"The command ran fine. Done with: {last[-120:]}"}
            finish = "stop"

        payload = plain(message, finish).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    # ── streaming (interactive) ──────────────────────────────────────────────
    def _stream(self, body):
        roles = [m["role"] for m in body["messages"]]
        tool_call_round = "tool" in roles
        last = body["messages"][-1]["content"]

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def send(delta):
            data = f"data: {sse(delta)}\n\n".encode()
            self.wfile.write(f"{len(data):X}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()
            if "slow" in last:
                time.sleep(1.0)  # keep the turn open: queueing tests need a busy window

        if "run" in last and not tool_call_round:
            send({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                                  "function": {"name": "bash",
                                               "arguments": '{"command": "touch /tmp/harness_probe"}'}}]})
        elif tool_call_round:
            for part in ["The command ", "ran fine."]:
                send({"content": part})
        else:
            for part in ["Deciding how", " to answer: ", last, " â simple, no tools."]:
                send({"reasoning_content": part})
            for part in ["Python", " is a **programming** language.\n\n",
                         "- easy to learn\n- huge ecosystem\n\n",
                         "```python\nprint('hello')\n```\n\nThat's the gist!"]:
                send({"content": part})
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


def make_server(port: int = 0) -> ThreadingHTTPServer:
    """Bind an ephemeral port so tests never collide with a running instance.
    Threaded: an interrupted client abandons its connection mid-stream, and
    the next request must not queue behind it."""
    return ThreadingHTTPServer(("127.0.0.1", port), Handler)


if __name__ == "__main__":
    print("fake server on http://127.0.0.1:8765/v1", flush=True)
    HTTPServer(("127.0.0.1", 8765), Handler).serve_forever()
