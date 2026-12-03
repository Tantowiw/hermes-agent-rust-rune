//! `cargo xtask golden [--update] [--scene NAME]`: every scene of `hermes-desktop`, rendered
//! headless (`--snap`, fixed size, scale and time, fixture state, no gateway), against the PNGs
//! committed in `apps/hermes-desktop/golden/`.
//!
//! Text rasterisation differs between operating systems, so the goldens are pinned to **macOS**:
//! on any other OS the check says so and passes (`--update` refuses). A failure leaves the
//! picture it got in `target/golden-actual/<scene>.png` beside the expected one's name; an
//! intended change is accepted with `--update` and reviewed as a PNG diff.

use crate::portable::workspace_root;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

/// Window size in points, device scale and virtual time of every capture.
const SIZE: &str = "960x640";
const SCALE: &str = "1";
const AT: &str = "1";
/// A phone-width window: these scenes are also captured at it (`<scene>@narrow.png`), where the
/// list and the session take turns.
const NARROW_SIZE: &str = "390x700";
const NARROW: &[&str] = &[
    "ready",
    "empty-session",
    "streaming",
    "tools",
    "model-picker",
    "model-picker-applying",
    "model-confirm",
    "composer",
    "composer-busy",
    "composer-slash",
    "compress-dialog",
    "compress-result",
    "composer-attachments",
    "queue",
    "approval",
    "clarify",
    "clarify-multi",
    "secret",
    "waiting-elsewhere",
    "settings-connections",
    "settings-narrow-nav",
    "settings-new-ssh",
    "settings-edit-headers",
    "settings-delete-confirm",
    "settings-models",
    "settings-models-login",
    "settings-models-disconnect",
    "settings-models-main-confirm",
    "settings-profiles",
    "settings-profile-create",
    "settings-profile-create-error",
    "settings-profile-delete",
    "settings-profile-edit",
    "profile-switcher",
    "bots-many",
    "bots-sections",
    "bots-passive",
];

pub fn golden(args: &[String]) -> ExitCode {
    let update = args.iter().any(|a| a == "--update");
    let only: Vec<&str> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--scene")
        .filter_map(|(i, _)| args.get(i + 1))
        .map(String::as_str)
        .collect();
    if !cfg!(target_os = "macos") {
        if update {
            eprintln!("golden: the pictures are pinned to macOS; update them there");
            return ExitCode::FAILURE;
        }
        println!("golden: skipped (the pictures are pinned to macOS)");
        return ExitCode::SUCCESS;
    }
    let root = workspace_root();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(&cargo).current_dir(&root).args(["build", "--quiet", "-p", "hermes-desktop"]).status();
    if !built.is_ok_and(|s| s.success()) {
        eprintln!("golden: hermes-desktop did not build");
        return ExitCode::FAILURE;
    }
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let app = target.join("debug/hermes-desktop");
    let scenes = match Command::new(&app).arg("--list-scenes").output() {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect::<Vec<_>>()
        }
        _ => {
            eprintln!("golden: cannot list the scenes of {}", app.display());
            return ExitCode::FAILURE;
        }
    };
    let golden_dir = root.join("apps/hermes-desktop/golden");
    let actual_dir = target.join("golden-actual");
    if let Err(e) = std::fs::create_dir_all(&golden_dir).and_then(|()| std::fs::create_dir_all(&actual_dir)) {
        eprintln!("golden: {e}");
        return ExitCode::FAILURE;
    }
    let unknown: Vec<&&str> = only.iter().filter(|o| !scenes.iter().any(|s| s == **o)).collect();
    if !unknown.is_empty() {
        eprintln!("golden: no such scene: {unknown:?}");
        return ExitCode::FAILURE;
    }
    // Every capture this run makes: (name, size).
    let mut captures: Vec<(String, &str)> = Vec::new();
    for scene in scenes.iter().filter(|s| only.is_empty() || only.contains(&s.as_str())) {
        captures.push((scene.clone(), SIZE));
        if NARROW.contains(&scene.as_str()) {
            captures.push((format!("{scene}@narrow"), NARROW_SIZE));
        }
    }
    let (mut failed, mut checked) = (Vec::new(), 0);
    for (name, size) in &captures {
        let scene = name.split('@').next().unwrap_or(name);
        let out = actual_dir.join(format!("{name}.png"));
        // A render that exits 0 without writing must not compare the previous run's picture.
        let _ = std::fs::remove_file(&out);
        let shot = Command::new(&app)
            .args(["--scene", scene, "--snap"])
            .arg(&out)
            .args(["--size", size, "--scale", SCALE, "--at", AT, "--settle"])
            .stderr(std::process::Stdio::null())
            .status();
        let got = std::fs::read(&out).unwrap_or_default();
        if !shot.is_ok_and(|s| s.success()) || got.is_empty() {
            failed.push(format!("{name}: the render failed"));
            continue;
        }
        let expected = golden_dir.join(format!("{name}.png"));
        checked += 1;
        if update {
            if let Err(e) = std::fs::write(&expected, &got) {
                failed.push(format!("{name}: {e}"));
            }
            continue;
        }
        match std::fs::read(&expected) {
            Ok(want) if want == got => {}
            Ok(want) => failed.push(format!(
                "{name}: differs ({} bytes, expected {}); the picture it got is {}",
                got.len(),
                want.len(),
                out.display()
            )),
            Err(_) => failed.push(format!("{name}: no golden yet (run `cargo xtask golden --update`)")),
        }
    }
    // A golden no scene makes any more is a leftover (a renamed or removed scene): `--update` drops
    // it, a check names it. Only a full run can tell.
    if only.is_empty() {
        let made: Vec<String> = captures.iter().map(|(n, _)| format!("{n}.png")).collect();
        for entry in std::fs::read_dir(&golden_dir).into_iter().flatten().flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.ends_with(".png") && !made.contains(&file) {
                if update {
                    let _ = std::fs::remove_file(entry.path());
                } else {
                    failed.push(format!("{file}: no scene makes it (run `cargo xtask golden --update`)"));
                }
            }
        }
    }
    if checked == 0 {
        eprintln!("golden: no scene matched");
        return ExitCode::FAILURE;
    }
    if failed.is_empty() {
        println!("golden: {checked} scenes {}", if update { "written" } else { "match" });
        return ExitCode::SUCCESS;
    }
    for f in &failed {
        eprintln!("golden: {f}");
    }
    ExitCode::FAILURE
}
