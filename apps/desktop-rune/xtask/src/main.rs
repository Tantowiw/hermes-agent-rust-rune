//! Repository tasks for the Hermes Rune client. Run with `cargo xtask <task>`.
//!
//! - `check-portable [--install] [--strict]`: keep `crates/*` portable (plan §2.4).
//!   1. For each core crate and each target (the three desktop triples plus wasm32, iOS and
//!      Android), `cargo tree -p <crate> --target <t> -e normal` must not reach a native-only
//!      crate or an async runtime. `cargo tree -p` resolves features for that crate alone, so a
//!      feature an app binary turns on does not hide or fake a violation.
//!   2. Each core crate must `cargo check` for wasm32, and the non-UI ones for iOS and Android.
//!      A target that is not installed is skipped with a notice; `--install` adds it, and
//!      `--strict` (CI) fails on any skip.
//!
//!   Std IO and clock calls (`std::fs`, `std::net`, `std::process`, `std::thread::spawn`,
//!   `Instant::now`) compile fine for wasm32, so `crates/clippy.toml` forbids them instead; CI's
//!   `cargo clippy -D warnings` enforces it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Crates the portable core must never pull in: native IO stacks and every async runtime.
/// Drivers in `platform/` and app binaries may use them.
const FORBIDDEN: &[&str] = &[
    // async runtimes and executors
    "tokio",
    "async-std",
    "smol",
    "async-io",
    "async-executor",
    "async-global-executor",
    "async-process",
    // native IO stacks
    "reqwest",
    "hyper",
    "tokio-tungstenite",
    "tungstenite",
    "portable-pty",
    "cpal",
    "wry",
    "wasmtime",
    "zbus",
];

const WASM: &str = "wasm32-unknown-unknown";
const IOS: &str = "aarch64-apple-ios";
const ANDROID: &str = "aarch64-linux-android";
const DESKTOP: &[&str] = &["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"];

/// Core crates that hold UI (Rune) code. They are checked for wasm32 only until Fase 10, when
/// mobile targets join (plan §2.4).
const UI_CRATES: &[&str] = &["hermes-ui"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("check-portable") => check_portable(flag("--install"), flag("--strict")),
        _ => {
            eprintln!("usage: cargo xtask check-portable [--install] [--strict]");
            ExitCode::from(2)
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().map(Path::to_path_buf).unwrap_or_default()
}

fn cargo() -> Command {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    cmd.current_dir(workspace_root());
    cmd
}

/// Names of the directories under `crates/` that hold a crate (directory name = package name).
fn core_crates(root: &Path) -> Vec<String> {
    let mut crates: Vec<String> = std::fs::read_dir(root.join("crates"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("Cargo.toml").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    crates.sort();
    crates
}

/// Packages `krate` reaches through normal edges when built for `target`.
fn dependencies(krate: &str, target: &str) -> Result<BTreeSet<String>, String> {
    let out = cargo()
        .args(["tree", "--locked", "-q", "-p", krate, "--target", target, "-e", "normal", "--prefix", "none"])
        .args(["-f", "{p}"])
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo tree -p {krate} --target {target} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| *name != krate)
        .map(str::to_owned)
        .collect())
}

fn installed_targets() -> Option<BTreeSet<String>> {
    let out = Command::new("rustup")
        .current_dir(workspace_root())
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect())
}

fn check_portable(install: bool, strict: bool) -> ExitCode {
    let root = workspace_root();
    let core = core_crates(&root);
    if core.is_empty() {
        eprintln!("FAIL no crates found under crates/");
        return ExitCode::FAILURE;
    }
    println!("core crates: {}", core.join(", "));
    let mut failed = false;

    // 1. Dependency graph, per crate and target.
    let targets: Vec<&str> = DESKTOP.iter().copied().chain([WASM, IOS, ANDROID]).collect();
    for krate in &core {
        for target in &targets {
            if UI_CRATES.contains(&krate.as_str()) && (*target == IOS || *target == ANDROID) {
                continue;
            }
            match dependencies(krate, target) {
                Ok(deps) => {
                    let hits: Vec<&str> = FORBIDDEN.iter().copied().filter(|f| deps.contains(*f)).collect();
                    if !hits.is_empty() {
                        failed = true;
                        println!("FAIL {krate} ({target}): depends on {}", hits.join(", "));
                    }
                }
                Err(e) => {
                    failed = true;
                    println!("FAIL {e}");
                }
            }
        }
    }
    if !failed {
        println!("ok   no native-only crates or async runtimes on {}", targets.join(", "));
    }

    // 2. cargo check per portable target.
    let mut installed = installed_targets();
    if installed.is_none() {
        println!("{} rustup not found: cannot list or install targets", if strict { "FAIL" } else { "warn" });
        failed |= strict;
    }
    let mut checked = 0;
    for target in [WASM, IOS, ANDROID] {
        let crates: Vec<&str> =
            core.iter().map(String::as_str).filter(|c| target == WASM || !UI_CRATES.contains(c)).collect();
        let present = installed.as_ref().is_some_and(|set| set.contains(target));
        if !present {
            let added = install
                && Command::new("rustup")
                    .current_dir(&root)
                    .args(["target", "add", target])
                    .status()
                    .is_ok_and(|s| s.success());
            if added {
                if let Some(set) = installed.as_mut() {
                    set.insert(target.to_owned());
                }
            } else {
                println!(
                    "{} {target}: not installed{}",
                    if strict { "FAIL" } else { "skip" },
                    if install { " and could not be added" } else { " (run with --install)" }
                );
                failed |= strict;
                continue;
            }
        }
        let mut cmd = cargo();
        cmd.args(["check", "--locked", "--target", target]);
        for c in &crates {
            cmd.args(["-p", c]);
        }
        let ok = cmd.status().is_ok_and(|s| s.success());
        println!("{} {target}: {}", if ok { "ok  " } else { "FAIL" }, crates.join(", "));
        failed |= !ok;
        checked += 1;
    }
    if checked == 0 {
        println!("FAIL no portable target was checked");
        failed = true;
    }

    if failed {
        println!("check-portable: FAILED");
        ExitCode::FAILURE
    } else {
        println!("check-portable: ok");
        ExitCode::SUCCESS
    }
}
