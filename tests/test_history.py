"""Regression test: the model's final answer must stay in the history.

Bug this pins: chat() only appended the assistant message when tool calls
were present; a plain answer was rendered but never stored, so the next
turn's context had the question without the reply and the model started
over ("what is python" followed by re-explaining python on a follow-up).

Runs two streamed turns against a recording HTTP server and asserts the
second request contains the first answer as an assistant message.

Run from the repo root:  ./venv/bin/python tests/test_history.py
"""
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

RECORDED: list[list] = []  # one entry per request: the messages list


class RecordingHandler(BaseHTTPRequestHandler):
    """Chat-completions server that records request bodies and streams a
    plain (no tool calls) answer that names the last user message."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        RECORDED.append(body["messages"])
        last = (body["messages"][-1]["content"] or "").replace("\n", " ")
        answer = f"Answer to: {last}"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        for delta in ({"role": "assistant", "content": answer[:20]},
                      {"content": answer[20:]}):
            data = ("data: " + json.dumps(
                {"choices": [{"index": 0, "delta": delta}]}) + "\n\n").encode()
            self.wfile.write(f"{len(data):X}\r\n".encode() + data + b"\r\n")
        self.wfile.write(b"0\r\n\r\n")

    def log_message(self, *a):  # silence request logs
        pass


def test_answer_stays_in_history() -> None:
    import harness.config as config
    config.cfg.update({"base_url": "", "model": "fake", "api_key": "k",
                       "thinking_level": None})

    server = HTTPServer(("127.0.0.1", 0), RecordingHandler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    config.cfg["base_url"] = f"http://127.0.0.1:{port}/v1"

    # Fresh client pointing at the recording server.
    import importlib
    import harness.provider as provider
    importlib.reload(provider)

    from openai import OpenAI
    provider._client = OpenAI(base_url=config.cfg["base_url"], api_key="k")

    messages = [{"role": "system", "content": provider.SYSTEM}]
    provider.chat(messages, "what is python")
    provider.chat(messages, "is it good for ML?")

    assert len(RECORDED) == 2, f"expected 2 requests, got {len(RECORDED)}"
    roles1 = [m["role"] for m in RECORDED[0]]
    assert roles1 == ["system", "user"], roles1
    roles2 = [m["role"] for m in RECORDED[1]]
    # system, user, assistant(answer!), user — the assistant reply must be there
    assert roles2 == ["system", "user", "assistant", "user"], roles2
    assert RECORDED[1][2]["content"].startswith("Answer to: what is python"), \
        f"first answer missing from history: {RECORDED[1][2]!r}"
    server.shutdown()


if __name__ == "__main__":
    test_answer_stays_in_history()
    print("PASS test_answer_stays_in_history")
