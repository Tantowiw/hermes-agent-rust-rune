"""A tiny OpenAI-compatible inference server for spike S2 (no third-party imports).

GET  /v1/models            -> one model, `mock-model`
POST /v1/chat/completions  -> a canned reply, streamed word by word as SSE when `stream` is true

Usage: `mock_llm.py PORT [WORDS] [DELAY_SECONDS] [script]`. It binds 127.0.0.1 only, on PORT (0
picks a free one), and prints `PORT <n>` on stdout once listening. The streamed reply is WORDS words
long (default 120) with DELAY_SECONDS between words (default 0.03), long enough for spike S2 to drop
its socket mid-stream. Run with `python3 -I`.

With `script` (the fixture recorder, `f1-record`), a marker in the latest user message picks the
turn instead of the canned text:
- `[pikir]`: reasoning (`reasoning_content`) streamed before the answer;
- `[galat]`: the provider refuses the request (HTTP 400);
- `[panjang]`: an 80-word answer, slow enough to steer and interrupt;
- `[todo]`, `[terminal]`, `[bahaya]`, `[tanya]`: one tool call (`todo_list`, a harmless `echo`, an
  `rm -rf` of a path that does not exist, which approval mode `manual` stops for the user, and
  `clarify` with choices), then, once the tool result is in the conversation, a short answer.
The tool names offered in each request are appended to `tools.log` next to this process's cwd.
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
SCRIPT = False


def _text(content) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if isinstance(part, dict))
    return ""


def scripted_user(body: dict) -> str:
    """The latest user message, empty once a tool result follows it."""
    messages = body.get("messages") or []
    if messages and messages[-1].get("role") == "tool":
        return ""
    return next((_text(m.get("content")) for m in reversed(messages) if m.get("role") == "user"), "")


def scripted_turn(body: dict) -> tuple[str, str, dict | None]:
    """(reasoning, answer, tool call) for the scripted turn this request is in."""
    messages = body.get("messages") or []
    if messages and messages[-1].get("role") == "tool":
        return "", "Selesai: hasil alat sudah diterima.", None
    user = scripted_user(body)
    calls = {
        "[todo]": ("todo_list", {"todos": [
            {"id": "1", "content": "Rekam frame gateway", "status": "in_progress"},
            {"id": "2", "content": "Uji parse hermes-wire", "status": "pending"}]}),
        "[terminal]": ("terminal", {"command": "for i in 1 2 3; do echo rekam-$i; sleep 1; done"}),
        "[bahaya]": ("terminal", {"command": "rm -rf ./hermes-rune-record-tidak-ada"}),
        "[tanya]": ("clarify", {"questions": [{"question": "Pilih warna untuk tema?",
                                               "choices": ["biru", "hijau"]}]}),
    }
    for marker, (name, args) in calls.items():
        if marker in user:
            # Text before the call: the turn's interim message.
            return "", "Saya cek dulu.", {"name": name, "arguments": json.dumps(args)}
    if "[panjang]" in user:
        return "", " ".join(reply_words()[:80]), None
    if "[pikir]" in user:
        return "Pengguna meminta penalaran; saya menimbang dua langkah dulu.", "Jawaban setelah berpikir.", None
    return "", "Jawaban singkat dari LLM tiruan.", None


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
        if SCRIPT and "[galat]" in scripted_user(body):
            self._json(400, {"error": {"message": "mock provider rejects this prompt",
                                       "type": "invalid_request_error", "code": "mock_rejected"}})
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
        if SCRIPT:
            with open("tools.log", "a", encoding="utf-8") as log:
                names = [t.get("function", {}).get("name") for t in body.get("tools") or []]
                log.write(json.dumps(names) + "\n")
            reasoning, answer, call = scripted_turn(body)
            for word in reasoning.split(" ") if reasoning else []:
                chunk({"reasoning_content": word + " "})
                time.sleep(DELAY)
            if call is not None:
                chunk({"content": answer})
                chunk({"tool_calls": [{"index": 0, "id": f"call_{created}", "type": "function",
                                       "function": {"name": call["name"], "arguments": call["arguments"]}}]})
                chunk({}, "tool_calls")
            else:
                # A long answer streams slowly enough to steer, queue behind and interrupt.
                pace = max(DELAY, 0.1) if len(answer.split(" ")) > 40 else DELAY
                for i, word in enumerate(answer.split(" ")):
                    chunk({"content": word if i == 0 else " " + word})
                    time.sleep(pace)
                chunk({}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
            self.close_connection = True
            return
        for i, word in enumerate(reply_words()):
            chunk({"content": word if i == 0 else " " + word})
            time.sleep(DELAY)
        chunk({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        self.close_connection = True


def main() -> int:
    global WORDS, DELAY, SCRIPT
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    if len(sys.argv) > 2:
        WORDS = max(1, int(sys.argv[2]))
    if len(sys.argv) > 3:
        DELAY = max(0.0, float(sys.argv[3]))
    SCRIPT = len(sys.argv) > 4 and sys.argv[4] == "script"
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"PORT {server.server_address[1]}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
