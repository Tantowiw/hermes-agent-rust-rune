"""Inventory the gateway events the Python backend can publish (plan Fase 0, step 5).

Walks gateway/ and tui_gateway/ with `ast` and collects event names from these shapes:

1. a keyword argument `event_type="x.y"` in any call;
2. a string argument (any position) to a callee whose name contains `publish`, `emit` or
   `broadcast` (`_publish_execution`, `_emit`, `_broadcast_global_event`, ...). Dotted names
   always count; a dot-less name counts only when the catalog has it (`error`, `notice`);
3. a dict literal with a `"type": "x.y"` entry that also has a `"payload"` or `"session_id"` key;
4. `broadcast_plugin_event(owner, "name", ...)`, recorded as `plugin.<id>.name`;
5. `<expr> + ".suffix"` passed to an emitter, recorded as `*.suffix` (e.g. `*.settled`).

It compares the result with the OpenRPC catalog (`x-notifications`) and the hand-typed events in
`apps/shared/src/gateway-events.ts`, and writes `contract/event-inventory.json` (files, not line
numbers, so the report does not go stale on every edit). Heuristic by design: names built from
variables are invisible, so a catalog event the scan does not find is not suspicious; a name the
scan finds outside both catalogs is.

Run from the repo root (no third-party imports):

    python3 -I apps/desktop-rune/tools/event_inventory.py
"""

from __future__ import annotations

import ast
import json
import re
import sys
from pathlib import Path

DOTTED = re.compile(r"^[a-z][a-z0-9_]*(\.[a-z0-9_]+)+$")
BARE = re.compile(r"^[a-z][a-z0-9_]*$")
EMITTER = re.compile(r"publish|emit|broadcast", re.IGNORECASE)


def call_name(func: ast.expr) -> str:
    if isinstance(func, ast.Name):
        return func.id
    if isinstance(func, ast.Attribute):
        return func.attr
    return ""


def const_str(node: ast.AST | None) -> str | None:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    return None


def scan(root: Path, catalog: set[str]) -> dict[str, list[str]]:
    found: dict[str, set[str]] = {}

    def add(name: str, path: Path) -> None:
        found.setdefault(name, set()).add(path.as_posix())

    def event_name(node: ast.AST) -> str | None:
        value = const_str(node)
        if value is None:
            return None
        if DOTTED.match(value) or (BARE.match(value) and value in catalog):
            return value
        return None

    for base in ("gateway", "tui_gateway"):
        for path in sorted((root / base).rglob("*.py")):
            if "tests" in path.parts or path.name.startswith("test_"):
                continue
            try:
                tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
            except (SyntaxError, UnicodeDecodeError):
                continue
            rel = path.relative_to(root)
            for node in ast.walk(tree):
                if isinstance(node, ast.Call):
                    callee = call_name(node.func)
                    for kw in node.keywords:
                        if kw.arg == "event_type" and (name := event_name(kw.value)):
                            add(name, rel)
                    # API observers (Responses streaming, runs SSE), "never part of the shared
                    # viewer event stream" (gateway/session_api_turn.py).
                    if callee.startswith("publish_api_"):
                        continue
                    if callee == "broadcast_plugin_event":
                        if len(node.args) > 1 and (name := const_str(node.args[1])):
                            add(f"plugin.<id>.{name}", rel)
                        continue
                    if EMITTER.search(callee):
                        for arg in node.args:
                            if name := event_name(arg):
                                add(name, rel)
                            elif (
                                isinstance(arg, ast.BinOp)
                                and isinstance(arg.op, ast.Add)
                                and (suffix := const_str(arg.right))
                                and suffix.startswith(".")
                            ):
                                add(f"*{suffix}", rel)
                elif isinstance(node, ast.Dict):
                    keys = {const_str(k) for k in node.keys if k is not None}
                    if "type" in keys and keys & {"payload", "session_id"}:
                        for k, v in zip(node.keys, node.values):
                            if k is not None and const_str(k) == "type" and (name := event_name(v)):
                                add(name, rel)
    return {name: sorted(paths) for name, paths in sorted(found.items())}


def is_pattern(name: str) -> bool:
    """A recorded name that stands for a family (`plugin.<id>.x`, `*.settled`)."""
    return "<id>" in name or name.startswith("*")


def openrpc_notifications(root: Path) -> set[str]:
    doc = json.loads((root / "apps/shared/src/gateway-contract.openrpc.json").read_text(encoding="utf-8"))
    return {n["name"] if isinstance(n, dict) else n for n in doc.get("x-notifications", [])}


def hand_typed(root: Path) -> set[str]:
    text = (root / "apps/shared/src/gateway-events.ts").read_text(encoding="utf-8")
    return set(re.findall(r"'([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)'", text))


def main() -> int:
    root = Path(__file__).resolve().parents[3]
    catalog = openrpc_notifications(root)
    manual = hand_typed(root)
    emitted = scan(root, catalog)
    concrete = {n for n in emitted if not is_pattern(n)}

    report = {
        "generated_from": "apps/desktop-rune/tools/event_inventory.py",
        "note": "Names built from variables are invisible to the scan; catalog events it does not list are expected.",
        "counts": {
            "found_in_python": len(emitted),
            "openrpc_notifications": len(catalog),
            "hand_typed_in_gateway_events_ts": len(manual),
        },
        "found_not_in_openrpc_nor_hand_typed": sorted(concrete - catalog - manual),
        "found_hand_typed_only": sorted((concrete & manual) - catalog),
        "patterns": sorted(n for n in emitted if is_pattern(n)),
        "events": emitted,
    }
    out = root / "apps/desktop-rune/contract/event-inventory.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    c = report["counts"]
    print(f"found in Python: {c['found_in_python']}, OpenRPC: {c['openrpc_notifications']}, hand-typed: {c['hand_typed_in_gateway_events_ts']}")
    print("found, not in OpenRPC nor hand-typed:", ", ".join(report["found_not_in_openrpc_nor_hand_typed"]) or "-")
    print("found, hand-typed only:", ", ".join(report["found_hand_typed_only"]) or "-")
    print("patterns:", ", ".join(report["patterns"]) or "-")
    print(f"wrote {out.relative_to(root)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
