//! Which `hermes` to run: Electron's `resolveHermesBackend` (`electron/main.ts`) for this client.
//!
//! The rungs, first match wins:
//!
//! 1. `HERMES_DESKTOP_HERMES_ROOT`: a developer checkout (`hermes_cli/main.py`), run as
//!    `<python> -m hermes_cli.main` with `PYTHONPATH=<root>`. The interpreter is
//!    `HERMES_DESKTOP_PYTHON` or the checkout's own `.venv` / `venv`, never a PATH Python
//!    (`source-python.ts`). Honoured as is, without a probe.
//! 2. `HERMES_DESKTOP_HERMES`: an explicit deployment command (the Nix wrapper). A bare name is
//!    looked up on `PATH` (Windows: `PATHEXT` extensions before the bare name, so a Git-Bash shim
//!    named `hermes` never shadows `hermes.cmd`). Trusted without a probe. On Windows a venv
//!    console shim (`<venv>\Scripts\hermes.exe`) is unwrapped to its interpreter once that
//!    interpreter imports the CLI; a path to this desktop app itself is ignored; under WSL a
//!    Windows binary (`.exe`, `.cmd`, `.bat`, `.ps1`) is ignored.
//! 3. The canonical install `<hermes home>/hermes-agent`, through its installation launcher
//!    (`.hermes/bin/hermes[.exe|.cmd]`, else a user-bin launcher whose `--version` reports that
//!    install directory, else the legacy `venv` shim unless the install is PM-managed), when its
//!    `--version` succeeds.
//! 4. A source install elsewhere (`install.sh --dir`), found through the launcher it published at
//!    a fixed user-bin location (`~/.local/bin`, `<home>/bin`; a Finder/Dock launch has no
//!    `~/.local/bin` on `PATH`): the `Install directory:` its `--version` reports, resolved like
//!    rung 3.
//!
//! `HERMES_DESKTOP_IGNORE_EXISTING=1` skips rungs 3 and 4. Nothing found is
//! [`ResolveError::NotInstalled`] (Electron's `bootstrap-needed`).
//!
//! Not carried over: Electron's bundled payload and its unpackaged-checkout rung (this client
//! ships no Python runtime and has no dev-server mode; developers use rung 1), and the bootstrap
//! installer itself. A plain `hermes` on `PATH` is deliberately not a rung, as in Electron: it may
//! be another checkout or an older release.
//!
//! Every probe runs through the caller's [`HermesCommand`] template, so it sees the same
//! environment and `HERMES_HOME` as the commands that follow (and an isolated test stays
//! isolated).

use crate::attach::HermesCommand;
use hermes_store::home::{HomeFacts, PathStyle, platform_default_hermes_home};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one `--version` / import probe may take (`DEFAULT_PROBE_TIMEOUT_MS`).
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(120);

/// Every variable [`LocalFacts`] reads.
const READ_VARS: [&str; 11] = [
    "HERMES_DESKTOP_HERMES_ROOT",
    "HERMES_DESKTOP_PYTHON",
    "HERMES_DESKTOP_HERMES",
    "HERMES_DESKTOP_IGNORE_EXISTING",
    "HERMES_PROBE_TIMEOUT_MS",
    "HERMES_DATA_DIR_SUFFIX",
    "LOCALAPPDATA",
    "PATH",
    "PATHEXT",
    "WSL_DISTRO_NAME",
    "WSL_INTEROP",
];

/// What the resolver reads about this machine. [`LocalFacts::from_process`] fills it from the
/// running process; tests build it by hand.
#[derive(Clone, Debug)]
pub struct LocalFacts {
    /// The environment the app was launched with (`HERMES_DESKTOP_*`, `PATH`, `PATHEXT`, ...).
    pub vars: Vec<(String, String)>,
    pub user_home: PathBuf,
    /// The root Hermes home ([`crate::resolve_hermes_home`]).
    pub hermes_home: PathBuf,
    pub windows: bool,
    /// Linux under WSL (Windows binaries on a mounted drive are not runnable as such).
    pub wsl: bool,
    /// This app's executable, never to be mistaken for the CLI.
    pub own_exe: Option<PathBuf>,
}

