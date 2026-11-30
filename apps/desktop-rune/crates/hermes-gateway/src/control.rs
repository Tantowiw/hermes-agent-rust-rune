//! The gateway's local control socket, as a client (`website/docs/developer-guide/
//! gateway-internals.md` § Local control socket, public client contract): the request lines this
//! client sends and what it makes of each reply. Pinned by the shared vectors
//! `apps/shared/src/node/control-socket.vectors.json`, which every client replays.
//!
//! One connection carries one request line and one reply line. Two verbs are used:
//! - `resolve-profile {home}`: the discovery verdict for a profile home. An attachable verdict
//!   with an endpoint is [`Outcome::Endpoint`]; any other verdict is still `ok: true` and is
//!   [`Outcome::NotAttachable`]. A gateway older than the verb answers `unknown verb:
//!   'resolve-profile'`: [`Outcome::Legacy`] (use `hermes gateway attach --json`).
//! - `session-ticket` (public form) `{profile_id, instance_id, purpose: "interactive"}`, plus
//!   `restart_wait: "refuse"` for a machine poller: a [`Outcome::Grant`] only when the reply
//!   echoes the profile, the instance and runtime protocol 1, with a ticket of 1 to 256
//!   characters.
//!
//! Every `ok: false` reply is [`Outcome::Refused`] with the server's error text (part of the
//! contract: `PermissionError: stale runtime instance` means resolve again, and so on). A reply
//! that is not this request's (another id, another protocol, a malformed shape) is
//! [`Outcome::Invalid`].
//!
//! This is the portable half; the socket itself (and the rendezvous rules for finding it) is the
//! driver's.

use hermes_platform::Sensitive;
use serde_json::{Map, Value, json};

/// The envelope protocol.
pub const CONTROL_PROTOCOL: u64 = 1;
/// The longest request line (the server refuses more).
pub const REQUEST_MAX: usize = 64 * 1024;
/// The longest reply line a client reads.
pub const REPLY_MAX: usize = 512 * 1024;

/// One request this client sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlRequest {
    /// The verdict for the profile home `home` (an absolute, plain path: build it with
    /// [`ControlRequest::resolve_profile`]).
    ResolveProfile { home: String },
    /// A WebSocket ticket for `profile_id` on `instance_id`, exactly as `resolve-profile`
    /// returned them. `refuse_restart_wait`: a machine poller that must not join a restart's
    /// after-turn wait.
    SessionTicket { profile_id: String, instance_id: String, refuse_restart_wait: bool },
}

impl ControlRequest {
    /// `resolve-profile` for `home`, which must be a plain absolute path of at most 4096
    /// characters without NUL (the server refuses one with a `.` or `..` component, a repeated
    /// separator or a trailing separator, and so does this client, before sending).
    pub fn resolve_profile(home: &str) -> Result<ControlRequest, String> {
        let plain = home.len() > 1
            && home.chars().count() <= 4096
            && !home.contains('\0')
            && home.starts_with('/')
            && !home.ends_with('/')
            && home[1..].split('/').all(|part| !part.is_empty() && part != "." && part != "..");
        if plain {
            Ok(ControlRequest::ResolveProfile { home: home.to_owned() })
        } else {
            Err(format!("a profile home must be a plain absolute path, not {home:?}"))
        }
    }

    pub fn verb(&self) -> &'static str {
        match self {
            ControlRequest::ResolveProfile { .. } => "resolve-profile",
            ControlRequest::SessionTicket { .. } => "session-ticket",
        }
    }

    /// The request object (sent as one JSON line).
    pub fn to_value(&self, id: u64) -> Value {
        let params = match self {
            ControlRequest::ResolveProfile { home } => json!({"home": home}),
            ControlRequest::SessionTicket { profile_id, instance_id, refuse_restart_wait } => {
                let mut p = json!({"profile_id": profile_id, "instance_id": instance_id, "purpose": "interactive"});
                if *refuse_restart_wait {
                    p["restart_wait"] = json!("refuse");
                }
                p
            }
        };
        json!({"protocol": CONTROL_PROTOCOL, "id": id, "verb": self.verb(), "params": params})
    }

    /// The request line, `\n` included.
    pub fn to_line(&self, id: u64) -> String {
        format!("{}\n", self.to_value(id))
    }
}

/// What a resolved, attachable gateway offers.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedEndpoint {
    /// `attach --json`'s endpoint object, with `ws_url`, `ws_protocol` and
    /// `ticket_protocol_prefix`.
    pub endpoint: Map<String, Value>,
    pub profile_id: String,
    pub instance_id: String,
    pub ws_url: Option<String>,
    /// `self` (the profile's own socket) or `host` (the multiplexer answering for it).
    pub control: Option<String>,
    /// An update owns the install: starting a gateway goes through the CLI.
    pub update_fenced: bool,
    /// The commit installed on disk now (differs from `endpoint.code_sha` when the gateway
    /// outlived `hermes update`).
    pub install_code_sha: Option<String>,
}

