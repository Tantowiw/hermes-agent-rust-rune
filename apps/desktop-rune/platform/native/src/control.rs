//! The gateway's local control socket on POSIX: finding it (the rendezvous rules of
//! `hermes_cli/gateway_runtime_discovery.py::connect_private`) and one request line in, one reply
//! line out (`gateway-internals.md` § Local control socket; what the lines mean is
//! `hermes_gateway::control`).
//!
//! Every home is first spelled as the gateway reserves it ([`reserved_home`], Python's
//! `Path.resolve`: symlinks followed, every ordinary component in the spelling given, which on a
//! case-insensitive volume is not `realpath(3)`'s stored case). Rendezvous for one candidate:
//! - the home must be a directory this user owns that no other user can write (a group-writable
//!   home is [`ControlError::NeedsCli`]: the CLI's private-group check, `home_mode_unsafe`,
//!   decides those);
//! - `<home>/gateway.sock`, when any node is there, must be a socket this user owns with no group
//!   or other access;
//! - otherwise `<home>/gateway.sock.path` (opened without following a link and without waiting on
//!   a FIFO: a regular file this user owns, no group or other access, at most 4096 bytes) names an
//!   absolute `…/hermes-gw-<16 hex of sha256(home)>/control.sock`, whose directory and socket are
//!   private to this user;
//! - after connecting, the listening process must run as this user (`peer_cred`): `connect`
//!   follows a symlink swapped in after the checks.
//!
//! Candidates are the profile home, then, for `<root>/profiles/<name>`, the root, whose
//! multiplexer answers for the profiles it serves. A candidate with no socket, or whose socket
//! refuses the connection (a crashed gateway's leftover), passes to the next; any failed check
//! stops (a refusal, never a fallback).
//!
//! Windows (a named pipe whose server SID must be verified) and POSIX systems without `rustix`'s
//! credentials here are not served by this module.

use hermes_gateway::control::{ControlRequest, Outcome, REPLY_MAX, REQUEST_MAX, classify};
use hermes_platform::Sensitive;
use rustix::fs::OFlags;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one request may take, connecting included.
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// What an owner older than `restart_wait` answers to it (`gateway_client._UNKNOWN_TICKET_PARAMS`).
const UNKNOWN_TICKET_PARAMS: &str = "PermissionError: invalid bootstrap parameters";

/// Why the control socket gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlError {
    /// No gateway answers for this home (no socket, or only a leftover): start one with the CLI.
    NoGateway,
    /// A rendezvous check failed: stop, do not try another candidate.
    Refused(String),
    /// The home's group may write it: only `hermes gateway attach` (the CLI's group-privacy
    /// check) can tell whether that group is private, so ask it instead.
    NeedsCli(String),
    /// The connection or the exchange failed.
    Io(String),
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlError::NoGateway => f.write_str("no gateway answers on the control socket"),
            ControlError::Refused(why) => write!(f, "control socket refused: {why}"),
            ControlError::NeedsCli(why) => write!(f, "control socket needs `hermes gateway attach`: {why}"),
            ControlError::Io(why) => write!(f, "control socket: {why}"),
        }
    }
}

fn refuse(why: String) -> ControlError {
    ControlError::Refused(why)
}

fn me() -> u32 {
    rustix::process::getuid().as_raw()
}

