//! `hermes gateway tickets --serve --json`: one long-lived process, one ticket per request line.
//!
//! Every wait is bounded. A reply that does not come in time, or comes out of order, poisons the
//! channel: later requests fail at once with `ticket_unavailable`, and the owner opens a new one
//! (the contract says the same for a `ticket_unavailable` reply: close, attach again, reopen).

use crate::attach::{Endpoint, HermesCommand};
use hermes_platform::{Sensitive, TicketFailure, TicketPurpose};
use serde::Deserialize;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

/// The exit status `ssh` itself uses for its own failures (a Hermes command never does).
pub(crate) const SSH_FAILED: i32 = 255;

/// How long the hello line may take (the command discovers the gateway first).
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one ticket may take.
pub const MINT_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a ticket was not minted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketError {
    /// The contract's codes (`invalid_request`, `unsupported_purpose`, `unknown_profile`,
    /// `profile_not_served`, `ticket_unavailable`, or a discovery state such as `absent`), plus
    /// `io` when the channel itself failed and `timeout` when it did not answer.
    pub code: String,
    pub message: String,
}

impl TicketError {
    /// What the core should make of it.
    pub fn failure(&self) -> TicketFailure {
        match self.code.as_str() {
            "invalid_request" | "unsupported_purpose" | "unknown_profile" => TicketFailure::Refused,
            "profile_not_served" => TicketFailure::ProfileNotServed,
            _ => TicketFailure::Unavailable,
        }
    }
}

impl std::fmt::Display for TicketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

fn err(code: &str, message: impl Into<String>) -> TicketError {
    TicketError { code: code.into(), message: message.into() }
}

/// What `tickets --probe --json` says the host supports.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Probe {
    pub protocol: i64,
    #[serde(default)]
    pub purposes: Vec<String>,
    #[serde(default)]
    pub windows_service_session: bool,
}

#[derive(Deserialize)]
struct Hello {
    #[serde(rename = "type")]
    kind: String,
    endpoint: Option<Endpoint>,
    error: Option<Value>,
}

/// A running `tickets --serve` channel.
pub struct TicketServer {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    poisoned: bool,
    /// What the host mints, when probed (`None`: everything this client asks for).
    purposes: Option<Vec<String>>,
    /// The ticket `attach` returned, for a host that does not mint `interactive` (client rule 4).
    attach_ticket: Option<Sensitive<String>>,
    /// The endpoint from the hello line; compare its `instance_id` with `attach`'s.
    pub endpoint: Endpoint,
}

