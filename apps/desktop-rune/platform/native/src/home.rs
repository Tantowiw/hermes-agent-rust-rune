//! The Hermes home of this machine, from this process's environment
//! (`electron/main-hermes-home.ts`). The rules are `hermes_store::home`'s; this module supplies
//! the facts: variables, the user's home, the working directory, and on Windows the live
//! `HKCU\Environment` value (`electron/windows-user-env.ts`).

use hermes_store::home::{HomeFacts, PathStyle, desktop_hermes_home};
use std::path::{Path, PathBuf};

/// The root Hermes home this client runs against (shared stores, the update marker, the
/// `HERMES_HOME` of every `hermes` it runs). `None` only when neither the user's home nor the
/// working directory can be named, or a path is not Unicode.
pub fn resolve_hermes_home() -> Option<PathBuf> {
    let user_home = std::env::home_dir()?;
    let cwd = std::env::current_dir().ok()?;
    let var = |name: &str| std::env::var(name).ok();
    let facts = HomeFacts { style: PathStyle::host(), user_home: user_home.to_str()?, cwd: cwd.to_str()?, var: &var };
    let home = desktop_hermes_home(&facts, read_windows_user_env_home, |dir| Path::new(dir).is_dir());
    Some(PathBuf::from(home))
}

/// `HERMES_HOME` as the user's registry environment holds it now: Explorer hands GUI apps the
/// environment captured at login, so a later `setx` is visible only here.
#[cfg(windows)]
fn read_windows_user_env_home() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Environment", "/v", "HERMES_HOME"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    hermes_store::home::parse_reg_query(&String::from_utf8_lossy(&out.stdout), "HERMES_HOME")
}

#[cfg(not(windows))]
fn read_windows_user_env_home() -> Option<String> {
    None
}