impl LocalFacts {
    pub fn from_process(hermes_home: PathBuf) -> LocalFacts {
        // Only the variables the rules read: the rest of the environment (API keys among it)
        // has no business in a struct that may be logged.
        let vars: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| READ_VARS.iter().any(|r| if cfg!(windows) { r.eq_ignore_ascii_case(k) } else { r == k }))
            .collect();
        let wsl = cfg!(target_os = "linux")
            && (vars.iter().any(|(k, v)| (k == "WSL_DISTRO_NAME" || k == "WSL_INTEROP") && !v.is_empty())
                || std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|r| {
                    r.to_ascii_lowercase().contains("microsoft") || r.to_ascii_lowercase().contains("wsl")
                }));
        LocalFacts {
            vars,
            user_home: std::env::home_dir().unwrap_or_default(),
            hermes_home,
            windows: cfg!(windows),
            wsl,
            own_exe: std::env::current_exe().ok(),
        }
    }

    /// A variable, case-insensitively on Windows; a blank value counts as unset.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(k, _)| if self.windows { k.eq_ignore_ascii_case(name) } else { k == name })
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    fn style(&self) -> PathStyle {
        if self.windows { PathStyle::Windows } else { PathStyle::Posix }
    }

    /// `HERMES_PROBE_TIMEOUT_MS` (leading digits, positive, at most 120 s), else 15 s.
    pub fn probe_timeout(&self) -> Duration {
        let raw = self.var("HERMES_PROBE_TIMEOUT_MS").unwrap_or("").trim_start();
        let raw = raw.strip_prefix('+').unwrap_or(raw);
        let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
        let digits = digits.trim_start_matches('0');
        if digits.is_empty() {
            return DEFAULT_PROBE_TIMEOUT;
        }
        // Past u64 is past the clamp anyway.
        digits.parse::<u64>().map_or(MAX_PROBE_TIMEOUT, |ms| Duration::from_millis(ms).min(MAX_PROBE_TIMEOUT))
    }

    /// The platform default home (`platformDefaultHermesHome`), whatever `HERMES_HOME` says.
    fn default_hermes_home(&self) -> PathBuf {
        let var = |name: &str| self.var(name).map(str::to_owned);
        let user_home = self.user_home.to_string_lossy();
        let facts = HomeFacts { style: self.style(), user_home: &user_home, cwd: &user_home, var: &var };
        PathBuf::from(platform_default_hermes_home(&facts))
    }
}

/// Which rung answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HermesSource {
    /// `HERMES_DESKTOP_HERMES_ROOT`.
    DeveloperRoot { root: PathBuf },
    /// `HERMES_DESKTOP_HERMES`.
    Override,
    /// `<hermes home>/hermes-agent`.
    ActiveInstall { root: PathBuf },
    /// An install found through a published user-bin launcher.
    UserLauncher { launcher: PathBuf, root: PathBuf },
}

/// A `hermes` this client can run.
#[derive(Clone, Debug)]
pub struct ResolvedHermes {
    pub command: HermesCommand,
    pub source: HermesSource,
}

impl ResolvedHermes {
    /// One line for logs and the UI ("Hermes at ...").
    pub fn label(&self) -> String {
        let program = self.command.program.display();
        match &self.source {
            HermesSource::DeveloperRoot { root } => format!("Hermes source at {} ({program})", root.display()),
            HermesSource::Override => format!("Hermes CLI at {program} (HERMES_DESKTOP_HERMES)"),
            HermesSource::ActiveInstall { root } => format!("Hermes at {}", root.display()),
            HermesSource::UserLauncher { launcher, root } => {
                format!("Hermes at {} (published launcher {})", root.display(), launcher.display())
            }
        }
    }
}