/// What a reply means for this client.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// A ticket for the socket. It prints as `<redacted>`.
    Grant { ticket: Sensitive<String>, expires_in_seconds: Option<u64> },
    /// An attachable gateway serves the home.
    Endpoint(Box<ResolvedEndpoint>),
    /// No gateway to attach to now (`state`/`reason_code`: the discovery verdict; `message`: the
    /// lines `attach --json` prints).
    NotAttachable { state: String, reason_code: Option<String>, message: Option<String> },
    /// The gateway predates `resolve-profile`: use `hermes gateway attach --json`.
    Legacy,
    /// The server refused; the text is the contract's error.
    Refused(String),
    /// Not a reply to this request.
    Invalid(String),
}

impl Outcome {
    /// The vectors' name for this outcome (`grant`, `endpoint`, `not_attachable`, `legacy`,
    /// `refused:<error>`).
    pub fn label(&self) -> String {
        match self {
            Outcome::Grant { .. } => "grant".into(),
            Outcome::Endpoint(_) => "endpoint".into(),
            Outcome::NotAttachable { .. } => "not_attachable".into(),
            Outcome::Legacy => "legacy".into(),
            Outcome::Refused(error) => format!("refused:{error}"),
            Outcome::Invalid(why) => format!("invalid:{why}"),
        }
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_owned)
}

/// What `reply` (one parsed reply line) means for `request` sent with `id`.
pub fn classify(request: &ControlRequest, id: u64, reply: &Value) -> Outcome {
    let invalid = |why: &str| Outcome::Invalid(why.to_owned());
    if reply.get("protocol").and_then(Value::as_u64) != Some(CONTROL_PROTOCOL) {
        return invalid("not a protocol 1 reply");
    }
    if reply.get("id").and_then(Value::as_u64) != Some(id) {
        return invalid("a reply to another request");
    }
    match reply.get("ok").and_then(Value::as_bool) {
        Some(false) => {
            let error = text(reply.get("error")).unwrap_or_default();
            if matches!(request, ControlRequest::ResolveProfile { .. })
                && error.starts_with("unknown verb: 'resolve-profile'")
            {
                return Outcome::Legacy;
            }
            Outcome::Refused(error)
        }
        Some(true) => {
            let Some(result) = reply.get("result").and_then(Value::as_object) else {
                return invalid("a reply without a result");
            };
            match request {
                ControlRequest::SessionTicket { profile_id, instance_id, .. } => {
                    grant(result, profile_id, instance_id).unwrap_or_else(|| invalid("not this request's grant"))
                }
                ControlRequest::ResolveProfile { .. } => resolved(result),
            }
        }
        None => invalid("a reply without ok"),
    }
}

fn grant(result: &Map<String, Value>, profile_id: &str, instance_id: &str) -> Option<Outcome> {
    let ticket = result.get("ticket")?.as_str()?;
    let echoes = result.get("profile_id").and_then(Value::as_str) == Some(profile_id)
        && result.get("instance_id").and_then(Value::as_str) == Some(instance_id)
        && result.get("runtime_protocol").and_then(Value::as_u64) == Some(1);
    (echoes && !ticket.is_empty() && ticket.chars().count() <= 256).then(|| Outcome::Grant {
        ticket: Sensitive(ticket.to_owned()),
        expires_in_seconds: result.get("expires_in_seconds").and_then(Value::as_u64),
    })
}

fn resolved(result: &Map<String, Value>) -> Outcome {
    if result.get("resolve_protocol").and_then(Value::as_u64) != Some(1) {
        return Outcome::Invalid("an unknown resolve protocol".into());
    }
    let state = text(result.get("state")).unwrap_or_default();
    let attachable = result.get("attachable").and_then(Value::as_bool) == Some(true);
    let endpoint = result.get("endpoint").and_then(Value::as_object);
    match (attachable, endpoint) {
        (true, Some(endpoint)) => {
            let (Some(profile_id), Some(instance_id)) =
                (text(endpoint.get("profile_id")), text(endpoint.get("instance_id")))
            else {
                return Outcome::Invalid("an endpoint without its profile or instance".into());
            };
            Outcome::Endpoint(Box::new(ResolvedEndpoint {
                profile_id,
                instance_id,
                ws_url: text(endpoint.get("ws_url")),
                endpoint: endpoint.clone(),
                control: text(result.get("control")),
                update_fenced: result.get("update_fenced").and_then(Value::as_bool) == Some(true),
                install_code_sha: text(result.get("install_code_sha")),
            }))
        }
        _ => Outcome::NotAttachable {
            state,
            reason_code: text(result.get("reason_code")),
            message: text(result.get("message")),
        },
    }
}

#[cfg(test)]
mod tests;
