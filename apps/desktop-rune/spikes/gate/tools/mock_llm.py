"""A tiny OpenAI-compatible inference server for spike S2 (no third-party imports).

GET  /v1/models            -> one model, `mock-model`
POST /v1/chat/completions  -> a canned reply, streamed word by word as SSE when `stream` is true

Usage: `mock_llm.py PORT [WORDS] [DELAY_SECONDS]`. It binds 127.0.0.1 only, on PORT (0 picks a
free one), and prints `PORT <n>` on stdout once listening. The streamed reply is WORDS words long
(default 120) with DELAY_SECONDS between words (default 0.03), long enough for spike S2 to drop
its socket mid-stream. Run with `python3 -I`.
"""

from __future__ import annotations

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = "mock-model"
REPLY = (
    "Halo dari LLM tiruan spike S2. Gateway menerima prompt, membangun konteks, "
    "lalu mengalirkan jawaban ini kata demi kata sebagai message.delta ke klien Rust."
)


WORDS = 120
DELAY = 0.03


def reply_words() -> list[str]:
    base = REPLY.split(" ")
    return [base[i % len(base)] for i in range(WORDS)]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):  # noqa: A002 - BaseHTTPRequestHandler signature
        pass

    def _json(self, status: int, body: dict) -> None:
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):  # noqa: N802 - http.server naming
        if self.path.rstrip("/").endswith("/v1/models"):
            self._json(200, {"object": "list", "data": [{"id": MODEL, "object": "model", "owned_by": "mock"}]})
        else:
            self._json(404, {"error": {"message": "not found"}})

    def do_POST(self):  # noqa: N802 - http.server naming
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        if not self.path.rstrip("/").endswith("/v1/chat/completions"):
            self._json(404, {"error": {"message": "not found"}})
            return
        created = int(time.time())
        if not body.get("stream"):
            self._json(200, {
                "id": "chatcmpl-mock", "object": "chat.completion", "created": created, "model": MODEL,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": " ".join(reply_words())},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 30, "total_tokens": 40},
            })
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()

        def chunk(delta: dict, finish: str | None = None) -> None:
            payload = {
                "id": "chatcmpl-mock", "object": "chat.completion.chunk", "created": created, "model": MODEL,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(f"data: {json.dumps(payload)}\n\n".encode())
            self.wfile.flush()

        chunk({"role": "assistant", "content": ""})
        for i, word in enumerate(reply_words()):
            chunk({"content": word if i == 0 else " " + word})
            time.sleep(DELAY)
        chunk({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        self.close_connection = True


def main() -> int:
    global WORDS, DELAY
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    if len(sys.argv) > 2:
        WORDS = max(1, int(sys.argv[2]))
    if len(sys.argv) > 3:
        DELAY = max(0.0, float(sys.argv[3]))
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"PORT {server.server_address[1]}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
