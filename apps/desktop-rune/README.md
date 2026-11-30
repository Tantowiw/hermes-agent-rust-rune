# Hermes desktop client (Rust / Rune)

A native Hermes client in Rust on [Rune](https://github.com/anomalyco/rune), with no Electron and
no webview. It talks to an unchanged Hermes gateway (local, over SSH, or by URL). The plan, the
phases and the open decisions are in [IMPLEMENTATION-PLAN.md](IMPLEMENTATION-PLAN.md).

Status: **Fase 2a** (a daily-use chat: sessions, transcript, composer, prompts), in progress; see the plan.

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

## Bumping Rune

Rune is pre-release. `rune`, `rune-kit` and every `[patch.crates-io]` entry in `Cargo.toml` use
one `dev` revision. To bump, read Rune's root `Cargo.toml` at the new revision, copy its
`[patch.crates-io]` list, move all lines to the new rev together, and match `rust-toolchain.toml`
to Rune's.
