//! The `hermes` CLI on another machine, over SSH (`website/docs/developer-guide/
//! gateway-ssh-clients.md`; the SSH mechanics of Electron's `ssh-connection.ts` and
//! `remote-lifecycle.ts`).
//!
//! - **One channel**: the system `ssh` (so `~/.ssh/config`, the agent, `ProxyJump` and hardware
//!   keys work as in a terminal) with an app-owned `ControlMaster` socket: one TCP connection and
//!   one authentication for every exec and forward. `BatchMode=yes` (a key needing a passphrase
//!   must be in the agent: the app never prompts or asks for a password),
//!   `StrictHostKeyChecking=accept-new` (a changed host key fails closed), keepalives every 15 s.
//! - **Commands**: [`crate::HermesCommand`] with an [`SshLink`] runs `hermes ...` on the host
//!   under `sh -c` (sshd hands it to the login shell, which may be fish), with the same
//!   environment rules as locally. So `attach`, `tickets --probe`, `tickets --serve` and the
//!   stale-owner restart all run over SSH unchanged.
//! - **Finding hermes**: a non-interactive SSH command often lacks `hermes` on its `PATH`: an
//!   explicit `remoteHermesPath` must be executable (no silent fallback), otherwise a login-shell
//!   `command -v hermes`, then the installer's locations.
//! - **Forwarding**: the gateway's loopback port is forwarded to a free port on `127.0.0.1` of
//!   this machine (`ssh -O forward -L`), never another interface.
//!
//! Remote hosts must be POSIX (Linux, macOS). The client needs OpenSSH with `ControlMaster`
//! (Windows' OpenSSH lacks it; Electron's per-operation fallback is not ported yet).

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

/// How long establishing the connection may take (`ConnectTimeout`, and the master's wait).
pub const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a short remote command may take (`DEFAULT_EXEC_TIMEOUT_MS`).
pub const SSH_EXEC_TIMEOUT: Duration = Duration::from_secs(20);
/// How long an idle master outlives its last use; it ends by itself if the app dies.
const CONTROL_PERSIST_SECS: u32 = 300;

/// Where to log in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub user: Option<String>,
    pub port: u16,
    /// An identity file (`-i`); `None` lets `ssh` pick as configured.
    pub key_path: Option<PathBuf>,
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

impl SshTarget {
    /// Validate like Electron's `validateSshTarget` / `validateKeyPath`: nothing that `ssh` could
    /// read as an option or that smuggles in a second argument; a password typed into the host
    /// field is never echoed.
    pub fn new(host: &str, user: Option<&str>, port: u16, key_path: Option<&Path>) -> Result<SshTarget, String> {
        let host = host.trim();
        if host.is_empty() {
            return Err("an SSH connection needs a host".into());
        }
        if host.starts_with('-') || has_control(host) {
            return Err("unsafe SSH host".into());
        }
        if host.chars().any(char::is_whitespace) || host.contains(',') {
            return Err(format!("invalid SSH host {host:?}: enter only the destination (user@host or host)"));
        }
        if host.contains(':') {
            let (addr, zone) = host.split_once('%').map_or((host, None), |(a, z)| (a, Some(z)));
            let zone_ok = zone.is_none_or(|z| {
                !z.is_empty() && z.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            });
            let ipv6 = host.matches(':').count() >= 2
                && addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
                && zone_ok;
            if !ipv6 {
                let shown = host.split(':').next().unwrap_or_default();
                return Err(format!(
                    "invalid SSH host \"{shown}:<hidden>\": never put a password in the host field; SSH uses keys"
                ));
            }
        } else if !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            return Err("invalid SSH host: not a hostname or IP address".into());
        }
        let user = user.map(str::trim).filter(|u| !u.is_empty());
        if let Some(user) = user
            && (user.starts_with('-') || has_control(user) || user.chars().any(|c| c.is_whitespace() || c == '@'))
        {
            return Err("invalid SSH user".into());
        }
        if port == 0 {
            return Err("invalid SSH port 0".into());
        }
        if let Some(key) = key_path {
            let text = key.to_string_lossy();
            if text.starts_with('-') || has_control(&text) {
                return Err("unsafe SSH key path".into());
            }
        }
        Ok(SshTarget {
            host: host.to_owned(),
            user: user.map(str::to_owned),
            port,
            key_path: key_path.filter(|k| !k.as_os_str().is_empty()).map(Path::to_path_buf),
        })
    }

    /// `user@host` or `host`.
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

