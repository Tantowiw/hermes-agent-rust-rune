//! `hermes gateway attach --json`: find (or start) the gateway for a profile.

use hermes_platform::Sensitive;
use serde::{Deserialize, Deserializer};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// `attach --start` may wait up to 60 s for a gateway (`DEFAULT_ENSURE_TIMEOUT`); Electron gives
/// it 15 s of grace on top (`electron/local-gateway.ts`).
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(75);

/// How to run the `hermes` CLI: which binary, and which `HERMES_HOME` (profile) it acts on.
#[derive(Clone, Debug)]
pub struct HermesCommand {
    pub program: PathBuf,
    /// `None` uses the CLI's own default (`~/.hermes`).
    pub home: Option<PathBuf>,
    /// Extra environment, e.g. `HERMES_GATEWAY_LOCK_DIR` to keep a test gateway off the user's
    /// host rendezvous (`gateway/status.py::_get_lock_dir`).
    pub env: Vec<(OsString, OsString)>,
    /// Start from an empty environment (only `env` and `HERMES_HOME` are set). Tests use it: a
    /// gateway started on macOS becomes a launchd job that records the environment it was given.
    pub clear_env: bool,
}

impl HermesCommand {
    /// A tokio command for `hermes <args>`: stdin closed, `HERMES_HOME` set when given, and the
    /// variables that must not leak into a daemon removed (as `electron/backend-env.ts` does).
    pub fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut cmd = Command::new(&self.program);
        cmd.args(args.into_iter().map(Into::into));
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
        cmd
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
        match (self.endpoint.as_ref().and_then(|e| e.code_sha.as_deref()), self.client_code_sha.as_deref()) {
            (Some(server), Some(client)) => server != client,
            _ => false,
        }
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

/// Run `hermes gateway attach --json` (`--start` starts a gateway when none serves the profile).
/// Accepts what Electron accepts: `ready`, or `draining` with `restart_wait`, on a loopback
/// endpoint speaking runtime protocol 1 with the session authority.
pub async fn attach(hermes: &HermesCommand, start: bool) -> Result<Attach, String> {
    attach_within(hermes, start, ATTACH_TIMEOUT).await
}

/// [`attach`] with another deadline: a profile that has never run installs its Python
/// dependencies on its first start, which can take minutes on a cold package cache.
pub async fn attach_within(hermes: &HermesCommand, start: bool, timeout: Duration) -> Result<Attach, String> {
    let mut args = vec!["gateway", "attach", "--json"];
    if start {
        args.push("--start");
    }
    let run = hermes.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).output();
    let out = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| format!("attach did not answer within {} s", timeout.as_secs()))?
        .map_err(|e| format!("cannot run {}: {e}", hermes.program.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(line) = stdout.lines().rev().find(|l| l.trim_start().starts_with('{')) else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "attach printed no JSON (exit {:?}; an older Hermes lacks the command): {}",
            out.status.code(),
            stderr.lines().last().unwrap_or("")
        ));
    };
    // Never echo the line: it carries the ticket.
    let attach: Attach = serde_json::from_str(line)
        .map_err(|e| format!("attach JSON did not parse ({} bytes): {}", line.len(), e.classify_name()))?;
    let restart_wait = attach.state == "draining" && attach.reason_code.as_deref() == Some("restart_wait");
    if attach.state != "ready" && !restart_wait {
        return Err(format!(
            "gateway {} ({}): {}",
            attach.state,
            attach.reason_code.as_deref().unwrap_or("-"),
            attach.message.as_deref().or(attach.detail.as_deref()).unwrap_or("")
        ));
    }
    let endpoint = attach.endpoint.as_ref().ok_or("attach returned no endpoint")?;
    if !is_loopback(&endpoint.api_origin) {
        return Err(format!("attach returned a non-loopback endpoint {}", endpoint.api_origin));
    }
    if endpoint.runtime_protocol != Some(1) {
        return Err(format!("unsupported runtime_protocol {:?}", endpoint.runtime_protocol));
    }
    if !endpoint.capabilities.iter().any(|c| c == "session-authority-v1") {
        return Err("gateway lacks session-authority-v1".into());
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
