"""Serve the gateway's own `profiles.*` handlers over JSON lines, for `tests/roster.rs`.

Each request line is `{"method": ..., "params": {...}}` and is answered by the real handler of
`tui_gateway/methods_profiles.py` from this repo, as `{"result": ...}` or `{"error": {...}}`; the
first line printed is `{"ready": true}`. The caller gives it a temporary `HOME`/`HERMES_HOME`, so
every profile it creates or writes lives there.
"""

import json
import os
import sys

# The gateway keeps stdout for its own frames and points `sys.stdout` at stderr: keep a private
# handle on the real one for the replies.
_out = os.fdopen(os.dup(1), "w", encoding="utf-8")

from tui_gateway import server  # noqa: E402  (after the stdout handle above)


def reply(obj):
    _out.write(json.dumps(obj, default=str) + "\n")
    _out.flush()


reply({"ready": True})
for line in sys.stdin:
    request = json.loads(line)
    answer = server._methods[request["method"]]("r", request.get("params") or {})
    reply({k: v for k, v in answer.items() if k in ("result", "error")})
