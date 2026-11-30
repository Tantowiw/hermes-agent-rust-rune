//! Repository tasks for the Hermes Rune client. Run with `cargo xtask <task>`.
//!
//! - `check-portable [--install] [--strict]`: keep `crates/*` portable (see `portable.rs`).
//! - `gen-contract`: regenerate `crates/hermes-wire/src/generated.rs` from the OpenRPC catalog and
//!   `contract/allowlist.txt` (see `contract.rs`).
//! - `check-drift`: fail when that generated file is stale.

mod contract;
mod portable;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("check-portable") => portable::check_portable(flag("--install"), flag("--strict")),
        Some("gen-contract") => contract::gen_contract(),
        Some("check-drift") => contract::check_drift(),
        _ => {
            eprintln!("usage: cargo xtask <check-portable [--install] [--strict] | gen-contract | check-drift>");
            ExitCode::from(2)
        }
    }
}
