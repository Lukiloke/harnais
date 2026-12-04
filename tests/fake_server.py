"""Fake OpenAI-compatible streaming server for testing the harness offline.

If the user message contains "run", the first response is a `bash` tool call
(so the confirmation gate can be tested); otherwise it streams thinking+answer.
"""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json


def sse(delta):
    return json.dumps({"choices": [{"index": 0, "delta": delta}]})


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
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

        if "run" in last and not tool_call_round:
            send({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                                  "function": {"name": "bash",
                                               "arguments": '{"command": "touch /tmp/harness_probe"}'}}]})
        elif tool_call_round:
            for part in ["The command ", "ran fine."]:
                send({"content": part})
        else:
            for part in ["Deciding how", " to answer: ", last, " — simple, no tools."]:
                send({"reasoning_content": part})
            for part in ["Python", " is a **programming** language.\n\n",
                         "- easy to learn\n- huge ecosystem\n\n",
                         "```python\nprint('hello')\n```\n\nThat's the gist!"]:
                send({"content": part})
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


HTTPServer(("127.0.0.1", 8765), Handler).serve_forever()