/// A saved `kind: ssh` connection: where to log in, and how to run Hermes there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshEntry {
    pub target: SshTarget,
    /// The `hermes` to run on the host; `None` finds it.
    pub remote_hermes_path: Option<String>,
    /// The host's profile to attach to (`hermes --profile <name>`); `None` is the default profile.
    pub remote_profile: Option<String>,
}

impl SshEntry {
    /// From a registry entry (`connections[]` of `gateway-connections.json`).
    pub fn from_entry(entry: &Value) -> Result<SshEntry, String> {
        if entry["kind"] != "ssh" {
            return Err("not an SSH connection".into());
        }
        let text = |k: &str| entry.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let port = match entry.get("port") {
            Some(Value::Number(n)) => n.as_u64().and_then(|p| u16::try_from(p).ok()).ok_or("invalid SSH port")?,
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().parse().map_err(|_| "invalid SSH port")?,
            _ => 22,
        };
        let key = text("keyPath").map(expand_local_home);
        let target = SshTarget::new(text("host").unwrap_or_default(), text("user"), port, key.as_deref())?;
        let remote_hermes_path = text("remoteHermesPath").map(str::to_owned);
        if let Some(path) = &remote_hermes_path {
            check_remote_path(path)?;
        }
        let remote_profile = text("remoteProfile").filter(|p| *p != "default").map(str::to_owned);
        if let Some(profile) = &remote_profile
            && !hermes_store::address::is_profile_id(profile)
        {
            return Err(format!("invalid remote profile {profile:?}"));
        }
        Ok(SshEntry { target, remote_hermes_path, remote_profile })
    }
}

/// `~/...` in a local key path, as `ssh` itself would read it.
fn expand_local_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// A remote path must be absolute or start with `~/` (`validateRemotePath`).
fn check_remote_path(path: &str) -> Result<(), String> {
    if path.contains(['\0', '\n', '\r']) {
        return Err("unsafe remote path".into());
    }
    if path == "~" || path.starts_with("~/") || path.starts_with('/') {
        Ok(())
    } else {
        Err(format!("a remote path must be absolute or start with ~/: {path:?}"))
    }
}

