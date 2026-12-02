# Hermes desktop client (Rust / Rune)

A native Hermes client in Rust on [Rune](https://github.com/anomalyco/rune), with no Electron and
no webview. It talks to an unchanged Hermes gateway (local, over SSH, or by URL). The plan, the
phases and the open decisions are in [IMPLEMENTATION-PLAN.md](IMPLEMENTATION-PLAN.md).

Status: **Fase 2b** (full chat: REST, i18n, connection manager, models/providers and profiles so far; Fase 3, Bot Mode, is next, see the plan) on top of **Fase 2a** (a daily-use chat: sessions, transcript, composer, prompts), whose dogfooding and signed release are still open.

## Layout

| Path | What |
|---|---|
| `crates/hermes-platform` | Effects the core asks for and inputs drivers report. No IO, no async. |
| `crates/hermes-proto` | Sans-IO JSON-RPC channel for the gateway socket: correlation, handshake, heartbeat. |
| `crates/hermes-ui` | Rune views. Platform-free. |
| `apps/hermes-desktop` | Desktop binary (macOS, Windows, Linux). Wiring only. |
| `xtask` | Repository tasks (`cargo xtask ...`). |

Everything under `crates/` must stay portable to wasm32, iOS and Android. CI enforces it.

## Develop

Needs `rustup`; the pinned toolchain (`rust-toolchain.toml`, same as Rune's) installs on first use.

```bash
cargo run -p hermes-desktop
```

```bash
cargo test --workspace
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

Render a screen headless (debug builds):

```bash
cargo run -p hermes-desktop -- --snap target/shell.png --scene dark
```

Every screen has a golden picture (`apps/hermes-desktop/golden/`, one per scene and window size).
`cargo xtask golden` renders the scenes headless from fixture state and compares them; on macOS
only, because text rasterises differently on each OS (elsewhere it says so and passes). CI runs it
on its macOS runner and keeps the pictures it got when they differ. After a change that is meant to
move pixels, update them on a Mac, look at the PNG diff, and commit it with the change:

```bash
cargo xtask golden --update
```

`--scene NAME` limits either to one scene. A new screen is a fixture in `crates/hermes-ui/src/scenes.rs`
(registered in `SCENES`, which also feeds the accessibility test) and, if it must hold at phone width,
a name in `NARROW` in `xtask/src/golden.rs`.

Check the portable core (add `--install` to fetch the iOS and Android std):

```bash
cargo xtask check-portable
```

When the GitHub macOS runner is unavailable (the `build + test (macos-latest)` job stays queued with no runner
for more than about 15 minutes, or is cancelled with no steps), run that job on a Mac instead. It checks a commit out into a clean temporary worktree and runs the job's
steps in order (fmt, drift, strings, ledger, clippy, test with the gateway's locked Python dependencies, a second
build that must compile nothing, goldens):

```bash
apps/desktop-rune/scripts/ci-macos.sh        # HEAD, or pass a ref
```

Report its result as local evidence for that commit, not as a green GitHub job.

## Text and languages

Every sentence a view shows is in a catalog, `crates/hermes-text/i18n/<area>/<locale>.json` (flat key to
message, `en` the source; `{{name}}` placeholders; `base.one` / `base.other` for counts). A view asks for
it with `t!(s, "area.key")`, `tf!(s, "area.key", name = value)` or `tn!(s, "area.count", n)`, and a typo is
a build error. What the model has to say is a `Msg` (a key and its values), which the view renders in
the app's language (a value may itself be a `Text`, said in the same language). A test build fails
when a message is rendered with a placeholder left empty or a value it has no place for. A language is
added by a folder file per area and a line in `locales.json`; the `pseudo` feature adds a test locale
(longer, accented) that the layout tests render, in which no sentence of the `en` catalog may still
show. `cargo xtask check-strings` fails when a view holds a sentence of its own, or the model or the
bridge hands English to a view as `Text::raw`/`Failure::new` (`// i18n-ok: why` marks the rare one that
must stay); what it cannot see is listed at the top of `xtask/src/strings.rs`.

## The composer, slash commands and the queue

A line that starts with `/name` is a command, never a prompt (`crates/hermes-model/src/slash.rs`): a
table of what the app does itself, opens a picker for or leaves to the gateway
(`slash/table.rs`) decides first, the session's `commands.catalog` adds skills, plugin and quick
commands, and the gateway runs them (`slash.exec`, then `command.dispatch` for the directives). The
theme and the pickers (`/skin`, `/model`, `/resume`) are the window's. `Up` and `Down` walk the
messages sent before, `Up` in an empty field opens the newest queued prompt for editing
(`prompt.replace_queued`), `Cmd+Shift+K` takes the next one, a paste of more than 3,000 characters is
an attachment, a pasted link an `@url:` reference, and the paperclip opens the system file dialog
(the `native-file-dialog` feature of Rune, enabled in `apps/hermes-desktop`). Enter and Escape answer
the card at the front only when nothing has the focus: an Enter in the message field sends the
message and can never approve a command.

## The parity ledger and the recordings

`PARITY.md` lists what the Electron app, the bundled plugins and the gateway offer and where each
area stands here (a phase, "out of scope", or "not scheduled"). It is generated, and the decision
about each area is in `contract/parity-map.txt`:

```bash
cargo xtask parity-ledger           # regenerate PARITY.md
cargo xtask parity-ledger --check   # what CI runs: fails on a stale ledger or an area with no decision
```

A new area upstream has no line in the map, so the check fails (workflow `desktop-rune-ledger`)
until someone gives it a status.

`crates/hermes-wire/tests/fixtures/` holds real frames and HTTP answers recorded from an isolated
gateway (a temporary `HERMES_HOME` and `HOME`, a mock LLM; nothing of the user's is touched):

```bash
cargo xtask record-fixtures --hermes PATH             # recorded.json (Fase 1 and 2a flows)
cargo xtask record-fixtures --part 2b --hermes PATH   # recorded-2b.json and recorded-rest.json
```

`PATH` is a launcher for this checkout's Hermes (`PYTHONPATH=<checkout> python3 -m hermes_cli.main`
from a Python with Hermes's dependencies); without it the installed Hermes is used, which may not
serve every method.

## Bumping Rune

Rune is pre-release. `rune`, `rune-kit` and every `[patch.crates-io]` entry in `Cargo.toml` use
one `dev` revision. To bump, read Rune's root `Cargo.toml` at the new revision, copy its
`[patch.crates-io]` list, move all lines to the new rev together, and match `rust-toolchain.toml`
to Rune's.
