//! Repository tasks for the Hermes Rune client. Run with `cargo xtask <task>`.
//!
//! - `check-portable [--install]`: keep `crates/*` portable (plan §2.4). Fails when a core crate
//!   depends, directly or transitively, on a native-only crate, or does not `cargo check` for the
//!   portable targets. Targets that are not installed are skipped with a notice unless
//!   `--install` adds them (CI passes it).

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Crates the portable core must never pull in (plan §2.4). Drivers in `platform/` and app
/// binaries may use them.
const FORBIDDEN: &[&str] = &[
    "tokio",
    "async-std",
    "smol",
    "reqwest",
    "tokio-tungstenite",
    "tungstenite",
    "portable-pty",
    "cpal",
    "wry",
    "wasmtime",
];

const WASM: &str = "wasm32-unknown-unknown";
const IOS: &str = "aarch64-apple-ios";
const ANDROID: &str = "aarch64-linux-android";

/// Core crates that hold UI (Rune) code. They are checked for wasm32 only until Fase 10, when
/// mobile targets join (plan §2.4).
const UI_CRATES: &[&str] = &["hermes-ui"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-portable") => check_portable(args.iter().any(|a| a == "--install")),
        _ => {
            eprintln!("usage: cargo xtask check-portable [--install]");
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

/// `cargo metadata`, resolved for one target so `cfg`-gated dependencies that never build there
/// do not count.
fn metadata_for(target: &str) -> Result<Value, String> {
    let out = cargo()
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", target])
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cannot parse cargo metadata: {e}"))
}

fn host_target() -> Option<String> {
    let out = Command::new("rustc").current_dir(workspace_root()).arg("-vV").output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
}

fn check_portable(install: bool) -> ExitCode {
    let root = workspace_root();
    let Some(host) = host_target() else {
        eprintln!("cannot read the host target from rustc -vV");
        return ExitCode::FAILURE;
    };

    let mut failed = false;

    // 1. Forbidden dependencies, following normal (not dev or build) edges only, resolved for the
    //    host and every portable target: the core stays free of them on native too.
    let mut core = BTreeMap::new();
    for target in [host.as_str(), WASM, IOS, ANDROID] {
        let meta = match metadata_for(target) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        };
        core = core_crates(&meta, &root.join("crates"));
        let graph = normal_dep_graph(&meta);
        let names = package_names(&meta);
        for (id, name) in &core {
            let hits: BTreeSet<&str> = reachable(&graph, id)
                .iter()
                .filter_map(|dep| names.get(dep).map(String::as_str))
                .filter(|dep| FORBIDDEN.contains(dep))
                .collect();
            if !hits.is_empty() {
                failed = true;
                let hits = hits.into_iter().collect::<Vec<_>>().join(", ");
                println!("FAIL {name} ({target}): depends on native-only {hits}");
            }
        }
    }
    if core.is_empty() {
        eprintln!("no crates found under crates/");
        return ExitCode::FAILURE;
    }
    println!("core crates: {}", core.values().cloned().collect::<Vec<_>>().join(", "));
    if !failed {
        println!("ok   no native-only dependencies on {host}, {WASM}, {IOS}, {ANDROID}");
    }

    // 2. cargo check per portable target.
    let installed = installed_targets();
    for target in [WASM, IOS, ANDROID] {
        let crates: Vec<&str> =
            core.values().map(String::as_str).filter(|c| target == WASM || !UI_CRATES.contains(c)).collect();
        if !installed.contains(target) {
            if install {
                let ok = Command::new("rustup")
                    .current_dir(&root)
                    .args(["target", "add", target])
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    failed = true;
                    println!("FAIL cannot install target {target}");
                    continue;
                }
            } else {
                println!("skip {target}: not installed (run with --install)");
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
    }

    if failed {
        println!("check-portable: FAILED");
        ExitCode::FAILURE
    } else {
        println!("check-portable: ok");
        ExitCode::SUCCESS
    }
}

/// Workspace members whose manifest lives under `crates_dir`, by package id.
fn core_crates(meta: &Value, crates_dir: &Path) -> BTreeMap<String, String> {
    let members: BTreeSet<&str> =
        meta["workspace_members"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["id"].as_str().is_some_and(|id| members.contains(id)))
        .filter(|p| p["manifest_path"].as_str().is_some_and(|m| Path::new(m).starts_with(crates_dir)))
        .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["name"].as_str()?.to_owned())))
        .collect()
}

fn package_names(meta: &Value) -> BTreeMap<String, String> {
    meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["name"].as_str()?.to_owned())))
        .collect()
}

/// Package id -> ids it depends on through a normal edge on any platform.
fn normal_dep_graph(meta: &Value) -> BTreeMap<String, Vec<String>> {
    let mut graph = BTreeMap::new();
    for node in meta["resolve"]["nodes"].as_array().into_iter().flatten() {
        let Some(id) = node["id"].as_str() else { continue };
        let deps = node["deps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["dep_kinds"].as_array().into_iter().flatten().any(|k| k["kind"].is_null()))
            .filter_map(|d| d["pkg"].as_str().map(str::to_owned))
            .collect();
        graph.insert(id.to_owned(), deps);
    }
    graph
}

fn reachable(graph: &BTreeMap<String, Vec<String>>, start: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([start.to_owned()]);
    while let Some(id) = queue.pop_front() {
        for dep in graph.get(&id).into_iter().flatten() {
            if seen.insert(dep.clone()) {
                queue.push_back(dep.clone());
            }
        }
    }
    seen
}

fn installed_targets() -> BTreeSet<String> {
    Command::new("rustup")
        .current_dir(workspace_root())
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_owned).collect())
        .unwrap_or_default()
}
