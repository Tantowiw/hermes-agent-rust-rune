//! `hermes gateway attach --json`: find (or start) the gateway for a profile.

use crate::ssh::{SshLink, remote_path, sh_quote};
use hermes_platform::Sensitive;
use serde::{Deserialize, Deserializer};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

/// `attach --start` may wait up to 60 s for a gateway (`DEFAULT_ENSURE_TIMEOUT`); Electron gives
/// it 15 s of grace on top (`electron/local-gateway.ts`).
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(75);

/// How to run the `hermes` CLI: which binary, and which `HERMES_HOME` (profile) it acts on.
/// [`crate::resolve_hermes`] finds the program the way Electron does. With [`HermesCommand::ssh`]
/// the CLI runs on another machine (`program`, `home` and `env` are then the host's).
#[derive(Clone, Debug)]
pub struct HermesCommand {
    pub program: PathBuf,
    /// Arguments before the CLI's own (`-m hermes_cli.main` when the program is a Python).
    pub prefix: Vec<OsString>,
    /// `None` uses the CLI's own default (`~/.hermes`).
    pub home: Option<PathBuf>,
    /// Extra environment, e.g. `HERMES_GATEWAY_LOCK_DIR` to keep a test gateway off the user's
    /// host rendezvous (`gateway/status.py::_get_lock_dir`).
    pub env: Vec<(OsString, OsString)>,
    /// Start from an empty environment (only `env` and `HERMES_HOME` are set). Tests use it: a
    /// gateway started on macOS becomes a launchd job that records the environment it was given.
    pub clear_env: bool,
    /// Run on the host behind this SSH channel instead of here.
    pub ssh: Option<Arc<SshLink>>,
}

impl HermesCommand {
    /// `program` with the CLI's defaults: no prefix, the user's `HERMES_HOME`, this environment.
    pub fn new(program: impl Into<PathBuf>) -> HermesCommand {
        HermesCommand {
            program: program.into(),
            prefix: Vec::new(),
            home: None,
            env: Vec::new(),
            clear_env: false,
            ssh: None,
        }
    }

    /// A tokio command for `hermes <args>`: stdin closed, `HERMES_HOME` set when given, and the
    /// variables that must not leak into a daemon removed (as `electron/backend-env.ts` does).
    pub fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        if let Some(link) = &self.ssh {
            let mut cmd = link.exec(&self.remote_script(&args));
            cmd.stdin(Stdio::null());
            return cmd;
        }
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix);
        cmd.args(args);
        if self.clear_env {
            cmd.env_clear();
        }
        cmd.env_remove("PYTHONPATH")
            .env_remove("PYTHONHOME")
            .env_remove("HERMES_DESKTOP_DEV_SERVER")
            .env("PYTHONUTF8", "1");
        if let Some(home) = &self.home {
            cmd.env("HERMES_HOME", home);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::null());
        cmd.kill_on_drop(true);
        // A GUI app would otherwise flash a console for every probe and keep one open for
        // `tickets --serve` (`windowsHide: true` in Electron).
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }

    /// The POSIX shell script that runs `hermes <args>` on an SSH host with the same environment
    /// rules as [`HermesCommand::command`] here: `env -i` when the environment is cleared, the
    /// variables that must not reach a daemon removed, `HERMES_HOME` and `env` set.
    fn remote_script(&self, args: &[OsString]) -> String {
        let mut words = vec!["exec".to_owned(), "env".to_owned()];
        if self.clear_env {
            words.push("-i".into());
        } else {
            for name in ["PYTHONPATH", "PYTHONHOME", "HERMES_DESKTOP_DEV_SERVER"] {
                words.push("-u".into());
                words.push(name.into());
            }
        }
        words.push("PYTHONUTF8=1".into());
        if let Some(home) = &self.home {
            words.push(format!("HERMES_HOME={}", remote_path(&home.to_string_lossy())));
        }
        for (k, v) in &self.env {
            words.push(format!("{}={}", k.to_string_lossy(), remote_path(&v.to_string_lossy())));
        }
        words.push(remote_path(&self.program.to_string_lossy()));
        words.extend(self.prefix.iter().chain(args).map(|a| sh_quote(&a.to_string_lossy())));
        words.join(" ")
    }
}

/// The gateway endpoint `attach` and `tickets --serve` report (extra keys are ignored).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Endpoint {
    pub api_origin: String,
    pub instance_id: String,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub authority_epoch: Option<i64>,
    #[serde(default)]
    pub runtime_protocol: Option<i64>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub code_sha: Option<String>,
    /// The home whose control socket answers for this endpoint: the profile's own, or the
    /// default multiplexer's root when that serves the profile.
    #[serde(default)]
    pub control_home: Option<String>,
}

