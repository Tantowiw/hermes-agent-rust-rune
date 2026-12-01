//! `cargo xtask package-macos [--out DIR]`: the macOS release artifacts of the desktop client.
//!
//! From a release build: `Hermes Rune.app` (Info.plist from `apps/hermes-desktop/packaging`, the
//! committed icon), signed, then a `.zip` (what the update feed ships) and a `.dmg` (a disk image
//! with the app and an Applications shortcut), both named by version and architecture.
//!
//! Signing is chosen by the environment, never by a credential on a command line:
//! - `APPLE_SIGNING_IDENTITY` set (the name of a Developer ID Application certificate in the
//!   keychain): hardened runtime, a secure timestamp, the committed entitlements; the dmg is signed
//!   too. Notarization and stapling are the release workflow's (`notarize-macos`).
//! - otherwise an **ad-hoc** signature: the app runs on the machine that built it, but Gatekeeper
//!   rejects it on any other until it is signed with a Developer ID and notarized.
//!
//! The app's identity is here and in the Info.plist template only: a different name or bundle id
//! is a change to `APP_NAME` / `BUNDLE_ID`, nowhere else.

use crate::portable::workspace_root;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// The name the user sees (the bundle is `<APP_NAME>.app`).
pub const APP_NAME: &str = "Hermes Rune";
/// Reverse-DNS id of the app. `io.github.<owner>.<app>` is the conventional form for a project
/// hosted on GitHub, so no domain is claimed; change it here before the first signed release if
/// another is wanted (it names the app to macOS: preferences, keychain, notarization).
pub const BUNDLE_ID: &str = "io.github.tantowiw.hermes-rune";

fn run(cmd: &mut Command, what: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("{what}: {e}"))?;
    status.success().then_some(()).ok_or_else(|| format!("{what} failed ({status})"))
}

/// The version every crate of the workspace has (the Info.plist's, the file names', the tag's).
fn version(root: &Path) -> Result<String, String> {
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).map_err(|e| e.to_string())?;
    manifest
        .lines()
        .skip_while(|l| l.trim() != "[workspace.package]")
        .find_map(|l| l.trim().strip_prefix("version = ").map(|v| v.trim_matches('"').to_owned()))
        .ok_or_else(|| "no [workspace.package] version in Cargo.toml".into())
}

/// The Info.plist for this build.
pub fn info_plist(template: &str, version: &str) -> String {
    template.replace("@NAME@", APP_NAME).replace("@BUNDLE_ID@", BUNDLE_ID).replace("@VERSION@", version)
}

fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" }
}