/// Why no `hermes` could be resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// No usable install: Hermes must be installed (or repaired) first.
    NotInstalled { active_root: PathBuf },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::NotInstalled { active_root } => write!(
                f,
                "Hermes Agent is not installed: no usable install at {} or behind a published hermes launcher (a launcher whose --version fails is not usable)",
                active_root.display()
            ),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Resolve the `hermes` to run. `template` supplies everything but the program: its `home`,
/// environment and `clear_env` apply to the probes and to the returned command.
pub async fn resolve_hermes(template: &HermesCommand, facts: &LocalFacts) -> Result<ResolvedHermes, ResolveError> {
    let probe = Probe { template, timeout: facts.probe_timeout(), windows: facts.windows };

    // 1. A developer checkout.
    if let Some(root) = facts.var("HERMES_DESKTOP_HERMES_ROOT") {
        let root = absolute(Path::new(root));
        if is_source_root(&root)
            && let Some(python) = source_python(&root, facts.var("HERMES_DESKTOP_PYTHON"), facts.windows)
        {
            let python = console_python(python, facts.windows);
            let mut command = with_program(template, python, &["-m", "hermes_cli.main"]);
            // The interpreter need not have this checkout installed: name it explicitly.
            command.env.push(("PYTHONPATH".into(), root.clone().into_os_string()));
            return Ok(ResolvedHermes { command, source: HermesSource::DeveloperRoot { root } });
        }
    }

    // 2. An explicit deployment command.
    if let Some(name) = facts.var("HERMES_DESKTOP_HERMES") {
        let found = find_on_path(name, facts, |p| p.is_file());
        let command = match found {
            Some(path) => Some(path),
            None if facts.wsl && is_windows_binary_name(name) => None,
            None => Some(PathBuf::from(name)),
        };
        let shim = command.as_deref().map(absolute);
        if let Some(program) = command.filter(|p| !is_desktop_app_binary(p, facts)) {
            if facts.windows
                && let Some((python, root)) = shim.as_deref().and_then(|p| venv_shim_python(p, |f| f.is_file()))
                && probe.imports_hermes_cli(&python, root.is_dir().then_some(root.as_path())).await
            {
                let command = with_program(template, python, &["-m", "hermes_cli.main"]);
                return Ok(ResolvedHermes { command, source: HermesSource::Override });
            }
            return Ok(ResolvedHermes {
                command: with_program(template, program, &[]),
                source: HermesSource::Override,
            });
        }
    }

    let active_root = facts.hermes_home.join("hermes-agent");
    if facts.var("HERMES_DESKTOP_IGNORE_EXISTING") == Some("1") {
        return Err(ResolveError::NotInstalled { active_root });
    }

    // 3. The canonical install.
    if let Some(launcher) = installation_launcher(&active_root, facts, &probe).await
        && probe.version_ok(&launcher, Some(&active_root)).await
    {
        let command = with_program(template, launcher, &[]);
        return Ok(ResolvedHermes { command, source: HermesSource::ActiveInstall { root: active_root } });
    }

    // 4. An install found through a published user-bin launcher.
    for launcher in user_bin_launchers(facts, &[]) {
        let Some(root) = probe.install_directory(&launcher, None).await else { continue };
        if !is_source_root(&root) {
            continue;
        }
        if let Some(found) = installation_launcher(&root, facts, &probe).await
            && probe.version_ok(&found, Some(&root)).await
        {
            let command = with_program(template, found, &[]);
            return Ok(ResolvedHermes { command, source: HermesSource::UserLauncher { launcher, root } });
        }
        // Electron stops at the first launcher that names a source tree.
        break;
    }
    Err(ResolveError::NotInstalled { active_root })
}