impl Endpoint {
    /// The profile whose `hermes --profile P gateway restart` replaces the process behind this
    /// endpoint (`gatewayOwnerProfile`): `default` for the multiplexer root or a profile it
    /// serves, else the profile's own name.
    pub fn owner_profile(&self) -> String {
        let home = self.control_home.as_deref().filter(|h| !h.is_empty()).or(self.profile_id.as_deref()).unwrap_or("");
        let home = std::path::Path::new(home);
        match (home.parent().and_then(|p| p.file_name()), home.file_name()) {
            (Some(parent), Some(name)) if parent == "profiles" => name.to_string_lossy().into_owned(),
            _ => "default".to_owned(),
        }
    }
}

fn sensitive_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Sensitive<String>>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(Sensitive))
}

fn sensitive_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Sensitive<Vec<String>>, D::Error> {
    Ok(Sensitive(Vec::<String>::deserialize(d)?))
}

/// What `attach --json` returned. The ticket (and the subprotocol list that carries it) never
/// prints: both are [`Sensitive`].
#[derive(Clone, Debug, Deserialize)]
pub struct Attach {
    pub state: String,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    pub endpoint: Option<Endpoint>,
    /// `api_origin` + `/api/ws`, as a `ws://` URL.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "no_protocols", deserialize_with = "sensitive_vec")]
    pub protocols: Sensitive<Vec<String>>,
    /// A single-use WebSocket ticket bound to this profile (use `tickets --serve` for host scope).
    #[serde(default, deserialize_with = "sensitive_opt")]
    pub ticket: Option<Sensitive<String>>,
    #[serde(default)]
    pub client_code_sha: Option<String>,
}

fn no_protocols() -> Sensitive<Vec<String>> {
    Sensitive(Vec::new())
}

impl Attach {
    /// The WebSocket URL, derived from the endpoint when `url` is absent.
    pub fn ws_url(&self) -> Option<String> {
        if let Some(url) = &self.url {
            return Some(url.clone());
        }
        let origin = &self.endpoint.as_ref()?.api_origin;
        let ws = origin
            .strip_prefix("http://")
            .map(|r| format!("ws://{r}"))
            .or_else(|| origin.strip_prefix("https://").map(|r| format!("wss://{r}")))?;
        Some(format!("{}/api/ws", ws.trim_end_matches('/')))
    }

    /// The gateway runs other code than this CLI (`code_sha` differs): Electron restarts it with
    /// `hermes gateway restart --detach` (`electron/local-gateway.ts`).
    pub fn is_stale(&self) -> bool {
        self.stale_code().is_some()
    }

    /// `(gateway, client)` commits when a ready owner provably runs other code than this CLI (a
    /// gateway that outlived `hermes update` answers model calls 503 "Restart required"); `None`
    /// when they match, ignoring case, or either side cannot name its code (`staleGatewayCode`).
    pub fn stale_code(&self) -> Option<(String, String)> {
        let gateway = self.endpoint.as_ref()?.code_sha.as_deref().filter(|s| !s.is_empty())?;
        let client = self.client_code_sha.as_deref().filter(|s| !s.is_empty())?;
        (!gateway.eq_ignore_ascii_case(client)).then(|| (gateway.to_owned(), client.to_owned()))
    }

    /// A restart's after-turn wait that still hands out its endpoint (attachable).
    pub fn is_restart_wait(&self) -> bool {
        self.state == "draining" && self.reason_code.as_deref() == Some("restart_wait") && self.endpoint.is_some()
    }
}