pub fn package_macos(args: &[String]) -> ExitCode {
    if !cfg!(target_os = "macos") {
        eprintln!("package-macos: only on macOS (it uses codesign, ditto and hdiutil)");
        return ExitCode::FAILURE;
    }
    let root = workspace_root();
    let out = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1))
        .map_or_else(|| root.join("target/package"), PathBuf::from);
    match build(&root, &out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("package-macos: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The shipped binary's Cargo profile (`[profile.dist]` in the workspace manifest): the release
/// profile plus link-time optimisation, which `cargo build --release` leaves out to stay fast.
const DIST_PROFILE: &str = "dist";

fn build(root: &Path, out: &Path) -> Result<(), String> {
    let version = version(root)?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run(
        Command::new(&cargo).current_dir(root).args([
            "build",
            "--profile",
            DIST_PROFILE,
            "--locked",
            "-p",
            "hermes-desktop",
        ]),
        "release build",
    )?;
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let binary = target.join(DIST_PROFILE).join("hermes-desktop");
    let packaging = root.join("apps/hermes-desktop/packaging");

    let _ = std::fs::remove_dir_all(out);
    let app = out.join(format!("{APP_NAME}.app"));
    let (macos, resources) = (app.join("Contents/MacOS"), app.join("Contents/Resources"));
    for dir in [&macos, &resources] {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::copy(&binary, macos.join("hermes-desktop")).map_err(|e| format!("{}: {e}", binary.display()))?;
    std::fs::copy(packaging.join("AppIcon.icns"), resources.join("AppIcon.icns")).map_err(|e| e.to_string())?;
    let template = std::fs::read_to_string(packaging.join("Info.plist")).map_err(|e| e.to_string())?;
    std::fs::write(app.join("Contents/Info.plist"), info_plist(&template, &version)).map_err(|e| e.to_string())?;

    let identity = std::env::var("APPLE_SIGNING_IDENTITY").ok().filter(|i| !i.trim().is_empty());
    sign(&app, identity.as_deref(), &packaging.join("entitlements.plist"))?;
    run(
        Command::new("codesign").args(["--verify", "--deep", "--strict", "--verbose=2"]).arg(&app),
        "the signature does not verify",
    )?;

    let stem = format!("Hermes-Rune-{version}-macos-{}", arch());
    let zip = out.join(format!("{stem}.zip"));
    run(Command::new("ditto").args(["-c", "-k", "--sequesterRsrc", "--keepParent"]).arg(&app).arg(&zip), "zip")?;

    // The disk image: the app and a shortcut to /Applications to drag it onto.
    let staging = out.join("dmg-staging");
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    run(Command::new("ditto").arg(&app).arg(staging.join(format!("{APP_NAME}.app"))), "copy into the disk image")?;
    // `ln`, not `std::os::unix`: this file compiles on every OS (the task itself runs on macOS only).
    run(
        Command::new("ln").args(["-s", "/Applications"]).arg(staging.join("Applications")),
        "the Applications shortcut",
    )?;
    let dmg = out.join(format!("{stem}.dmg"));
    run(
        Command::new("hdiutil")
            .args(["create", "-volname", APP_NAME, "-fs", "HFS+", "-format", "UDZO", "-ov", "-srcfolder"])
            .arg(&staging)
            .arg(&dmg),
        "disk image",
    )?;
    let _ = std::fs::remove_dir_all(&staging);
    if let Some(identity) = &identity {
        run(
            Command::new("codesign").args(["--force", "--timestamp", "--sign", identity]).arg(&dmg),
            "signing the disk image",
        )?;
    }
    println!(
        "package-macos: {} signed {}",
        if identity.is_some() { "Developer ID" } else { "AD-HOC (Gatekeeper rejects it elsewhere)" },
        version
    );
    println!("  {}\n  {}\n  {}", app.display(), zip.display(), dmg.display());
    Ok(())
}

fn sign(app: &Path, identity: Option<&str>, entitlements: &Path) -> Result<(), String> {
    let mut cmd = Command::new("codesign");
    cmd.args(["--force", "--deep", "--options", "runtime", "--entitlements"]).arg(entitlements);
    match identity {
        // A timestamp is what notarization requires of a Developer ID signature.
        Some(identity) => cmd.args(["--timestamp", "--sign", identity]),
        None => cmd.args(["--sign", "-"]),
    };
    run(cmd.arg(app), "codesign")
}

/// `cargo xtask notarize-macos FILE...`: submit each file to Apple's notary service, wait for the
/// verdict, and staple the ticket into the dmg. Credentials are an App Store Connect API key, read
/// from the environment (`APPLE_API_KEY_PATH` to a `.p8` file, `APPLE_API_KEY_ID`,
/// `APPLE_API_ISSUER`): a key file and two ids, none of them a password on a command line.
pub fn notarize_macos(files: &[String]) -> ExitCode {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let (Some(key), Some(key_id), Some(issuer)) =
        (var("APPLE_API_KEY_PATH"), var("APPLE_API_KEY_ID"), var("APPLE_API_ISSUER"))
    else {
        eprintln!("notarize-macos: APPLE_API_KEY_PATH, APPLE_API_KEY_ID and APPLE_API_ISSUER are required");
        return ExitCode::FAILURE;
    };
    if files.is_empty() {
        eprintln!("notarize-macos: name the files to notarize");
        return ExitCode::FAILURE;
    }
    for file in files {
        let submitted = run(
            Command::new("xcrun").args([
                "notarytool",
                "submit",
                file,
                "--wait",
                "--key",
                &key,
                "--key-id",
                &key_id,
                "--issuer",
                &issuer,
            ]),
            "notarization",
        );
        if let Err(e) = submitted {
            eprintln!("notarize-macos: {file}: {e}");
            return ExitCode::FAILURE;
        }
        if file.ends_with(".dmg")
            && let Err(e) = run(Command::new("xcrun").args(["stapler", "staple", file]), "stapling")
        {
            eprintln!("notarize-macos: {file}: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plist_carries_the_apps_own_identity_and_nobody_elses() {
        let template = std::fs::read_to_string(workspace_root().join("apps/hermes-desktop/packaging/Info.plist"))
            .expect("template");
        let plist = info_plist(&template, "1.2.3");
        assert!(plist.contains("<string>Hermes Rune</string>") && plist.contains("<string>1.2.3</string>"));
        assert!(plist.contains(&format!("<string>{BUNDLE_ID}</string>")));
        assert!(!plist.contains('@'), "an unfilled placeholder: {plist}");
        let lower = plist.to_lowercase();
        assert!(!lower.contains("nousresearch") && !lower.contains("com.nousresearch"), "{plist}");
    }
}
