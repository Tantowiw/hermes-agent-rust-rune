//! `resolve_hermes` against fake install trees, on Unix: the rung order of Electron's
//! `resolveHermesBackend` and the probes behind each rung.
#![cfg(unix)]

mod common;

use hermes_native::{HermesCommand, HermesSource, LocalFacts, ResolveError, resolve_hermes};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// One launcher script, written once per test process; every fake launcher (and interpreter) is a
/// symlink to it, so no test writes an executable while another forks ("Text file busy"). It
/// logs `<its path>|<HERMES_HOME>|<HERMES_INSTALL_ROOT>|<args>`, prints `<its path>.out` and exits
/// with `<its path>.code` (0 when absent).
const LAUNCHER: &str = r#"#!/bin/sh
[ -n "$FAKE_LOG" ] && printf '%s|%s|%s|%s\n' "$0" "$HERMES_HOME" "$HERMES_INSTALL_ROOT" "$*" >> "$FAKE_LOG"
[ -f "$0.out" ] && cat "$0.out"
code=0
[ -f "$0.code" ] && code=$(cat "$0.code")
exit "$code"
"#;

fn launcher_script() -> &'static PathBuf {
    static SCRIPT: OnceLock<PathBuf> = OnceLock::new();
    SCRIPT.get_or_init(|| {
        let dir = common::process_dir("hermes-native-resolve");
        let script = dir.join("launcher.sh");
        std::fs::write(&script, LAUNCHER).expect("write");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");
        script
    })
}

struct Machine {
    root: PathBuf,
    user_home: PathBuf,
    hermes_home: PathBuf,
    vars: Vec<(String, String)>,
}