/// Whether `origin` is a loopback HTTP origin (`http://127.0.0.1:…`, `http://[::1]:…`,
/// `http://localhost:…`).
fn is_loopback(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or("");
    let host = if host.starts_with('[') {
        host.split(']').next().map(|h| format!("{h}]"))
    } else {
        host.split(':').next().map(str::to_owned)
    };
    matches!(host.as_deref(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

/// Why `hermes gateway attach` gave no usable endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachError {
    /// The command did not finish in time (a cold first start installs dependencies).
    TimedOut {
        secs: u64,
    },
    /// The `hermes` program could not be run at all.
    CannotRun(String),
    /// It ran but printed no JSON: a Hermes too old to have the command.
    NoJson {
        exit: Option<i32>,
        stderr_tail: String,
    },
    /// The JSON line did not parse (`what` names the serde category; the line itself carries the
    /// ticket and is never echoed).
    BadJson {
        what: &'static str,
        bytes: usize,
    },
    /// The gateway is not ready (`starting`, `absent`, `draining`, ...).
    NotReady {
        state: String,
        reason_code: Option<String>,
        message: String,
    },
    NoEndpoint,
    /// The endpoint is not on this machine: this client only dials loopback.
    NotLoopback(String),
    UnsupportedProtocol(Option<i64>),
    NoSessionAuthority,
}

impl AttachError {
    /// An update owns the install: the CLI's fence answers `draining` / `update_paused` and
    /// starts nothing until it finishes (`gateway_runtime._fenced_verdict`).
    pub fn is_update_paused(&self) -> bool {
        matches!(self, AttachError::NotReady { reason_code: Some(code), .. } if code == "update_paused")
    }

    /// Whether retrying can help. A missing or too-old CLI, or an endpoint this client must not
    /// dial, stays that way until the user changes something.
    pub fn is_permanent(&self) -> bool {
        // Exit 255 is `ssh` failing to reach the host, not an old CLI.
        if matches!(self, AttachError::NoJson { exit: Some(255), .. }) {
            return false;
        }
        matches!(
            self,
            AttachError::CannotRun(_)
                | AttachError::NoJson { .. }
                | AttachError::NotLoopback(_)
                | AttachError::UnsupportedProtocol(_)
                | AttachError::NoSessionAuthority
        )
    }
}

impl std::fmt::Display for AttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttachError::TimedOut { secs } => write!(f, "attach did not answer within {secs} s"),
            AttachError::CannotRun(e) => write!(f, "cannot run hermes: {e}"),
            AttachError::NoJson { exit, stderr_tail } => {
                write!(f, "attach printed no JSON (exit {exit:?}; an older Hermes lacks the command): {stderr_tail}")
            }
            AttachError::BadJson { what, bytes } => write!(f, "attach JSON did not parse ({bytes} bytes): {what}"),
            AttachError::NotReady { state, reason_code, message } => {
                write!(f, "gateway {state} ({}): {message}", reason_code.as_deref().unwrap_or("-"))
            }
            AttachError::NoEndpoint => f.write_str("attach returned no endpoint"),
            AttachError::NotLoopback(origin) => write!(f, "attach returned a non-loopback endpoint {origin}"),
            AttachError::UnsupportedProtocol(p) => write!(f, "unsupported runtime_protocol {p:?}"),
            AttachError::NoSessionAuthority => f.write_str("gateway lacks session-authority-v1"),
        }
    }
}

impl std::error::Error for AttachError {}

/// Run `hermes gateway attach --json` (`--start` starts a gateway when none serves the profile).
/// Accepts what Electron accepts: `ready`, or `draining` with `restart_wait`, on a loopback
/// endpoint speaking runtime protocol 1 with the session authority.
pub async fn attach(hermes: &HermesCommand, start: bool) -> Result<Attach, AttachError> {
    attach_within(hermes, start, ATTACH_TIMEOUT).await
}

/// [`attach`] with another deadline: a profile that has never run installs its Python
/// dependencies on its first start, which can take minutes on a cold package cache.
pub async fn attach_within(hermes: &HermesCommand, start: bool, timeout: Duration) -> Result<Attach, AttachError> {
    let mut args = vec!["gateway", "attach", "--json"];
    if start {
        args.push("--start");
    }
    let run = hermes.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).output();
    let out = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| AttachError::TimedOut { secs: timeout.as_secs() })?
        .map_err(|e| AttachError::CannotRun(format!("{}: {e}", hermes.program.display())))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(line) = stdout.lines().rev().find(|l| l.trim_start().starts_with('{')) else {
        // The last line, withheld when it carries a link (it ends up in status text and the log).
        let stderr_tail = crate::ssh::stderr_tail(&String::from_utf8_lossy(&out.stderr));
        return Err(AttachError::NoJson { exit: out.status.code(), stderr_tail });
    };
    // Never echo the line: it carries the ticket.
    let attach: Attach =
        serde_json::from_str(line).map_err(|e| AttachError::BadJson { what: e.classify_name(), bytes: line.len() })?;
    validate(attach)
}

/// The checks on a parsed `attach` answer.
fn validate(attach: Attach) -> Result<Attach, AttachError> {
    let restart_wait = attach.state == "draining" && attach.reason_code.as_deref() == Some("restart_wait");
    if attach.state != "ready" && !restart_wait {
        return Err(AttachError::NotReady {
            state: attach.state.clone(),
            reason_code: attach.reason_code.clone(),
            message: attach.message.as_deref().or(attach.detail.as_deref()).unwrap_or("").to_owned(),
        });
    }
    let endpoint = attach.endpoint.as_ref().ok_or(AttachError::NoEndpoint)?;
    if !is_loopback(&endpoint.api_origin) {
        return Err(AttachError::NotLoopback(endpoint.api_origin.clone()));
    }
    if endpoint.runtime_protocol != Some(1) {
        return Err(AttachError::UnsupportedProtocol(endpoint.runtime_protocol));
    }
    if !endpoint.capabilities.iter().any(|c| c == "session-authority-v1") {
        return Err(AttachError::NoSessionAuthority);
    }
    Ok(attach)
}

