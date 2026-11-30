"""Serve every control-socket vector on the gateway's own listener, for `tests/control.rs`.

Usage: control_server.py <vectors.json> <base dir>. For vector i it lays out `<base>/v<i>` as
`tests/gateway/test_control_socket_vectors.py` does, configures a real `GatewayControlServer` the
same way, and starts it (the real POSIX bind: `gateway.sock` in the home, or the private temp
socket and `gateway.sock.path` pointer when the path is too long). The peer check is the real one,
except for a vector whose peer is `none`, whose server sees no verified peer.

The caller gives it a private `TMPDIR` (the fallback sockets land there) and a temporary
`HOME`/`HERMES_HOME`. It prints one JSON line, the manifest (per vector: the server's home, the filled request line and
reply, the client half), then serves until stdin closes, stops every server (removing its socket
and pointer) and exits.
"""

import asyncio
import json
import sys
from pathlib import Path

from gateway.control_resolve import resolve_profile_handler
from gateway.control_socket import GatewayControlServer
from gateway.runtime_bootstrap import TicketStore

_BOOT_SHA = "1" * 40
_WILDCARDS = {"$TICKET", "$INSTALL_SHA", "$VERBS"}


def _layout(base: Path) -> dict[str, str]:
    root = base / "mux" / ".hermes"
    (root / "profiles" / "work").mkdir(parents=True)
    (root / "config.yaml").write_text("model: {default: m}\n", encoding="utf-8")
    solo = base / "solo"
    solo.mkdir()
    # Private homes whatever the umask (a 002 umask makes them group-writable: the client hands
    # those to the CLI).
    for home in (solo, root, root / "profiles" / "work"):
        home.chmod(0o700)
    return {"$OTHER_INSTANCE": "instance-before-restart", "$INSTANCE": "instance-now", "$BOOT_SHA": _BOOT_SHA,
            "$FOREIGN": str((base / "elsewhere").resolve()), "$HOME": str(solo.resolve()),
            "$ROOT": str(root.resolve()), "$SEC": str((root / "profiles" / "work").resolve())}


def _fill(value, names):
    if isinstance(value, str):
        if value in _WILDCARDS:
            return value
        for name in sorted(names, key=len, reverse=True):
            value = value.replace(name, names[name])
        return value
    if isinstance(value, list):
        return [_fill(v, names) for v in value]
    if isinstance(value, dict):
        return {k: _fill(v, names) for k, v in value.items()}
    return value


def _server(spec: dict) -> GatewayControlServer:
    server = GatewayControlServer(Path(spec["home"]))
    server.ticket_store = TicketStore(spec["instance_id"], frozenset(spec["profile_ids"]))
    if "identify" in spec and "resolve-profile" not in spec.get("without_verbs", []):
        server.resolve_handler = resolve_profile_handler(lambda: dict(spec["identify"]))
    if spec.get("update_marker"):
        (Path(spec["home"]) / ".hermes-update-in-progress").touch()
    if spec["peer"] != "same-user":
        server._posix_peer_subject = lambda writer: None
    return server


async def main(vectors_file: Path, base: Path) -> None:
    vectors = json.loads(vectors_file.read_text(encoding="utf-8"))["vectors"]
    servers, manifest = [], []
    try:
        for i, vector in enumerate(vectors):
            names = _layout(base / f"v{i:02d}")
            spec = _fill(vector["server"], names)
            server = _server(spec)
            if not await server.start():
                raise SystemExit(f"{vector['name']}: the control socket did not start")
            servers.append(server)
            raw = (_fill(vector["request_raw"], names) if "request_raw" in vector
                   else json.dumps(_fill(vector["request"], names)))
            manifest.append({"name": vector["name"], "home": spec["home"], "raw": raw,
                             "request": _fill(vector.get("request"), names),
                             "reply": _fill(vector["reply"], names),
                             "client": _fill(vector.get("client"), names)})
        print(json.dumps(manifest), flush=True)
        await asyncio.to_thread(sys.stdin.read)
    finally:
        for server in servers:
            await server.stop()


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1]), Path(sys.argv[2])))