fn with_program(template: &HermesCommand, program: PathBuf, prefix: &[&str]) -> HermesCommand {
    let mut command = template.clone();
    command.program = program;
    command.prefix = prefix.iter().map(OsString::from).collect();
    command
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_source_root(root: &Path) -> bool {
    root.is_dir() && root.join("hermes_cli").join("main.py").is_file()
}

/// `resolveSourcePython`: the override if it exists, else the checkout's own virtualenv.
pub fn source_python(root: &Path, override_python: Option<&str>, windows: bool) -> Option<PathBuf> {
    if let Some(p) = override_python.map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let candidates: [&[&str]; 2] = if windows {
        [&[".venv", "Scripts", "python.exe"], &["venv", "Scripts", "python.exe"]]
    } else {
        [&[".venv", "bin", "python"], &["venv", "bin", "python"]]
    };
    candidates.iter().map(|parts| parts.iter().fold(root.to_path_buf(), |p, s| p.join(s))).find(|p| p.is_file())
}

/// The console interpreter beside a windowless `pythonw.exe` (`createSourcePythonBackend`).
fn console_python(python: PathBuf, windows: bool) -> PathBuf {
    let name = python.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    if windows && name.as_deref() == Some("pythonw.exe") {
        let console = python.with_file_name("python.exe");
        if console.is_file() {
            return console;
        }
    }
    python
}

/// Extensions to try for a bare name on `PATH`: `PATHEXT` entries first and the bare name last
/// on Windows (`buildPathExtCandidates`), only the bare name elsewhere.
pub fn path_ext_candidates(pathext: Option<&str>, windows: bool) -> Vec<String> {
    if !windows {
        return vec![String::new()];
    }
    let mut out: Vec<String> =
        pathext.unwrap_or(".COM;.EXE;.BAT;.CMD").split(';').filter(|e| !e.is_empty()).map(str::to_owned).collect();
    out.push(String::new());
    out
}

/// Electron's `findOnPath`: a path is taken as given when it exists; a bare name is searched on
/// `PATH`.
pub fn find_on_path(command: &str, facts: &LocalFacts, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let has_sep = command.contains(std::path::MAIN_SEPARATOR) || (facts.windows && command.contains(['/', '\\']));
    if Path::new(command).is_absolute() || has_sep {
        let path = PathBuf::from(command);
        return (is_file(&path) && !(facts.wsl && is_windows_binary_name(command))).then_some(path);
    }
    let separator = if facts.windows { ';' } else { ':' };
    let extensions = path_ext_candidates(facts.var("PATHEXT"), facts.windows);
    for entry in facts.var("PATH").unwrap_or("").split(separator).filter(|e| !e.is_empty()) {
        for ext in &extensions {
            let candidate = Path::new(entry).join(format!("{command}{ext}"));
            if is_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// A Windows binary as seen from WSL (`isWindowsBinaryPathInWsl`).
pub fn is_windows_binary_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".ps1"].iter().any(|ext| lower.ends_with(ext))
}

/// Windows: the path is this app, or an Electron app (a `resources/app.asar` beside it), not the
/// CLI (`looksLikeDesktopAppBinary`).
fn is_desktop_app_binary(path: &Path, facts: &LocalFacts) -> bool {
    if !facts.windows {
        return false;
    }
    let real = |p: &Path| {
        let p = real_path(p).unwrap_or_else(|_| absolute(p));
        PathBuf::from(p.to_string_lossy().to_lowercase())
    };
    if facts.own_exe.as_deref().is_some_and(|own| real(own) == real(path)) {
        return true;
    }
    let resolved = real_path(path).unwrap_or_else(|_| absolute(path));
    let resources = resolved.parent().map(|d| d.join("resources"));
    resources.is_some_and(|r| r.join("app.asar").exists() || r.join("app.asar.unpacked").is_dir())
}

/// Windows: `<venv>\Scripts\hermes[.exe]` names its interpreter `<venv>\Scripts\python.exe` and
/// its checkout `<venv>\..` (`resolveVenvHermesCommand`). `None` for anything else.
pub fn venv_shim_python(command: &Path, is_file: impl Fn(&Path) -> bool) -> Option<(PathBuf, PathBuf)> {
    let name = command.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name != "hermes" && name != "hermes.exe" {
        return None;
    }
    let scripts = command.parent()?;
    if scripts.file_name()?.to_string_lossy().to_ascii_lowercase() != "scripts" {
        return None;
    }
    let venv = scripts.parent()?;
    let python = venv.join("Scripts").join("python.exe");
    let root = venv.parent()?.to_path_buf();
    is_file(&python).then_some((python, root))
}

/// The launcher file names of an installation.
fn launcher_names(windows: bool) -> &'static [&'static str] {
    if windows { &["hermes.exe", "hermes.cmd"] } else { &["hermes"] }
}

/// Published user-bin launchers that exist, in Electron's order (`userBinLaunchers`).
pub fn user_bin_launchers(facts: &LocalFacts, extra_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let default_home = facts.default_hermes_home();
    let hermes_home = if facts.hermes_home.as_os_str().is_empty() { &default_home } else { &facts.hermes_home };
    let mut dirs: Vec<PathBuf> = if facts.windows {
        vec![hermes_home.join("bin"), default_home.join("bin")]
    } else {
        vec![facts.user_home.join(".local").join("bin"), hermes_home.join("bin")]
    };
    dirs.extend(extra_dirs.iter().cloned());
    let mut seen = BTreeSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs.iter()
        .flat_map(|d| launcher_names(facts.windows).iter().map(move |n| d.join(n)))
        .filter(|p| p.is_file())
        .collect()
}

/// `resolveInstallationLauncher`: the launcher that runs exactly this installation.
async fn installation_launcher(root: &Path, facts: &LocalFacts, probe: &Probe<'_>) -> Option<PathBuf> {
    if !is_source_root(root) {
        return None;
    }
    let staged =
        launcher_names(facts.windows).iter().map(|n| root.join(".hermes").join("bin").join(n)).find(|p| p.is_file());
    if staged.is_some() {
        return staged;
    }
    // Earlier PM installers published only to user-bin: trust such a launcher only when its own
    // `--version` names this installation.
    if root.join("hermes_cli").join("_launchers.py").is_file()
        && let Ok(real_root) = real_path(root)
    {
        let extra: Vec<PathBuf> =
            if facts.windows { root.parent().map(|p| p.join("bin")).into_iter().collect() } else { vec![] };
        for candidate in user_bin_launchers(facts, &extra) {
            if probe.install_directory(&candidate, Some(root)).await.as_deref() == Some(real_root.as_path()) {
                return Some(candidate);
            }
        }
    }
    // An old shim is a migration rung, never a fallback for a damaged PM install.
    if root.join("pm").exists() {
        return None;
    }
    let legacy = if facts.windows {
        root.join("venv").join("Scripts").join("hermes.exe")
    } else {
        root.join("venv").join("bin").join("hermes")
    };
    legacy.is_file().then_some(legacy)
}

/// `realpath`: symlinks resolved, and without the `\\?\` prefix Windows' canonical form carries
/// (Node's `realpathSync` has none; cmd.exe refuses it as a working directory, and `.cmd`
/// launchers would pass it on through `%~dp0`).
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    Ok(strip_verbatim(&real.to_string_lossy()).map_or(real, PathBuf::from))
}