/// `value` single-quoted for a POSIX shell.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `value` quoted for the login shell sshd hands a command to (`loginShellQuote`): fish reads `\`
/// inside `'...'` as an escape where POSIX shells do not, so both `'` and `\` are closed out of
/// the quotes and escaped there, which every shell decodes the same way.
fn login_quote(value: &str) -> String {
    let mut out = String::from("'");
    for c in value.chars() {
        match c {
            '\'' => out.push_str(r"'\''"),
            '\\' => out.push_str(r"'\\'"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// A remote path for a POSIX shell, `~/` expanded by the remote shell.
pub(crate) fn remote_path(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", sh_quote(rest)),
        None if path == "~" => "\"$HOME\"".into(),
        None => sh_quote(path),
    }
}

/// What kind of SSH failure this is (`classifySshError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshErrorKind {
    /// The host key changed: refused until the user checks it (possible interception).
    HostKeyChanged,
    /// The key was refused, or authentication needs a prompt the app cannot answer.
    AuthFailed,
    /// The host needs an interactive check (Tailscale SSH).
    InteractiveAuth,
    /// Name not found, refused, no route, timed out.
    Unreachable,
    Timeout,
    /// The host is not one this client can drive (not Linux or macOS).
    UnsupportedHost,
    Unknown,
}

/// A failed SSH operation; the message is for the user and never carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshError {
    pub kind: SshErrorKind,
    pub message: String,
}

impl SshError {
    /// Whether retrying can help before the user changes something.
    pub fn is_permanent(&self) -> bool {
        matches!(
            self.kind,
            SshErrorKind::HostKeyChanged
                | SshErrorKind::AuthFailed
                | SshErrorKind::InteractiveAuth
                | SshErrorKind::UnsupportedHost
        )
    }
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Classify `ssh`'s stderr. Order matters: the host-key banner also says "WARNING".
pub fn classify(stderr: &str) -> SshErrorKind {
    let has = |needles: &[&str]| needles.iter().any(|n| stderr.to_ascii_lowercase().contains(&n.to_ascii_lowercase()));
    if has(&["REMOTE HOST IDENTIFICATION HAS CHANGED", "Host key verification failed", "Offending "]) {
        SshErrorKind::HostKeyChanged
    } else if has(&["Tailscale SSH requires an additional check", "login.tailscale.com/"]) {
        SshErrorKind::InteractiveAuth
    } else if has(&[
        "Permission denied",
        "Too many authentication failures",
        "no matching host key",
        "publickey",
        "keyboard-interactive",
    ]) {
        SshErrorKind::AuthFailed
    } else if has(&[
        "Could not resolve hostname",
        "Connection refused",
        "Connection timed out",
        "No route to host",
        "Network is unreachable",
        "Operation timed out",
        "Connection closed by",
        "Connection reset",
    ]) {
        SshErrorKind::Unreachable
    } else {
        SshErrorKind::Unknown
    }
}

/// The last line of stderr that says something, without a Tailscale one-time URL (also for the
/// CLI's own stderr when it ran over SSH).
pub(crate) fn stderr_tail(stderr: &str) -> String {
    let line = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.contains("https://") { "(details withheld: the message carries a link)".into() } else { line.to_owned() }
}

/// One host's SSH channel: options, the app-owned control socket, and the operations on it.
///
/// Every link to the same control socket in this process counts as a holder; the master is asked
/// to exit when the last one is dropped, so one connection's teardown never cuts another's
/// socket, forward or ticket channel (Electron's `ssh-control-master-holders.ts`). Every link to
/// one socket shares one `ensure` lock, and an `ensure` first waits out the `-O exit` a last
/// holder's drop started: a link made right after a teardown never adopts the dying master.
///
/// `ensure` may be dropped anywhere (a probe's deadline drops it): a teardown it was waiting for
/// stays recorded for the next one, and a master it was still starting is killed with it.
#[derive(Debug)]
pub struct SshLink {
    target: SshTarget,
    control_path: PathBuf,
    /// The `ssh` client to run.
    program: PathBuf,
    /// This control socket's `ensure` lock, shared by every link to it in this process: two
    /// concurrent `ensure`s would each start a master, and the second would unlink the first
    /// one's socket, leaving that master running where `-O exit` cannot reach it.
    ensuring: Arc<tokio::sync::Mutex<()>>,
}

/// One control socket as this process knows it.
#[derive(Default)]
struct Socket {
    /// Live links to it.
    holders: usize,
    ensuring: Arc<tokio::sync::Mutex<()>>,
    /// The `ssh -O exit`s last holders' drops started and nobody has seen finish yet.
    exiting: Vec<std::process::Child>,
    /// Last holders' drops between deciding to ask for an exit and recording it (the process is
    /// started outside the registry lock).
    closing: usize,
}

impl Socket {
    /// Whether a teardown is still under way (finished exits are reaped).
    fn tearing_down(&mut self) -> bool {
        self.exiting.retain_mut(|exit| matches!(exit.try_wait(), Ok(None)));
        self.closing > 0 || !self.exiting.is_empty()
    }
}

type Sockets = std::collections::HashMap<PathBuf, Socket>;

/// Control sockets in this process.
static SOCKETS: std::sync::Mutex<Option<Sockets>> = std::sync::Mutex::new(None);

fn sockets<T>(f: impl FnOnce(&mut Sockets) -> T) -> T {
    let mut guard = SOCKETS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Default::default))
}

/// Forget sockets nobody holds whose teardown is over (or never ran), reaping finished exits.
fn reap(all: &mut Sockets) {
    all.retain(|_, socket| socket.tearing_down() || socket.holders > 0);
}