/// `home` as the gateway reserves it (`Path.resolve()`, `local-gateway.ts::posixRealpath`): every
/// symlink followed, every other component kept in the spelling given. A component that does not
/// exist ends the walk; the rest is kept as given (`resolve(strict=False)`).
pub fn reserved_home(home: &Path) -> std::io::Result<PathBuf> {
    let mut rest: Vec<std::ffi::OsString> =
        home.components().rev().map(|c| c.as_os_str().to_os_string()).filter(|c| c != "/").collect();
    let mut resolved = if home.is_absolute() { PathBuf::from("/") } else { std::env::current_dir()? };
    let mut links = 0;
    while let Some(name) = rest.pop() {
        if name == "." {
            continue;
        }
        if name == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&name);
        match std::fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                links += 1;
                if links > 40 {
                    return Err(std::io::Error::other(format!(
                        "too many levels of symbolic links: {}",
                        home.display()
                    )));
                }
                let target = std::fs::read_link(&next)?;
                if target.is_absolute() {
                    resolved = PathBuf::from("/");
                }
                rest.extend(target.components().rev().map(|c| c.as_os_str().to_os_string()).filter(|c| c != "/"));
            }
            Ok(_) => resolved = next,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                resolved = next;
                while let Some(name) = rest.pop() {
                    match name.to_str() {
                        Some(".") => {}
                        Some("..") => {
                            resolved.pop();
                        }
                        _ => resolved.push(name),
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(resolved)
}

/// The candidate homes for `home`: the reserved home, then its root when it is a named profile.
pub fn candidates(home: &Path) -> Vec<PathBuf> {
    let home = reserved_home(home).unwrap_or_else(|_| home.to_path_buf());
    let mut out = vec![home.clone()];
    if let (Some(name), Some(profiles)) = (home.file_name(), home.parent())
        && profiles.file_name().is_some_and(|n| n == "profiles")
        && !name.to_string_lossy().starts_with('.')
        && let Some(root) = profiles.parent()
    {
        out.push(root.to_path_buf());
    }
    out
}

/// A node that must be this user's alone (`_private_node` without `home`).
fn private(path: &Path, meta: &std::fs::Metadata, socket: bool) -> Result<(), ControlError> {
    let kind = if socket { meta.file_type().is_socket() } else { meta.is_dir() };
    if !kind || meta.uid() != me() || meta.mode() & 0o077 != 0 {
        let what = if socket { "socket" } else { "directory" };
        return Err(refuse(format!("{} is not a private {what} of this user", path.display())));
    }
    Ok(())
}

/// The 16 hex digits naming a home's fallback directory (`control_socket._home_hash`).
fn home_hash(home: &Path) -> String {
    Sha256::digest(home.to_string_lossy().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The socket for one (canonical) candidate home, `None` when it has none.
pub fn socket_for(home: &Path) -> Result<Option<PathBuf>, ControlError> {
    let Ok(meta) = std::fs::symlink_metadata(home) else { return Ok(None) };
    if !meta.is_dir() || meta.uid() != me() {
        return Err(refuse(format!("{} is not a directory this user owns", home.display())));
    }
    if meta.mode() & 0o002 != 0 {
        return Err(refuse(format!("{} is writable by other users", home.display())));
    }
    if meta.mode() & 0o020 != 0 {
        return Err(ControlError::NeedsCli(format!("{} is writable by its group", home.display())));
    }
    let direct = home.join("gateway.sock");
    if let Ok(meta) = std::fs::symlink_metadata(&direct) {
        private(&direct, &meta, true)?;
        return Ok(Some(direct));
    }
    let pointer = home.join("gateway.sock.path");
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let mut file = match std::fs::OpenOptions::new().read(true).custom_flags(flags).open(&pointer) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(refuse(format!("{}: {e}", pointer.display()))),
    };
    let meta = file.metadata().map_err(|e| ControlError::Io(e.to_string()))?;
    if !meta.is_file() || meta.uid() != me() || meta.mode() & 0o077 != 0 {
        return Err(refuse(format!("{} is not a private pointer of this user", pointer.display())));
    }
    let mut data = Vec::new();
    (&mut file).take(4097).read_to_end(&mut data).map_err(|e| ControlError::Io(e.to_string()))?;
    let invalid = || refuse(format!("{} does not name this home's socket", pointer.display()));
    let text = String::from_utf8(data).map_err(|_| invalid())?;
    if text.len() > 4096 {
        return Err(invalid());
    }
    let target = PathBuf::from(text.trim());
    let dir = target.parent().filter(|_| target.is_absolute()).ok_or_else(invalid)?;
    if target.file_name().is_none_or(|n| n != "control.sock")
        || dir.file_name().is_none_or(|n| n.to_string_lossy() != format!("hermes-gw-{}", home_hash(home)))
    {
        return Err(invalid());
    }
    let Ok(dir_meta) = std::fs::symlink_metadata(dir) else { return Ok(None) };
    private(dir, &dir_meta, false)?;
    let Ok(meta) = std::fs::symlink_metadata(&target) else { return Ok(None) };
    private(&target, &meta, true)?;
    Ok(Some(target))
}

/// Send one raw request line (`\n` added when missing) to `socket` and read the one reply line
/// (which may carry a ticket, so it prints as `<redacted>`).
pub async fn exchange(socket: &Path, line: &str) -> Result<Sensitive<String>, ControlError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut text = line.to_owned();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    if text.len() > REQUEST_MAX {
        return Err(ControlError::Io("request line too long".into()));
    }
    let run = async {
        let mut stream = match tokio::net::UnixStream::connect(socket).await {
            Ok(s) => s,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound) => {
                return Err(ControlError::NoGateway);
            }
            Err(e) => return Err(ControlError::Io(e.to_string())),
        };
        let peer = stream.peer_cred().map_err(|e| ControlError::Io(e.to_string()))?;
        if peer.uid() != me() {
            return Err(refuse(format!("{} is served by another user", socket.display())));
        }
        stream.write_all(text.as_bytes()).await.map_err(|e| ControlError::Io(e.to_string()))?;
        let mut reader = BufReader::new(stream).take(REPLY_MAX as u64 + 1);
        let mut reply = String::new();
        reader.read_line(&mut reply).await.map_err(|e| ControlError::Io(e.to_string()))?;
        if reply.len() > REPLY_MAX || !reply.ends_with('\n') {
            return Err(ControlError::Io("no complete reply line".into()));
        }
        Ok(Sensitive(reply))
    };
    tokio::time::timeout(CONTROL_TIMEOUT, run).await.map_err(|_| ControlError::Io("no reply in time".into()))?
}