impl TicketServer {
    /// `hermes gateway tickets --probe --json`: whether the host has the command and which
    /// purposes it mints. A host whose Hermes predates it exits non-zero with no JSON: the
    /// caller falls back to its previous path (client rule 1 in `gateway-ssh-clients.md`).
    pub async fn probe(hermes: &HermesCommand) -> Result<Probe, TicketError> {
        let run = hermes
            .command(["gateway", "tickets", "--probe", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        let out = tokio::time::timeout(HELLO_TIMEOUT, run)
            .await
            .map_err(|_| err("timeout", "tickets --probe did not answer"))?
            .map_err(|e| err("io", format!("cannot run tickets --probe: {e}")))?;
        if out.status.code() == Some(SSH_FAILED) {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(err("io", format!("the SSH channel failed: {}", stderr.lines().last().unwrap_or(""))));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let Some(line) = stdout.lines().find(|l| l.trim_start().starts_with('{')) else {
            // argparse refuses an unknown subcommand with exit 2: that is a Hermes too old for
            // `tickets`. Any other silent failure (not executable, a crash) says nothing of its age.
            let code = if out.status.code() == Some(2) { "unsupported" } else { "io" };
            return Err(err(
                code,
                format!(
                    "no tickets command (exit {:?}): {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")
                ),
            ));
        };
        serde_json::from_str(line).map_err(|e| err("io", format!("probe reply: {e}")))
    }

    /// Start the channel and read its hello. Fails when no gateway is ready (run `attach --start`
    /// first); the error carries the discovery state.
    pub async fn start(hermes: &HermesCommand) -> Result<TicketServer, TicketError> {
        let mut child = hermes
            .command(["gateway", "tickets", "--serve", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| err("io", format!("cannot run tickets --serve: {e}")))?;
        let stdin = child.stdin.take().ok_or_else(|| err("io", "no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| err("io", "no stdout"))?;
        let mut stderr = child.stderr.take();
        let mut lines = BufReader::new(stdout).lines();
        let first = match tokio::time::timeout(HELLO_TIMEOUT, lines.next_line()).await {
            Err(_) => return Err(err("timeout", "tickets --serve sent no hello")),
            Ok(Err(e)) => return Err(err("io", e.to_string())),
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                let mut text = String::new();
                if let Some(s) = stderr.as_mut() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_string(&mut text)).await;
                }
                let status = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(Result::ok);
                let code = status.and_then(|s| s.code());
                if code == Some(SSH_FAILED) {
                    return Err(err("io", format!("the SSH channel failed: {}", text.lines().last().unwrap_or(""))));
                }
                return Err(err(
                    "unsupported",
                    format!(
                        "tickets --serve exited before its hello (exit {:?}; an older Hermes lacks it): {}",
                        code,
                        text.lines().last().unwrap_or("")
                    ),
                ));
            }
        };
        // Stderr is diagnostics only; drop it so a chatty process cannot block on a full pipe.
        drop(stderr);
        let hello: Hello = serde_json::from_str(&first).map_err(|e| err("io", format!("hello: {e}")))?;
        match (hello.kind.as_str(), hello.endpoint) {
            ("hello", Some(endpoint)) => Ok(TicketServer {
                child,
                stdin,
                lines,
                next_id: 1,
                poisoned: false,
                purposes: None,
                attach_ticket: None,
                endpoint,
            }),
            _ => {
                let e = hello.error.unwrap_or(Value::Null);
                Err(err(
                    e.get("code").and_then(Value::as_str).unwrap_or("absent"),
                    e.get("message").and_then(Value::as_str).unwrap_or("no gateway"),
                ))
            }
        }
    }

    /// Follow what `tickets --probe` said the host mints: on a host without `interactive` the
    /// socket's ticket is the one `attach` returned (single use: the next one takes a new
    /// discovery), and on a host without `native-profile-registry` no `profile` is sent (it would
    /// be ignored there; the ticket is for the profile the command runs in).
    pub fn restrict(&mut self, probe: &Probe, attach_ticket: Option<Sensitive<String>>) {
        self.purposes = Some(probe.purposes.clone());
        self.attach_ticket = attach_ticket;
    }

    fn mints(&self, purpose: &str) -> bool {
        self.purposes.as_ref().is_none_or(|p| p.iter().any(|x| x == purpose))
    }

    /// Whether the channel is still usable.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Mint one ticket. `interactive` is always host scope: a `profile` is refused locally, as the
    /// server would refuse it.
    pub async fn mint(
        &mut self,
        purpose: TicketPurpose,
        profile: Option<&str>,
    ) -> Result<Sensitive<String>, TicketError> {
        if purpose == TicketPurpose::Interactive && profile.is_some() {
            return Err(err("invalid_request", "an interactive ticket is host scope and takes no profile"));
        }
        if self.poisoned {
            return Err(err("ticket_unavailable", "the ticket channel failed earlier; open a new one"));
        }
        if purpose == TicketPurpose::Interactive && !self.mints("interactive") {
            return self.attach_ticket.take().ok_or_else(|| {
                err("ticket_unavailable", "this host's socket ticket comes from attach: discover again")
            });
        }
        let profile = profile.filter(|_| self.mints("native-profile-registry"));
        let result = tokio::time::timeout(MINT_TIMEOUT, self.exchange(purpose, profile)).await;
        let result = result.unwrap_or_else(|_| Err(err("timeout", "no reply from tickets --serve")));
        if matches!(&result, Err(e) if matches!(e.code.as_str(), "io" | "timeout" | "ticket_unavailable")) {
            self.poisoned = true;
        }
        result
    }

    async fn exchange(
        &mut self,
        purpose: TicketPurpose,
        profile: Option<&str>,
    ) -> Result<Sensitive<String>, TicketError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({"id": id, "purpose": purpose.as_str()});
        if let Some(p) = profile {
            req["profile"] = json!(p);
        }
        let mut line = req.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.map_err(|e| err("io", e.to_string()))?;
        self.stdin.flush().await.map_err(|e| err("io", e.to_string()))?;
        let reply = self
            .lines
            .next_line()
            .await
            .map_err(|e| err("io", e.to_string()))?
            .ok_or_else(|| err("io", "tickets --serve closed"))?;
        let reply: Value = serde_json::from_str(&reply).map_err(|e| err("io", format!("reply: {e}")))?;
        if reply.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(err("io", "reply out of order"));
        }
        if reply.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(ticket) = reply.get("ticket").and_then(Value::as_str)
        {
            return Ok(Sensitive(ticket.to_owned()));
        }
        let e = reply.get("error").cloned().unwrap_or(Value::Null);
        Err(err(
            e.get("code").and_then(Value::as_str).unwrap_or("unknown"),
            e.get("message").and_then(Value::as_str).unwrap_or(""),
        ))
    }

    /// Close stdin so the command exits 0; kill it if it does not within a few seconds.
    pub async fn shutdown(mut self) {
        let _ = self.stdin.shutdown().await;
        drop(self.stdin);
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}