trait ClassifyName {
    fn classify_name(&self) -> &'static str;
}

impl ClassifyName for serde_json::Error {
    fn classify_name(&self) -> &'static str {
        match self.classify() {
            serde_json::error::Category::Io => "io",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "unexpected shape",
            serde_json::error::Category::Eof => "truncated",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: serde_json::Value) -> Attach {
        serde_json::from_value(v).expect("parses")
    }

    #[test]
    fn ws_url_follows_the_endpoint_origin() {
        let a = parse(serde_json::json!({
            "state": "ready",
            "endpoint": {"api_origin": "http://127.0.0.1:52011", "instance_id": "i1", "extra": 1}
        }));
        assert_eq!(a.ws_url().as_deref(), Some("ws://127.0.0.1:52011/api/ws"));
    }

    #[test]
    fn the_ticket_never_prints() {
        let a = parse(serde_json::json!({
            "state": "ready", "ticket": "t0p-secret",
            "protocols": ["hermes-gateway-v1", "hermes-gateway-ticket.t0p-secret"],
            "endpoint": {"api_origin": "http://127.0.0.1:1", "instance_id": "i"}
        }));
        let text = format!("{a:?}");
        assert!(!text.contains("t0p-secret"), "{text}");
        assert_eq!(a.ticket.as_ref().map(|t| t.0.as_str()), Some("t0p-secret"));
    }

    #[test]
    fn staleness_compares_code_shas() {
        let a = parse(serde_json::json!({"state": "ready", "client_code_sha": "a",
            "endpoint": {"api_origin": "http://127.0.0.1:1", "instance_id": "i", "code_sha": "b"}}));
        assert!(a.is_stale());
        let b = parse(serde_json::json!({"state": "ready", "client_code_sha": "a",
            "endpoint": {"api_origin": "http://127.0.0.1:1", "instance_id": "i", "code_sha": "a"}}));
        assert!(!b.is_stale());
    }

    fn ready(endpoint: serde_json::Value) -> Attach {
        parse(serde_json::json!({"state": "ready", "endpoint": endpoint}))
    }

    #[test]
    fn a_healthy_gateway_passes_validation() {
        let a = ready(serde_json::json!({"api_origin": "http://127.0.0.1:1", "instance_id": "i",
            "runtime_protocol": 1, "capabilities": ["session-authority-v1"]}));
        assert!(validate(a).is_ok());
    }

    #[test]
    fn a_gateway_that_is_starting_is_worth_retrying() {
        let a = parse(serde_json::json!({"state": "starting", "reason_code": "boot", "message": "warming"}));
        let e = validate(a).expect_err("not ready");
        assert!(matches!(&e, AttachError::NotReady { state, .. } if state == "starting"));
        assert!(!e.is_permanent());
        assert!(!AttachError::TimedOut { secs: 75 }.is_permanent());
        assert!(!AttachError::BadJson { what: "truncated", bytes: 3 }.is_permanent());
    }

    #[test]
    fn endpoints_this_client_cannot_use_are_permanent() {
        let cases = [
            (
                serde_json::json!({"api_origin": "http://10.0.0.5:1", "instance_id": "i", "runtime_protocol": 1,
                "capabilities": ["session-authority-v1"]}),
                "non-loopback",
            ),
            (
                serde_json::json!({"api_origin": "http://127.0.0.1:1", "instance_id": "i", "runtime_protocol": 2,
                "capabilities": ["session-authority-v1"]}),
                "runtime_protocol",
            ),
            (
                serde_json::json!({"api_origin": "http://127.0.0.1:1", "instance_id": "i", "runtime_protocol": 1}),
                "session-authority",
            ),
        ];
        for (endpoint, says) in cases {
            let e = validate(ready(endpoint)).expect_err(says);
            assert!(e.is_permanent(), "{e}");
            assert!(e.to_string().contains(says), "{e}");
        }
        assert!(AttachError::CannotRun("ENOENT".into()).is_permanent());
        assert!(AttachError::NoJson { exit: Some(2), stderr_tail: String::new() }.is_permanent());
    }

    #[test]
    fn only_loopback_origins_are_accepted() {
        assert!(is_loopback("http://127.0.0.1:52011"));
        assert!(is_loopback("http://[::1]:52011"));
        assert!(is_loopback("http://localhost:1"));
        assert!(!is_loopback("http://10.0.0.5:52011"));
        assert!(!is_loopback("https://127.0.0.1:1"));
        assert!(!is_loopback("http://127.0.0.1.evil.example:1"));
    }
}