/// `\\?\C:\x` -> `C:\x`, `\\?\UNC\srv\share` -> `\\srv\share`; `None` when not verbatim.
fn strip_verbatim(path: &str) -> Option<String> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{unc}"));
    }
    path.strip_prefix(r"\\?\").map(str::to_owned)
}

/// The `Install directory: <path>` line of a launcher's `--version`, resolved through symlinks.
pub fn reported_install_directory(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().find_map(|l| l.strip_prefix("Install directory: "))?;
    let reported = line.trim();
    if reported.is_empty() {
        return None;
    }
    real_path(Path::new(reported)).ok()
}

/// cmd.exe re-parses its command line: a `.cmd` path carrying any of these would change the
/// command instead of naming a file.
fn cmd_unsafe(path: &Path) -> bool {
    let is_cmd = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    is_cmd && path.to_string_lossy().contains(['"', '%', '&', '|', '<', '>', '^', '\r', '\n'])
}

struct Probe<'a> {
    template: &'a HermesCommand,
    timeout: Duration,
    windows: bool,
}

impl Probe<'_> {
    /// Run `program <args>` like the template would, bounded: its stdout when it exits 0.
    async fn run(
        &self,
        program: &Path,
        args: &[&str],
        cwd: Option<&Path>,
        install_root: Option<&Path>,
        timeout: Duration,
    ) -> Option<String> {
        if self.windows && cmd_unsafe(program) {
            return None;
        }
        let mut probe = self.template.clone();
        probe.program = program.to_path_buf();
        probe.prefix.clear();
        if let Some(root) = install_root {
            probe.env.push(("HERMES_INSTALL_ROOT".into(), root.as_os_str().to_owned()));
        }
        // One timeout is retried: a cold cache or an antivirus scan should not read as "not
        // installed" (`execProbe`, #61764).
        for _ in 0..2 {
            let mut cmd = probe.command(args.iter().copied());
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            match tokio::time::timeout(timeout, cmd.output()).await {
                Ok(out) => {
                    let out = out.ok()?;
                    return out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned());
                }
                Err(_) => continue,
            }
        }
        None
    }

    async fn version_ok(&self, launcher: &Path, root: Option<&Path>) -> bool {
        self.run(launcher, &["--version"], root, None, self.timeout).await.is_some()
    }

    async fn install_directory(&self, launcher: &Path, root: Option<&Path>) -> Option<PathBuf> {
        // `launcherInstallDirectory` has its own fixed 15 s bound.
        let stdout = self.run(launcher, &["--version"], root, root, DEFAULT_PROBE_TIMEOUT).await?;
        reported_install_directory(&stdout)
    }

    /// `canImportHermesCli`: the interpreter imports the CLI's boot modules.
    async fn imports_hermes_cli(&self, python: &Path, cwd: Option<&Path>) -> bool {
        let code = "import hermes_bootstrap; import hermes_yaml; import dotenv; import hermes_cli.config";
        self.run(python, &["-c", code], cwd, None, self.timeout).await.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(windows: bool) -> LocalFacts {
        LocalFacts {
            vars: vec![],
            user_home: PathBuf::from(if windows { "C:\\Users\\Ana" } else { "/home/ana" }),
            hermes_home: PathBuf::new(),
            windows,
            wsl: false,
            own_exe: None,
        }
    }

    #[test]
    fn pathext_comes_before_the_bare_name_on_windows_only() {
        assert_eq!(path_ext_candidates(None, false), [""]);
        assert_eq!(path_ext_candidates(None, true), [".COM", ".EXE", ".BAT", ".CMD", ""]);
        assert_eq!(path_ext_candidates(Some(".EXE;;.CMD"), true), [".EXE", ".CMD", ""]);
    }

    #[test]
    fn a_git_bash_shim_never_shadows_hermes_cmd_on_windows() {
        let mut f = facts(true);
        f.vars = vec![("Path".into(), "C:\\bin;C:\\other".into())];
        // `C:\bin\hermes` (an extensionless shim) and `C:\bin\hermes.cmd` both exist.
        // Windows file names ignore case: PATHEXT says `.CMD`.
        let exists = |p: &Path| {
            let s = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
            s == "c:\\bin\\hermes" || s == "c:\\bin\\hermes.cmd"
        };
        let found = find_on_path("hermes", &f, exists).expect("found");
        assert!(found.to_string_lossy().to_ascii_lowercase().ends_with("hermes.cmd"), "{}", found.display());
    }

    #[test]
    fn path_lookup_takes_the_first_directory_that_has_it() {
        let mut f = facts(false);
        f.vars = vec![("PATH".into(), "/a::/b:/c".into())];
        let found = find_on_path("hermes", &f, |p| p == Path::new("/b/hermes") || p == Path::new("/c/hermes"));
        assert_eq!(found, Some(PathBuf::from("/b/hermes")));
        assert_eq!(find_on_path("hermes", &f, |_| false), None);
        // A path is taken as given, if it exists.
        assert_eq!(find_on_path("/opt/h/hermes", &f, |_| true), Some(PathBuf::from("/opt/h/hermes")));
        assert_eq!(find_on_path("/opt/h/hermes", &f, |_| false), None);
    }

    #[test]
    fn wsl_ignores_windows_binaries() {
        let mut f = facts(false);
        f.wsl = true;
        assert_eq!(find_on_path("/mnt/c/Hermes/hermes.exe", &f, |_| true), None);
        assert!(is_windows_binary_name("C:/x/HERMES.CMD"));
        assert!(!is_windows_binary_name("/usr/bin/hermes"));
    }

    #[test]
    fn a_windows_venv_shim_names_its_interpreter_and_checkout() {
        let shim = Path::new("/r/venv/Scripts/hermes.exe");
        let got = venv_shim_python(shim, |_| true);
        assert_eq!(got, Some((PathBuf::from("/r/venv/Scripts/python.exe"), PathBuf::from("/r"))));
        assert_eq!(venv_shim_python(Path::new("/r/venv/bin/hermes"), |_| true), None);
        assert_eq!(venv_shim_python(Path::new("/r/venv/Scripts/other.exe"), |_| true), None);
        assert_eq!(venv_shim_python(shim, |_| false), None, "no interpreter beside it");
    }

    #[test]
    fn the_probe_timeout_reads_like_parse_int() {
        let mut f = facts(false);
        assert_eq!(f.probe_timeout(), DEFAULT_PROBE_TIMEOUT);
        f.vars = vec![("HERMES_PROBE_TIMEOUT_MS".into(), "2500ms".into())];
        assert_eq!(f.probe_timeout(), Duration::from_millis(2500));
        f.vars = vec![("HERMES_PROBE_TIMEOUT_MS".into(), "0".into())];
        assert_eq!(f.probe_timeout(), DEFAULT_PROBE_TIMEOUT);
        f.vars = vec![("HERMES_PROBE_TIMEOUT_MS".into(), "999999".into())];
        assert_eq!(f.probe_timeout(), MAX_PROBE_TIMEOUT);
        f.vars = vec![("HERMES_PROBE_TIMEOUT_MS".into(), "+2500".into())];
        assert_eq!(f.probe_timeout(), Duration::from_millis(2500));
        f.vars = vec![("HERMES_PROBE_TIMEOUT_MS".into(), "99999999999999999999999".into())];
        assert_eq!(f.probe_timeout(), MAX_PROBE_TIMEOUT);
    }

    #[test]
    fn variables_are_case_insensitive_on_windows_and_empty_is_unset() {
        let mut f = facts(true);
        f.vars = vec![
            ("hermes_desktop_hermes".into(), "x".into()),
            ("EMPTY".into(), String::new()),
            ("BLANK".into(), "  ".into()),
        ];
        assert_eq!(f.var("HERMES_DESKTOP_HERMES"), Some("x"));
        assert_eq!(f.var("EMPTY"), None);
        assert_eq!(f.var("BLANK"), None, "a blank override falls through, as in shouldTrustHermesOverride");
        f.windows = false;
        assert_eq!(f.var("HERMES_DESKTOP_HERMES"), None);
    }

    #[test]
    fn canonical_windows_paths_lose_the_verbatim_prefix() {
        assert_eq!(strip_verbatim(r"\\?\D:\Hermes\agent").as_deref(), Some(r"D:\Hermes\agent"));
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share\h").as_deref(), Some(r"\\srv\share\h"));
        assert_eq!(strip_verbatim("/usr/local"), None);
    }

    #[test]
    fn cmd_paths_with_shell_metacharacters_are_refused() {
        assert!(cmd_unsafe(Path::new("C:\\a&b\\hermes.cmd")));
        assert!(!cmd_unsafe(Path::new("C:\\Program Files\\hermes.cmd")));
        assert!(!cmd_unsafe(Path::new("C:\\a&b\\hermes.exe")));
    }
}