impl Drop for SshLink {
    /// The last holder asks the master to exit without waiting (no runtime to wait on here). The
    /// decision is recorded under the registry lock (`closing`) and the exit once it started, so
    /// the next `ensure` waits for it; the process itself starts outside the lock.
    fn drop(&mut self) {
        let last = sockets(|all| {
            reap(all);
            let socket = all.entry(self.control_path.clone()).or_default();
            socket.holders = socket.holders.saturating_sub(1);
            let last = socket.holders == 0;
            socket.closing += usize::from(last);
            last
        });
        if !last {
            return;
        }
        let exit = self.close_now();
        sockets(|all| {
            let socket = all.entry(self.control_path.clone()).or_default();
            socket.closing -= 1;
            socket.exiting.extend(exit);
        });
    }
}

/// The default directory for control sockets: `<hermes root>/desktop-rune-ssh`, or a short one
/// under `/tmp` when that path would not fit `sun_path` (104 bytes on macOS, including the
/// temporary listener's suffix OpenSSH appends).
pub fn default_control_dir(hermes_root: &Path) -> PathBuf {
    let dir = hermes_root.join("desktop-rune-ssh");
    let longest = dir.join("0123456789abcdef.sock.0123456789abcdef");
    if longest.as_os_str().len() <= 104 {
        return dir;
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    let uid = rustix::process::getuid().as_raw().to_string();
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    let uid = std::env::var("USERNAME").unwrap_or_default();
    // Not TMPDIR: on macOS that path alone is close to the limit.
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    base.join(format!("hermes-rune-ssh-{uid}"))
}

impl SshLink {
    /// A link to `target`, its control socket in `control_dir` (named by a hash of the target, so
    /// reconnects reuse it and the path stays short).
    pub fn new(target: SshTarget, control_dir: &Path) -> SshLink {
        let id = serde_json::json!([
            target.user,
            target.host,
            target.port,
            target.key_path.as_ref().map(|k| k.to_string_lossy().into_owned())
        ]);
        let hash = Sha256::digest(id.to_string().as_bytes());
        let name: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
        let control_path = control_dir.join(format!("{name}.sock"));
        let ensuring = sockets(|all| {
            reap(all);
            let socket = all.entry(control_path.clone()).or_default();
            socket.holders += 1;
            socket.ensuring.clone()
        });
        SshLink { target, control_path, program: PathBuf::from("ssh"), ensuring }
    }

    /// Wait for the `-O exit`s earlier holders' drops started on this socket (killed if one
    /// outlasts [`SSH_CONNECT_TIMEOUT`]). Called holding the `ensure` lock, as a holder: no new
    /// exit can start meanwhile. The exits stay recorded until they are seen finished, so a wait
    /// that is dropped leaves them for the next one.
    async fn wait_for_teardown(&self) {
        let deadline = tokio::time::Instant::now() + SSH_CONNECT_TIMEOUT;
        let pending = || sockets(|all| all.get_mut(&self.control_path).is_some_and(Socket::tearing_down));
        while pending() {
            if tokio::time::Instant::now() >= deadline {
                let exits = sockets(|all| all.get_mut(&self.control_path).map(|s| std::mem::take(&mut s.exiting)));
                for mut exit in exits.unwrap_or_default() {
                    let _ = exit.kill();
                    let _ = exit.wait();
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Run this `ssh` client instead of the one on `PATH`.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> SshLink {
        self.program = program.into();
        self
    }

    pub fn target(&self) -> &SshTarget {
        &self.target
    }

    pub fn control_path(&self) -> &Path {
        &self.control_path
    }

    /// The options every invocation shares, then the port and identity.
    fn options(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        let mut opt = |o: String| {
            args.push("-o".into());
            args.push(o.into());
        };
        opt(format!("ControlPath={}", self.control_path.display()));
        opt("ControlMaster=auto".into());
        opt(format!("ControlPersist={CONTROL_PERSIST_SECS}"));
        opt("BatchMode=yes".into());
        opt("StrictHostKeyChecking=accept-new".into());
        opt("ExitOnForwardFailure=yes".into());
        opt(format!("ConnectTimeout={}", SSH_CONNECT_TIMEOUT.as_secs()));
        opt("ServerAliveInterval=15".into());
        opt("ServerAliveCountMax=3".into());
        opt("TCPKeepAlive=yes".into());
        if self.target.port != 22 {
            args.push("-p".into());
            args.push(self.target.port.to_string().into());
        }
        if let Some(key) = &self.target.key_path {
            args.push("-i".into());
            args.push(key.clone().into_os_string());
        }
        args
    }

    fn ssh(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.stdin(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }

    /// `ssh ... -- <dest> sh -c '<script>'`: `script` runs under a POSIX shell whatever the login
    /// shell is. The local process ends the remote one when killed (stdin closes, the channel
    /// goes).
    pub fn exec(&self, script: &str) -> Command {
        let mut cmd = self.ssh();
        cmd.args(self.options());
        cmd.arg("--").arg(self.target.destination()).arg(format!("sh -c {}", login_quote(script)));
        cmd.kill_on_drop(true);
        cmd
    }

    fn control(&self, op: &str, extra: &[String]) -> Command {
        let mut cmd = self.ssh();
        cmd.arg("-O").arg(op).args(extra).args(self.options()).arg("--").arg(self.target.destination());
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        cmd.kill_on_drop(true);
        cmd
    }

    /// What `ssh`'s stderr says went wrong, when a command over the channel exited 255 (`ssh`'s
    /// own failure, never the command's).
    pub fn transport_error(&self, stderr: &str) -> SshError {
        self.failed(stderr, SshErrorKind::Unreachable)
    }

    fn failed(&self, stderr: &str, fallback: SshErrorKind) -> SshError {
        let kind = if stderr.trim().is_empty() { fallback } else { classify(stderr) };
        let dest = self.target.destination();
        let detail = stderr_tail(stderr);
        let message = match kind {
            SshErrorKind::HostKeyChanged => format!(
                "The host key of {dest} has CHANGED since the last connection: this may be an interception, or a \
                 reinstalled server. SSH refused to connect. Check it, then remove the old key with \
                 `ssh-keygen -R {}`. ({detail})",
                self.target.host
            ),
            SshErrorKind::AuthFailed => format!(
                "SSH sign-in to {dest} failed. The app runs ssh without prompts, so a key with a passphrase must be \
                 loaded into ssh-agent (`ssh-add`), or named in the connection or ~/.ssh/config. ({detail})"
            ),
            SshErrorKind::InteractiveAuth => format!(
                "{dest} asks for an interactive browser check (Tailscale SSH). Run `ssh {dest} true` in a terminal \
                 once, then retry."
            ),
            SshErrorKind::Unreachable => format!("Could not reach {dest} over SSH: {detail}"),
            SshErrorKind::Timeout => format!("SSH to {dest} timed out (the connection may be half-open)."),
            SshErrorKind::UnsupportedHost | SshErrorKind::Unknown => format!("SSH to {dest} failed: {detail}"),
        };
        SshError { kind, message }
    }

    /// Run `cmd` to completion within `timeout`.
    async fn run(&self, mut cmd: Command, timeout: Duration) -> Result<std::process::Output, SshError> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let dest = self.target.destination();
        match tokio::time::timeout(timeout, cmd.output()).await {
            Err(_) => Err(SshError {
                kind: SshErrorKind::Timeout,
                message: format!("SSH to {dest} timed out (the connection may be half-open)."),
            }),
            Ok(Err(e)) => Err(SshError { kind: SshErrorKind::Unknown, message: format!("cannot run ssh: {e}") }),
            Ok(Ok(out)) => Ok(out),
        }
    }

    /// Run a short shell script on the host; its stdout, or why it failed (exit 255 is ssh's own
    /// failure; any other non-zero exit is the script's and is returned in `Ok`).
    pub async fn script(&self, script: &str) -> Result<std::process::Output, SshError> {
        self.script_within(script, SSH_EXEC_TIMEOUT).await
    }

    /// [`SshLink::script`] with another deadline.
    pub async fn script_within(&self, script: &str, timeout: Duration) -> Result<std::process::Output, SshError> {
        let out = self.run(self.exec(script), timeout).await?;
        if out.status.code() == Some(255) {
            return Err(self.failed(&String::from_utf8_lossy(&out.stderr), SshErrorKind::Unreachable));
        }
        Ok(out)
    }

    /// Make sure the master runs; `Ok(true)` when it had to be (re)started (forwards made before
    /// are gone). A master that answers `-O check` but cannot run a command is replaced.
    pub async fn ensure(&self) -> Result<bool, SshError> {
        if cfg!(windows) {
            return Err(SshError {
                kind: SshErrorKind::UnsupportedHost,
                message: "SSH connections need OpenSSH's ControlMaster, which Windows' OpenSSH lacks: not supported \
                          on Windows yet."
                    .into(),
            });
        }
        let _one = self.ensuring.lock().await;
        self.wait_for_teardown().await;
        self.prepare_control_dir()?;
        let alive = self.run(self.control("check", &[]), SSH_CONNECT_TIMEOUT).await.is_ok_and(|o| o.status.success());
        if alive && self.script("exit 0").await.is_ok_and(|o| o.status.success()) {
            return Ok(false);
        }
        if alive {
            // Wedged: drop it so ControlMaster=auto cannot reattach to it.
            let _ = self.run(self.control("exit", &[]), SSH_CONNECT_TIMEOUT).await;
        }
        let _ = std::fs::remove_file(&self.control_path);
        // `-f` backgrounds ssh once the master is up: the command returns then. Its descriptors
        // are moved to /dev/null by ssh, but stdout is null here anyway and only the exit matters.
        let mut master = self.ssh();
        master.arg("-M").arg("-N").arg("-f").args(self.options()).arg("--").arg(self.target.destination());
        // An `ensure` dropped while it connects takes the client with it: killed before it forks
        // the master, there is none to hold. (Once forked, it has exited, and the master is this
        // socket's, which the last holder's drop closes.)
        master.stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = master
            .spawn()
            .map_err(|e| SshError { kind: SshErrorKind::Unknown, message: format!("cannot run ssh: {e}") })?;
        let mut stderr = child.stderr.take();
        let status = tokio::time::timeout(SSH_CONNECT_TIMEOUT + Duration::from_secs(5), child.wait()).await;
        let dest = self.target.destination();
        match status {
            Ok(Ok(status)) if status.success() => {}
            Ok(Ok(_)) => {
                let mut text = String::new();
                if let Some(s) = stderr.as_mut() {
                    use tokio::io::AsyncReadExt as _;
                    let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_string(&mut text)).await;
                }
                return Err(self.failed(&text, SshErrorKind::Unreachable));
            }
            Ok(Err(e)) => return Err(SshError { kind: SshErrorKind::Unknown, message: format!("ssh: {e}") }),
            Err(_) => {
                let _ = child.kill().await;
                return Err(SshError {
                    kind: SshErrorKind::Timeout,
                    message: format!("SSH to {dest} did not connect within {} s.", SSH_CONNECT_TIMEOUT.as_secs()),
                });
            }
        }
        let uname = self.script("uname -s").await?;
        let os = String::from_utf8_lossy(&uname.stdout).trim().to_owned();
        if !matches!(os.as_str(), "Linux" | "Darwin") {
            // Not left running: the next `ensure` would find it alive and skip this check.
            let _ = self.run(self.control("exit", &[]), SSH_CONNECT_TIMEOUT).await;
            return Err(SshError {
                kind: SshErrorKind::UnsupportedHost,
                message: format!("{dest} runs {os:?}: this client drives Linux and macOS hosts over SSH."),
            });
        }
        Ok(true)
    }

    /// The control directory: created 0700, a directory this user owns (no symlink).
    fn prepare_control_dir(&self) -> Result<(), SshError> {
        let Some(dir) = self.control_path.parent() else { return Ok(()) };
        let unsafe_dir = |why: String| SshError {
            kind: SshErrorKind::Unknown,
            message: format!("unsafe SSH control directory {}: {why}", dir.display()),
        };
        std::fs::create_dir_all(dir).map_err(|e| unsafe_dir(e.to_string()))?;
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let meta = std::fs::symlink_metadata(dir).map_err(|e| unsafe_dir(e.to_string()))?;
            let me = rustix::process::getuid().as_raw();
            if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != me {
                return Err(unsafe_dir("not a directory owned by this user".into()));
            }
            if meta.mode() & 0o777 != 0o700 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| unsafe_dir(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Forward `127.0.0.1:<local>` here to `127.0.0.1:<remote>` on the host.
    pub async fn forward(&self, local: u16, remote: u16) -> Result<(), SshError> {
        let spec = format!("127.0.0.1:{local}:127.0.0.1:{remote}");
        let out = self.run(self.control("forward", &["-L".into(), spec]), SSH_CONNECT_TIMEOUT).await?;
        if out.status.success() {
            Ok(())
        } else {
            Err(self.failed(&String::from_utf8_lossy(&out.stderr), SshErrorKind::Unknown))
        }
    }

    /// Stop a forward (best effort).
    pub async fn cancel_forward(&self, local: u16, remote: u16) {
        let spec = format!("127.0.0.1:{local}:127.0.0.1:{remote}");
        let _ = self.run(self.control("cancel", &["-L".into(), spec]), SSH_CONNECT_TIMEOUT).await;
    }

    /// Ask the master to exit and wait for it (explicit teardown, whoever else holds it).
    pub async fn close(&self) {
        let _ = self.run(self.control("exit", &[]), SSH_CONNECT_TIMEOUT).await;
    }

    /// Ask the master to exit, without waiting (the last holder's drop); the running `ssh -O exit`.
    fn close_now(&self) -> Option<std::process::Child> {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.arg("-O").arg("exit").args(self.options()).arg("--").arg(self.target.destination());
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.spawn().ok()
    }

    /// The `hermes` to run on the host: `explicit` when it is executable there (else an error
    /// naming it), otherwise found (`locateHermes`).
    pub async fn locate_hermes(&self, explicit: Option<&str>) -> Result<String, LocateError> {
        if let Some(path) = explicit {
            check_remote_path(path).map_err(LocateError::NotFound)?;
            let out = self.script(&format!("[ -x {} ]", remote_path(path))).await.map_err(LocateError::Ssh)?;
            return if out.status.success() {
                Ok(path.to_owned())
            } else {
                Err(LocateError::NotFound(format!(
                    "The Hermes path set for this connection is not an executable on the host: {path:?}. Check it \
                     (the full path to `hermes`, e.g. ~/.local/bin/hermes), or clear it to find Hermes automatically."
                )))
            };
        }
        // A login shell first (a plain `ssh host cmd` PATH misses user installs), then the
        // installer's locations: per user, system-wide, the legacy venv.
        let script = "found=$(bash -lc 'command -v hermes' 2>/dev/null </dev/null | tail -n 1); \
            for c in \"$found\" \"$HOME/.local/bin/hermes\" /usr/local/bin/hermes \"$HOME/.hermes/hermes-agent/venv/bin/hermes\"; do \
            if [ -n \"$c\" ] && [ -x \"$c\" ]; then printf '%s\\n' \"$c\"; exit 0; fi; done; exit 3";
        let out = self.script(script).await.map_err(LocateError::Ssh)?;
        let found = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && found.starts_with('/') {
            Ok(found)
        } else {
            Err(LocateError::NotFound(format!(
                "Hermes is not installed on {} (no `hermes` executable found). Install it there, or set the Hermes \
                 path in the connection.",
                self.target.destination()
            )))
        }
    }
}

/// Why no `hermes` was found on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocateError {
    Ssh(SshError),
    /// Nothing to run there: the user must install Hermes or fix the path.
    NotFound(String),
}

impl std::fmt::Display for LocateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LocateError::Ssh(e) => e.fmt(f),
            LocateError::NotFound(m) => f.write_str(m),
        }
    }
}

/// A free port on `127.0.0.1` here (bound, read, released: the forward takes it right after).
pub(crate) fn free_local_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn targets_refuse_what_ssh_could_read_as_options_and_hide_typed_passwords() {
        assert!(SshTarget::new("vps.example", Some("ubuntu"), 22, None).is_ok());
        assert!(SshTarget::new("fe80::1%en0", None, 22, None).is_ok());
        assert!(SshTarget::new("fe80::1%$(id)", None, 22, None).is_err());
        assert!(SshTarget::new("-oProxyCommand=x", None, 22, None).is_err());
        assert!(SshTarget::new("host name", None, 22, None).is_err());
        assert!(SshTarget::new("a,b", None, 22, None).is_err());
        let e = SshTarget::new("host:hunter2", None, 22, None).expect_err("a password in the host");
        assert!(!e.contains("hunter2"), "{e}");
        assert!(SshTarget::new("h", Some("-l"), 22, None).is_err());
        assert!(SshTarget::new("h", Some("a@b"), 22, None).is_err());
        assert!(SshTarget::new("h", None, 0, None).is_err());
        assert!(SshTarget::new("h", None, 22, Some(Path::new("-F/x"))).is_err());
    }

    #[test]
    fn an_entry_names_the_target_the_hermes_path_and_the_profile() {
        let entry = json!({"id": "vps", "kind": "ssh", "label": "VPS", "host": "43.0.0.1", "user": "ubuntu",
            "port": 2222, "keyPath": "/k/id", "remoteHermesPath": "~/.local/bin/hermes", "remoteProfile": "work"});
        let e = SshEntry::from_entry(&entry).expect("entry");
        assert_eq!(e.target.destination(), "ubuntu@43.0.0.1");
        assert_eq!(e.target.port, 2222);
        assert_eq!(e.remote_profile.as_deref(), Some("work"));
        let default = json!({"kind": "ssh", "host": "h", "remoteProfile": "default", "remoteHermesPath": "rel/hermes"});
        assert!(SshEntry::from_entry(&default).is_err(), "a relative remote path is refused");
        let default = json!({"kind": "ssh", "host": "h", "remoteProfile": "default"});
        assert_eq!(SshEntry::from_entry(&default).expect("entry").remote_profile, None);
    }

    #[test]
    fn the_login_shell_quote_closes_out_backslashes_too() {
        assert_eq!(login_quote(r"a'b\c"), r"'a'\''b'\\'c'");
    }

    /// A POSIX `sh` decodes it to the original (the remote shell is POSIX; Windows has none to ask).
    #[cfg(unix)]
    #[test]
    fn a_posix_shell_decodes_the_login_shell_quote() {
        let value = r"x'y\z $(id)";
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf '%s' {}", login_quote(value)))
            .output()
            .expect("sh");
        assert_eq!(String::from_utf8_lossy(&out.stdout), value);
    }

    #[test]
    fn quoting_survives_quotes_and_expands_only_the_home() {
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(remote_path("~/.local/bin/hermes"), "\"$HOME\"/'.local/bin/hermes'");
        assert_eq!(remote_path("/opt/h's"), "'/opt/h'\\''s'");
    }

    #[test]
    fn ssh_failures_are_classified_host_key_first() {
        let changed = "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nPermission denied";
        assert_eq!(classify(changed), SshErrorKind::HostKeyChanged);
        assert_eq!(classify("ubuntu@h: Permission denied (publickey)."), SshErrorKind::AuthFailed);
        assert_eq!(classify("ssh: Could not resolve hostname x"), SshErrorKind::Unreachable);
        assert_eq!(classify("something odd"), SshErrorKind::Unknown);
        assert!(SshError { kind: SshErrorKind::AuthFailed, message: String::new() }.is_permanent());
        assert!(!SshError { kind: SshErrorKind::Unreachable, message: String::new() }.is_permanent());
        assert!(stderr_tail("To authenticate, visit: https://login.tailscale.com/a/123").contains("withheld"));
    }

    #[test]
    fn every_invocation_runs_batch_mode_on_the_apps_control_socket() {
        let target = SshTarget::new("h", Some("u"), 2222, Some(Path::new("/k/id"))).expect("target");
        let link = SshLink::new(target, Path::new("/c"));
        let args: Vec<String> = link.options().iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let joined = args.join(" ");
        for want in ["BatchMode=yes", "StrictHostKeyChecking=accept-new", "ControlMaster=auto", "-p 2222", "-i /k/id"] {
            assert!(joined.contains(want), "{joined}");
        }
        assert!(link.control_path().starts_with("/c") && link.control_path().to_string_lossy().ends_with(".sock"));
        let other = SshLink::new(SshTarget::new("h", Some("v"), 2222, None).expect("t"), Path::new("/c"));
        assert_ne!(link.control_path(), other.control_path());
    }
}