impl Machine {
    fn new(name: &str) -> Machine {
        let root = std::env::temp_dir().join(format!("hermes-native-resolve-case-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let user_home = root.join("home");
        let hermes_home = user_home.join(".hermes");
        std::fs::create_dir_all(&hermes_home).expect("mkdir");
        let root = std::fs::canonicalize(&root).expect("canonical");
        Machine { user_home: root.join("home"), hermes_home: root.join("home").join(".hermes"), root, vars: vec![] }
    }

    fn var(mut self, k: &str, v: impl Into<String>) -> Machine {
        self.vars.push((k.to_owned(), v.into()));
        self
    }

    /// A source tree (`hermes_cli/main.py`) at `dir`.
    fn source_tree(&self, dir: &Path) {
        std::fs::create_dir_all(dir.join("hermes_cli")).expect("mkdir");
        std::fs::write(dir.join("hermes_cli").join("main.py"), "").expect("main.py");
    }

    /// A fake launcher at `path` printing `out` and exiting `code`.
    fn launcher(&self, path: &Path, out: &str, code: i32) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let _ = std::fs::remove_file(path);
        std::os::unix::fs::symlink(launcher_script(), path).expect("symlink");
        let side = |ext: &str| PathBuf::from(format!("{}.{ext}", path.display()));
        std::fs::write(side("out"), out).expect("out");
        std::fs::write(side("code"), code.to_string()).expect("code");
    }

    fn log_path(&self) -> PathBuf {
        self.root.join("calls.log")
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.log_path()).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn template(&self) -> HermesCommand {
        let mut cmd = HermesCommand::new("unused");
        cmd.home = Some(self.hermes_home.clone());
        cmd.clear_env = true;
        cmd.env = vec![
            (OsString::from("FAKE_LOG"), self.log_path().into_os_string()),
            (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
        ];
        cmd
    }

    fn facts(&self) -> LocalFacts {
        LocalFacts {
            vars: self.vars.clone(),
            user_home: self.user_home.clone(),
            hermes_home: self.hermes_home.clone(),
            windows: false,
            wsl: false,
            own_exe: None,
        }
    }

    async fn resolve(&self) -> Result<hermes_native::ResolvedHermes, ResolveError> {
        resolve_hermes(&self.template(), &self.facts()).await
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn nothing_installed_asks_for_an_install() {
    let m = Machine::new("empty");
    let e = m.resolve().await.expect_err("nothing there");
    assert_eq!(e, ResolveError::NotInstalled { active_root: m.hermes_home.join("hermes-agent") });
}

#[tokio::test]
async fn the_canonical_install_runs_through_its_staged_launcher() {
    let m = Machine::new("active");
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    let launcher = root.join(".hermes/bin/hermes");
    m.launcher(&launcher, "Hermes Agent v0.24\n", 0);
    // A launcher on PATH-like user-bin is not consulted while the canonical install works.
    m.launcher(&m.user_home.join(".local/bin/hermes"), "", 0);
    let got = m.resolve().await.expect("resolved");
    assert_eq!(got.source, HermesSource::ActiveInstall { root: root.clone() });
    assert_eq!(got.command.program, launcher);
    assert!(got.command.prefix.is_empty());
    // The probe ran with the template's environment and home, nothing of this process's.
    let log = m.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0], format!("{}|{}||--version", launcher.display(), m.hermes_home.display()));
}

#[tokio::test]
async fn a_canonical_install_whose_launcher_fails_falls_through() {
    let m = Machine::new("broken");
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    m.launcher(&root.join(".hermes/bin/hermes"), "", 1);
    assert!(matches!(m.resolve().await, Err(ResolveError::NotInstalled { .. })));
}

#[tokio::test]
async fn an_install_elsewhere_is_found_through_its_published_launcher() {
    let m = Machine::new("user-bin");
    let elsewhere = m.root.join("opt/hermes");
    m.source_tree(&elsewhere);
    let staged = elsewhere.join(".hermes/bin/hermes");
    m.launcher(&staged, "ok\n", 0);
    let published = m.user_home.join(".local/bin/hermes");
    m.launcher(&published, &format!("Hermes Agent v0.24\nInstall directory: {}\n", elsewhere.display()), 0);
    let got = m.resolve().await.expect("resolved");
    assert_eq!(got.source, HermesSource::UserLauncher { launcher: published, root: elsewhere });
    assert_eq!(got.command.program, staged);
}

#[tokio::test]
async fn ignore_existing_skips_installed_runtimes() {
    let m = Machine::new("ignore").var("HERMES_DESKTOP_IGNORE_EXISTING", "1");
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    m.launcher(&root.join(".hermes/bin/hermes"), "", 0);
    assert!(matches!(m.resolve().await, Err(ResolveError::NotInstalled { .. })));
    assert!(m.log().is_empty(), "no probe ran");
}

#[tokio::test]
async fn the_deployment_override_wins_over_installs_and_is_looked_up_on_path() {
    let bin_dir = common::TempDir::new("hermes-native-resolve-case-override-bin");
    let bin = bin_dir.path().to_path_buf();
    let m = Machine::new("override");
    let m = m.var("HERMES_DESKTOP_HERMES", "hermes-nix").var("PATH", format!("/nonexistent:{}", bin.display()));
    m.launcher(&bin.join("hermes-nix"), "", 1);
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    m.launcher(&root.join(".hermes/bin/hermes"), "", 0);
    let got = m.resolve().await.expect("resolved");
    assert_eq!(got.source, HermesSource::Override);
    assert_eq!(got.command.program, bin.join("hermes-nix"));
    assert!(m.log().is_empty(), "an override is trusted without a probe, even one whose --version fails");
}

#[tokio::test]
async fn a_developer_root_runs_its_own_venv_python_with_the_checkout_on_pythonpath() {
    let m = Machine::new("devroot");
    let checkout = m.root.join("src/hermes");
    m.source_tree(&checkout);
    m.launcher(&checkout.join(".venv/bin/python"), "", 0);
    let m = m.var("HERMES_DESKTOP_HERMES_ROOT", checkout.display().to_string());
    let got = m.resolve().await.expect("resolved");
    assert_eq!(got.source, HermesSource::DeveloperRoot { root: checkout.clone() });
    assert_eq!(got.command.program, checkout.join(".venv/bin/python"));
    assert_eq!(got.command.prefix, [OsString::from("-m"), OsString::from("hermes_cli.main")]);
    assert!(got.command.env.contains(&(OsString::from("PYTHONPATH"), checkout.into_os_string())));
}

#[tokio::test]
async fn a_developer_root_without_an_interpreter_falls_through() {
    let m = Machine::new("devroot-nopy");
    let checkout = m.root.join("src/hermes");
    m.source_tree(&checkout);
    let m = m.var("HERMES_DESKTOP_HERMES_ROOT", checkout.display().to_string());
    assert!(matches!(m.resolve().await, Err(ResolveError::NotInstalled { .. })));
    // HERMES_DESKTOP_PYTHON names one explicitly.
    let python = m.root.join("py/python3");
    m.launcher(&python, "", 0);
    let m = m.var("HERMES_DESKTOP_PYTHON", python.display().to_string());
    assert_eq!(m.resolve().await.expect("resolved").command.program, python);
}

#[tokio::test]
async fn a_legacy_venv_shim_serves_only_an_install_pm_does_not_manage() {
    let m = Machine::new("legacy");
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    let shim = root.join("venv/bin/hermes");
    m.launcher(&shim, "", 0);
    assert_eq!(m.resolve().await.expect("resolved").command.program, shim);
    std::fs::create_dir_all(root.join("pm")).expect("pm");
    assert!(matches!(m.resolve().await, Err(ResolveError::NotInstalled { .. })));
}

#[tokio::test]
async fn a_historical_user_bin_launcher_counts_only_when_it_names_this_install() {
    let m = Machine::new("historical");
    let root = m.hermes_home.join("hermes-agent");
    m.source_tree(&root);
    std::fs::write(root.join("hermes_cli/_launchers.py"), "").expect("_launchers");
    std::fs::create_dir_all(root.join("pm")).expect("pm");
    let published = m.user_home.join(".local/bin/hermes");
    m.launcher(&published, "Install directory: /somewhere/else\n", 0);
    assert!(matches!(m.resolve().await, Err(ResolveError::NotInstalled { .. })));
    m.launcher(&published, &format!("Install directory: {}\n", root.display()), 0);
    let got = m.resolve().await.expect("resolved");
    assert_eq!(got.source, HermesSource::ActiveInstall { root: root.clone() });
    assert_eq!(got.command.program, published);
    // Identity probes name the install they ask about.
    assert!(m.log().iter().any(|l| l.contains(&format!("|{}|--version", root.display()))), "{:?}", m.log());
}
