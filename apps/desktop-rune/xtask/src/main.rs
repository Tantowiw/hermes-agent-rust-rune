//! Repository tasks for the Hermes Rune client. Run with `cargo xtask <task>`.
//!
//! - `check-portable [--install] [--strict]`: keep `crates/*` portable (see `portable.rs`).
//! - `gen-contract`: regenerate `crates/hermes-wire/src/generated.rs` from the OpenRPC catalog and
//!   `contract/allowlist.txt` (see `contract.rs`).
//! - `check-drift`: fail when that generated file is stale.
//! - `check-strings`: no view holds a sentence of its own; they all come from the catalog
//!   (`crates/hermes-text/i18n`; see `strings.rs`).
//! - `parity-ledger [--check]`: `PARITY.md`, from the Electron app, the bundled plugins and the
//!   gateway's method families and routers, with a status per area (see `parity.rs`).
//! - `golden [--update] [--scene NAME]`: every scene of the app rendered headless against the PNGs
//!   in `apps/hermes-desktop/golden/` (pinned to macOS; see `golden.rs`).
//! - `package-macos [--out DIR]`: the signed `.app`, `.zip` and `.dmg` (see `package.rs`);
//!   `notarize-macos FILE...` submits them to Apple's notary service and staples the dmg.
//! - `record-fixtures [--part 2b] [--hermes PATH]`: record real frames from an isolated gateway
//!   into `crates/hermes-wire/tests/fixtures/recorded.json` (runs `spikes/gate`'s `f1-record`);
//!   with `--part 2b`, the Fase 2b families into `recorded-2b.json` and the HTTP API answers into
//!   `recorded-rest.json`.

mod contract;
mod golden;
mod package;
mod parity;
mod portable;
mod strings;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("check-portable") => portable::check_portable(flag("--install"), flag("--strict")),
        Some("gen-contract") => contract::gen_contract(),
        Some("check-drift") => contract::check_drift(),
        Some("check-strings") => strings::check_strings(),
        Some("parity-ledger") => parity::parity_ledger(&args[1..]),
        Some("record-fixtures") => record_fixtures(&args[1..]),
        Some("golden") => golden::golden(&args[1..]),
        Some("package-macos") => package::package_macos(&args[1..]),
        Some("notarize-macos") => package::notarize_macos(&args[1..]),
        _ => {
            eprintln!(
                "usage: cargo xtask <check-portable [--install] [--strict] | gen-contract | check-drift | check-strings | \
                 parity-ledger [--check] | record-fixtures [--hermes PATH] | golden [--update] [--scene NAME] | \
                 package-macos [--out DIR] | notarize-macos FILE...>"
            );
            ExitCode::from(2)
        }
    }
}

/// The fixtures the recorder writes and `crates/hermes-wire/tests/recorded*.rs` read.
const RECORDED: &str = "crates/hermes-wire/tests/fixtures/recorded.json";
const RECORDED_2B: &str = "crates/hermes-wire/tests/fixtures/recorded-2b.json";
const RECORDED_REST: &str = "crates/hermes-wire/tests/fixtures/recorded-rest.json";

fn record_fixtures(args: &[String]) -> ExitCode {
    let root = portable::workspace_root();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    // `--part 2b` is this task's own flag; `--hermes PATH` goes to the recorder. Nothing else is
    // accepted: a flag silently dropped would re-record the wrong fixture.
    let (mut part_2b, mut extra) = (false, Vec::new());
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match (arg.as_str(), it.next()) {
            ("--part", Some(part)) if part == "2b" => part_2b = true,
            ("--hermes", Some(path)) => extra.extend(["--hermes".to_owned(), path.clone()]),
            _ => {
                eprintln!("record-fixtures: bad argument {arg:?} (usage: record-fixtures [--part 2b] [--hermes PATH])");
                return ExitCode::from(2);
            }
        }
    }
    let mut command = std::process::Command::new(cargo);
    command.current_dir(&root).args(["run", "--quiet", "-p", "spike-gate", "--bin", "f1-record", "--", "--out"]);
    if part_2b {
        command.arg(root.join(RECORDED_2B)).args(["--part", "2b", "--rest-out"]).arg(root.join(RECORDED_REST));
    } else {
        command.arg(root.join(RECORDED));
    }
    let status = command.args(extra).status();
    match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("cannot run the recorder: {e}");
            ExitCode::FAILURE
        }
    }
}
