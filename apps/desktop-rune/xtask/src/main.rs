//! Repository tasks for the Hermes Rune client. Run with `cargo xtask <task>`.
//!
//! - `check-portable [--install] [--strict]`: keep `crates/*` portable (see `portable.rs`).
//! - `gen-contract`: regenerate `crates/hermes-wire/src/generated.rs` from the OpenRPC catalog and
//!   `contract/allowlist.txt` (see `contract.rs`).
//! - `check-drift`: fail when that generated file is stale.
//! - `golden [--update] [--scene NAME]`: every scene of the app rendered headless against the PNGs
//!   in `apps/hermes-desktop/golden/` (pinned to macOS; see `golden.rs`).
//! - `package-macos [--out DIR]`: the signed `.app`, `.zip` and `.dmg` (see `package.rs`);
//!   `notarize-macos FILE...` submits them to Apple's notary service and staples the dmg.
//! - `record-fixtures [--hermes PATH]`: record real frames from an isolated gateway into
//!   `crates/hermes-wire/tests/fixtures/recorded.json` (runs `spikes/gate`'s `f1-record`).

mod contract;
mod golden;
mod package;
mod portable;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("check-portable") => portable::check_portable(flag("--install"), flag("--strict")),
        Some("gen-contract") => contract::gen_contract(),
        Some("check-drift") => contract::check_drift(),
        Some("record-fixtures") => record_fixtures(&args[1..]),
        Some("golden") => golden::golden(&args[1..]),
        Some("package-macos") => package::package_macos(&args[1..]),
        Some("notarize-macos") => package::notarize_macos(&args[1..]),
        _ => {
            eprintln!(
                "usage: cargo xtask <check-portable [--install] [--strict] | gen-contract | check-drift | \
                 record-fixtures [--hermes PATH] | golden [--update] [--scene NAME] | \
                 package-macos [--out DIR] | notarize-macos FILE...>"
            );
            ExitCode::from(2)
        }
    }
}

/// The fixture the recorder writes and `crates/hermes-wire/tests/recorded.rs` reads.
const RECORDED: &str = "crates/hermes-wire/tests/fixtures/recorded.json";

fn record_fixtures(extra: &[String]) -> ExitCode {
    let root = portable::workspace_root();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = std::process::Command::new(cargo)
        .current_dir(&root)
        .args(["run", "--quiet", "-p", "spike-gate", "--bin", "f1-record", "--", "--out"])
        .arg(root.join(RECORDED))
        .args(extra)
        .status();
    match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("cannot run the recorder: {e}");
            ExitCode::FAILURE
        }
    }
}