/// Send `request` with `id` to `socket`; what the reply means.
pub async fn query(socket: &Path, request: &ControlRequest, id: u64) -> Result<Outcome, ControlError> {
    let reply = exchange(socket, &request.to_line(id)).await?;
    let value: Value = serde_json::from_str(&reply.0).map_err(|_| ControlError::Io("the reply is not JSON".into()))?;
    Ok(classify(request, id, &value))
}

/// `resolve-profile` for `home` on the first candidate that answers (a `profile_mismatch` from
/// the profile's own socket passes to its root). Returns the socket that answered, the one that
/// mints this profile's tickets (a multiplexer mints for the profiles it serves), and the verdict.
pub async fn resolve(home: &Path) -> Result<(PathBuf, Outcome), ControlError> {
    let candidates = candidates(home);
    let request = ControlRequest::resolve_profile(&candidates[0].to_string_lossy()).map_err(ControlError::Refused)?;
    let last = candidates.len() - 1;
    for (i, candidate) in candidates.iter().enumerate() {
        // Plain metadata reads, but on a slow or network volume: off the runtime's thread.
        let path = candidate.clone();
        let found = tokio::task::spawn_blocking(move || socket_for(&path))
            .await
            .map_err(|e| ControlError::Io(e.to_string()))?;
        let Some(socket) = found? else { continue };
        match query(&socket, &request, 1).await {
            Err(ControlError::NoGateway) => continue,
            Ok(Outcome::NotAttachable { reason_code: Some(code), .. }) if code == "profile_mismatch" && i < last => {}
            other => return other.map(|outcome| (socket, outcome)),
        }
    }
    Err(ControlError::NoGateway)
}

/// `session-ticket` on `socket` for the endpoint `resolve` returned. With `refuse_restart_wait`,
/// an owner older than that parameter is asked again without it (as the CLI does): refusing it
/// outright would strand a poller until that owner restarts.
pub async fn ticket(
    socket: &Path,
    profile_id: &str,
    instance_id: &str,
    refuse_restart_wait: bool,
) -> Result<Outcome, ControlError> {
    let request = |refuse_restart_wait| ControlRequest::SessionTicket {
        profile_id: profile_id.to_owned(),
        instance_id: instance_id.to_owned(),
        refuse_restart_wait,
    };
    match query(socket, &request(refuse_restart_wait), 1).await? {
        Outcome::Refused(error) if refuse_restart_wait && error == UNKNOWN_TICKET_PARAMS => {
            query(socket, &request(false), 1).await
        }
        outcome => Ok(outcome),
    }
}
