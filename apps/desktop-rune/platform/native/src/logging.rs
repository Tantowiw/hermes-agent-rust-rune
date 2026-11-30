//! `desktop.log`: the desktop client's log, beside the Hermes logs (Electron `main.ts`
//! `DESKTOP_LOG_PATH`, `log-rotation.ts`, `desktop-log-line.ts`, `crash-forensics.ts`).
//!
//! - **Where**: `<Hermes root>/logs/desktop.log`, the file Electron writes and `hermes logs
//!   desktop` / `hermes debug share` read. Lines are tagged `[rune]` (Electron's are `[hermes]`).
//! - **Line**: `YYYY-MM-DD HH:MM:SS,mmm [rune] LEVEL target: message`, local time in the shape
//!   of Python's `asctime` and Python's level names (`WARNING`; `trace` reads `DEBUG`), so `hermes
//!   logs --since` / `--level` read it like every other file in `logs/`. One event is one line:
//!   embedded line breaks are escaped, so no event can forge another line.
//! - **Rotation** (`planLogRotation`): at [`LOG_MAX_BYTES`] the live file cascades to `.1`, `.2`,
//!   `.3` (the oldest dropped); a file past [`LOG_DISCARD_BYTES`] (a boot loop's transcript) is
//!   deleted with every backup. Electron rotates the same file: on Unix the file is reopened when
//!   the path stops naming the one held; on Windows (no cheap identity check) it is opened per
//!   line, as Electron appends.
//! - **Secrets**: tickets, tokens and secret headers live in `Sensitive` values that print as
//!   `<redacted>`. As a last line, every line written goes through [`redact`] (Electron's
//!   `redactSecrets` and more, Debug-escaped JSON included).
//! - **Never traced**: tungstenite logs the raw WebSocket upgrade request (ticket subprotocol,
//!   `?token=` / `?ticket=`, secret headers) at `trace` (target `tungstenite::handshake::client`).
//!   The file never takes a `trace` event from any `tungstenite` target, whatever the level, and
//!   `log` records are bridged in at most at `debug`.
//! - **Panics**: [`install_panic_hook`] writes the panic (thread, location, message, backtrace)
//!   straight to the file and syncs it, then lets the default hook run. It does not end the
//!   process: a panic a `catch_unwind` or a task boundary recovers from (the KV worker, the store
//!   lock's guard, Rune's GPU device-loss recovery) stays recoverable, and one that is not ends
//!   the process the normal way (unwinding out of `main` exits with status 101) after it was
//!   recorded.
//!
//! The portable core only uses the `tracing` macros; this module is the subscriber.

use regex::{Captures, Regex};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};
use tracing::level_filters::LevelFilter;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{Targets, filter_fn};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;

/// Rotate at this size (`LOG_MAX_BYTES`).
pub const LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// Backups kept (`LOG_BACKUP_COUNT`).
pub const LOG_BACKUP_COUNT: u32 = 3;
/// A live file past this is deleted with its backups (`LOG_DISCARD_BYTES`).
pub const LOG_DISCARD_BYTES: u64 = LOG_MAX_BYTES * 4;
/// The tag after the stamp.
const TAG: &str = "[rune]";

/// `<root>/logs/desktop.log`.
pub fn desktop_log_path(hermes_root: &Path) -> PathBuf {
    hermes_root.join("logs").join("desktop.log")
}

/// One step of bounding the live log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RotationOp {
    Remove(PathBuf),
    Rename(PathBuf, PathBuf),
}

fn backup(base: &Path, n: u32) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// `planLogRotation`: the ordered steps to bound the live log at `base` of `size` bytes.
pub fn plan_rotation(size: u64, base: &Path) -> Vec<RotationOp> {
    if size < LOG_MAX_BYTES {
        return Vec::new();
    }
    if size > LOG_DISCARD_BYTES {
        let mut ops = vec![RotationOp::Remove(base.to_path_buf())];
        ops.extend((1..=LOG_BACKUP_COUNT).map(|n| RotationOp::Remove(backup(base, n))));
        return ops;
    }
    let mut ops = vec![RotationOp::Remove(backup(base, LOG_BACKUP_COUNT))];
    for n in (1..LOG_BACKUP_COUNT).rev() {
        ops.push(RotationOp::Rename(backup(base, n), backup(base, n + 1)));
    }
    ops.push(RotationOp::Rename(base.to_path_buf(), backup(base, 1)));
    ops
}

/// Credential names whose values are redacted, in queries and forms (`name=value`) and JSON.
const SECRET_KEYS: &str = "token|ticket|access_?token|refresh_?token|id_?token|session_?token|code_verifier|\
client_?secret|api_?key|password|secret|accessToken|refreshToken|sessionToken|clientSecret|apiKey";

/// The credential shapes a line may carry, and how each is replaced.
fn patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let rules: Vec<(String, &str)> = vec![
            (r"(HERMES_[A-Z_]*TOKEN=)\S+".into(), "${1}<redacted>"),
            // Header values: auth schemes of any kind, cookies, session tokens, tickets, access
            // proxy secrets, API keys (`Name: value`, `"Name": "value"`, `("Name", "value")`).
            (
                r#"(?i)((?:authorization|proxy-authorization|x-hermes-session-token|x-hermes-gateway-ticket|cf-access-client-secret|x-api-key)\\?["']?\s*[:=,]\s*\\?["']?)[^\r\n"'\\,;)\]}]+"#
                    .into(),
                "${1}<redacted>",
            ),
            // Cookies: every value up to the end of the header.
            (r#"(?i)((?:^|[\s"'])(?:cookie|set-cookie)\\?["']?\s*:\s*)[^\r\n"'\\]+"#.into(), "${1}<redacted>"),
            // A bearer outside a header (long enough to be a credential, not prose).
            (r"(?i)(\bBearer\s+)[A-Za-z0-9._~+/=-]{16,}".into(), "${1}<redacted>"),
            (r"(hermes-gateway-ticket\.)[^\s,\x22'\\]+".into(), "${1}<redacted>"),
            // Query, fragment and form parameters (also the first one of a form body).
            (format!(r#"(?i)((?:^|[\s?&#;])(?:{SECRET_KEYS})=)[^\s&"'#\\]+"#), "${1}<redacted>"),
            // An OAuth redirect's code and state (only as URL parameters: `code=` is common prose).
            (r#"(?i)([?&#](?:code|state)=)[^\s&"'#\\]+"#.into(), "${1}<redacted>"),
            // JSON fields, raw or Debug-escaped (`\"access_token\":\"...\"`).
            (format!(r#"(?i)(\\?"(?:{SECRET_KEYS})\\?"\s*:\s*\\?")[^"\\]*"#), "${1}<redacted>"),
            // `serde_json::Value`'s Debug: `"accessToken": String("...")`.
            (format!(r#"(?i)("(?:{SECRET_KEYS})"\s*:\s*String\(")[^"\\]*"#), "${1}<redacted>"),
            // URL userinfo.
            (r"(?i)(\b[a-z][a-z0-9+.-]*://)[^/\s:@]+:[^/\s@]+@".into(), "${1}<redacted>@"),
            // Provider keys.
            (r"\b(sk|rk|pk)-[A-Za-z0-9_-]{16,}".into(), "${1}-<redacted>"),
        ];
        rules.into_iter().map(|(re, with)| (Regex::new(&re).expect("valid pattern"), with)).collect()
    })
}

/// A password typed into an SSH host field: `user@host:SECRET` where the segment after the colon
/// is not a port (Electron's `(?!\d+\b)`).
fn ssh_password() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\b[^\s@:/]+@[^\s:/@]+):([^\s]+)").expect("valid pattern"))
}

/// `text` with every credential shape this module knows replaced by `<redacted>`.
pub fn redact(text: &str) -> String {
    let mut out = text.to_owned();
    for (re, with) in patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *with).into_owned();
        }
    }
    if ssh_password().is_match(&out) {
        out = ssh_password()
            .replace_all(&out, |c: &Captures<'_>| {
                let rest = &c[2];
                let port = rest.split(|ch: char| !ch.is_ascii_digit()).next().unwrap_or("");
                // `host:22` or `host:22/path` is a port; anything else may be a password.
                if !port.is_empty()
                    && rest[port.len()..].chars().next().is_none_or(|ch| ch == '/' || !ch.is_alphanumeric())
                {
                    c[0].to_owned()
                } else {
                    format!("{}:<redacted>", &c[1])
                }
            })
            .into_owned();
    }
    out
}

/// `2026-09-28 13:18:46,062` in local time (`formatLogStamp`).
fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f").to_string()
}

/// Python's level names, which `hermes logs --level` reads.
fn level_name(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARNING",
        Level::INFO => "INFO",
        Level::DEBUG | Level::TRACE => "DEBUG",
    }
}

/// The live log file: appended, bounded, following a rotation by another writer.
struct LogFile {
    path: PathBuf,
    file: Option<File>,
}

impl LogFile {
    fn open(path: &Path) -> io::Result<File> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)
    }

    /// Whether the path still names the file held (another writer may have rotated it).
    #[cfg(unix)]
    fn current(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Some(file) = &self.file else { return false };
        match (file.metadata(), fs::metadata(&self.path)) {
            (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
            _ => false,
        }
    }

    /// Windows has no cheap identity check: the file is opened per line (Electron appends by
    /// path too), so another writer's rotation is always followed.
    #[cfg(not(unix))]
    fn current(&self) -> bool {
        false
    }

    fn rotate_if_needed(&mut self) {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let ops = plan_rotation(size, &self.path);
        if ops.is_empty() {
            return;
        }
        // Windows cannot rename a file this process holds open.
        self.file = None;
        for op in ops {
            let _ = match op {
                RotationOp::Remove(p) => fs::remove_file(p),
                RotationOp::Rename(from, to) => fs::rename(from, to),
            };
        }
    }

    /// Append `text` (whole, already redacted lines). Logging never fails its caller.
    fn append(&mut self, text: &str, sync: bool) -> io::Result<()> {
        self.rotate_if_needed();
        if !self.current() {
            self.file = Some(LogFile::open(&self.path)?);
        }
        let file = self.file.as_mut().ok_or_else(|| io::Error::other("no log file"))?;
        file.write_all(text.as_bytes())?;
        if sync {
            file.sync_data()?;
        }
        if cfg!(not(unix)) {
            self.file = None;
        }
        Ok(())
    }
}

/// A handle on the log: lines written through it are redacted.
#[derive(Clone)]
pub struct LogSink(Arc<Mutex<LogFile>>);

impl LogSink {
    /// The sink for `path` (the file opens on the first line).
    pub fn new(path: impl Into<PathBuf>) -> LogSink {
        LogSink(Arc::new(Mutex::new(LogFile { path: path.into(), file: None })))
    }

    fn write(&self, text: &str) {
        // Redacted before the lock: nothing that can panic runs while it is held.
        let text = redact(text);
        let mut file = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = file.append(&text, false);
    }

    /// Write `message` as stamped lines now, and make them durable (where the process may end
    /// right after: a panic). A panic while this thread holds the log falls back to stderr.
    pub fn write_line_now(&self, level: &str, message: &str) -> io::Result<()> {
        let mut text = String::new();
        let stamp = stamp();
        for line in message.lines() {
            text.push_str(&format!("{stamp} {TAG} {level} {line}\n"));
        }
        let text = redact(&text);
        let mut file = match self.0.try_lock() {
            Ok(file) => file,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // Possibly held by this very thread (a panic while writing a line): never wait.
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "the log is busy"));
            }
        };
        file.append(&text, true)
    }

    /// Open the file now: whether the log can be written at all.
    fn check(&self) -> io::Result<()> {
        let mut file = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        file.append("", true)
    }
}

/// The `fmt` layer's writer: collects one event, writes it whole, on one line, redacted.
pub struct EventWriter {
    sink: LogSink,
    buffer: Vec<u8>,
}

impl Write for EventWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buffer);
        let body = text.strip_suffix('\n').unwrap_or(&text);
        // One event, one line: a break inside it must not read as a line of its own.
        let line = body.replace('\r', "\\r").replace('\n', "\\n");
        self.sink.write(&format!("{line}\n"));
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> EventWriter {
        EventWriter { sink: self.clone(), buffer: Vec::new() }
    }
}

/// `STAMP [rune] LEVEL target: fields`. A record bridged from `log` keeps its own target.
struct LineFormat;

impl<S, N> FormatEvent<S, N> for LineFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        use tracing_log::NormalizeEvent;
        let normalized = event.normalized_metadata();
        let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());
        write!(writer, "{} {TAG} {} {}: ", stamp(), level_name(meta.level()), meta.target())?;
        ctx.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

/// Whether an event may reach the file: never a `trace` from tungstenite (its handshake trace
/// carries the upgrade request's credentials), whatever the configured level.
fn allowed(meta: &tracing::Metadata<'_>) -> bool {
    !(*meta.level() == Level::TRACE && meta.target().starts_with("tungstenite"))
}

/// The subscriber writing to `sink` at `level` for Hermes' own crates (`warn` for everyone
/// else's), for [`tracing::subscriber::set_global_default`] or a scoped default.
pub fn subscriber(sink: LogSink, level: LevelFilter) -> impl tracing::Subscriber + Send + Sync {
    let targets = Targets::new()
        .with_default(LevelFilter::WARN.min(level))
        .with_target("hermes", level)
        .with_target("spike_gate", level);
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(sink)
        .with_ansi(false)
        .event_format(LineFormat)
        .with_filter(targets)
        .with_filter(filter_fn(allowed).with_max_level_hint(level));
    tracing_subscriber::registry().with(layer)
}

/// The `log` crate's level for `level`, at most `debug` (no `trace` record is ever bridged).
fn log_level(level: LevelFilter) -> log::LevelFilter {
    match level.min(LevelFilter::DEBUG).into_level() {
        None => log::LevelFilter::Off,
        Some(Level::ERROR) => log::LevelFilter::Error,
        Some(Level::WARN) => log::LevelFilter::Warn,
        Some(Level::INFO) => log::LevelFilter::Info,
        Some(_) => log::LevelFilter::Debug,
    }
}

/// Log to `path` from now on: the panic hook first, then the global subscriber with `log`
/// records bridged in. Call once, early in `main`. Fails when the file cannot be written (the
/// panic hook stays: it falls back to stderr) or a logger is already installed.
pub fn init(path: impl Into<PathBuf>, level: LevelFilter) -> Result<LogSink, String> {
    let sink = LogSink::new(path);
    install_panic_hook(sink.clone());
    sink.check().map_err(|e| format!("cannot write the log: {e}"))?;
    tracing::subscriber::set_global_default(subscriber(sink.clone(), level))
        .map_err(|e| format!("a logger is already installed: {e}"))?;
    tracing_log::LogTracer::builder()
        .with_max_level(log_level(level))
        .init()
        .map_err(|e| format!("cannot bridge log records: {e}"))?;
    Ok(sink)
}

/// On a panic: write it (thread, location, message, backtrace) to the log, synchronously and
/// durably, then let the previous hook run. The process is not ended here (see the module docs).
pub fn install_panic_hook(sink: LogSink) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".into());
        let location = info.location().map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
        let backtrace = std::backtrace::Backtrace::force_capture();
        let report = format!("panic in thread '{name}'{location}: {message}\n{backtrace}");
        if sink.write_line_now("ERROR", &report).is_err() {
            eprintln!("{}", redact(&report));
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_cascades_at_the_cap_and_discards_a_runaway_log() {
        let base = Path::new("/l/desktop.log");
        assert!(plan_rotation(LOG_MAX_BYTES - 1, base).is_empty());
        assert_eq!(
            plan_rotation(LOG_MAX_BYTES, base),
            [
                RotationOp::Remove("/l/desktop.log.3".into()),
                RotationOp::Rename("/l/desktop.log.2".into(), "/l/desktop.log.3".into()),
                RotationOp::Rename("/l/desktop.log.1".into(), "/l/desktop.log.2".into()),
                RotationOp::Rename("/l/desktop.log".into(), "/l/desktop.log.1".into()),
            ]
        );
        assert_eq!(plan_rotation(LOG_DISCARD_BYTES + 1, base).len(), 4);
        assert!(plan_rotation(LOG_DISCARD_BYTES + 1, base).iter().all(|op| matches!(op, RotationOp::Remove(_))));
    }

    #[test]
    fn every_credential_shape_is_redacted() {
        let cases = [
            ("GET /api/ws?ticket=tk-s3cret&profile=x HTTP/1.1", "tk-s3cret"),
            ("ws://h/api/ws?token=sess-s3cret", "sess-s3cret"),
            ("authorization: Bearer at.s3cret-123", "at.s3cret-123"),
            ("Authorization: Basic dXNlcjpzM2NyZXQ=", "dXNlcjpzM2NyZXQ="),
            ("sending Bearer abcdefghijklmnop-s3cret now", "abcdefghijklmnop-s3cret"),
            ("X-Hermes-Session-Token: sess-s3cret", "sess-s3cret"),
            ("x-hermes-gateway-ticket=tk-s3cret", "tk-s3cret"),
            (r#"("X-Hermes-Session-Token", "sess-s3cret")"#, "sess-s3cret"),
            ("cookie: hermes_session_at=s3cret; other=1", "s3cret"),
            ("sec-websocket-protocol: hermes-gateway-v1, hermes-gateway-ticket.tk-s3cret", "tk-s3cret"),
            (r#"{"access_token":"at-s3cret","refresh_token":"rt-s3cret"}"#, "s3cret"),
            (r#"body: "{\"access_token\":\"at-s3cret\",\"id_token\":\"id-s3cret\"}""#, "s3cret"),
            (r#"{"accessToken": "at-s3cret", "client_secret": "cs-s3cret"}"#, "s3cret"),
            ("refresh_token=rt-s3cret&provider=nous", "rt-s3cret"),
            ("https://alice:hunter2@gw.example/api", "hunter2"),
            ("HERMES_DASHBOARD_SESSION_TOKEN=tok-s3cret", "tok-s3cret"),
            ("ssh ubuntu@vps:hunter2 failed", "hunter2"),
            ("ssh ubuntu@vps:1hunter2 failed", "1hunter2"),
            ("ssh ubuntu@vps:pa/ss failed", "pa/ss"),
            ("/callback?code=c0de-s3cret&state=st-s3cret", "s3cret"),
            ("#access_token=at-s3cret", "at-s3cret"),
            ("key sk-abcdefghijklmnopqrstu", "abcdefghijklmnopqrstu"),
        ];
        for (line, secret) in cases {
            let out = redact(line);
            assert!(!out.contains(secret), "{line:?} -> {out:?}");
            assert!(out.contains("<redacted>"), "{out:?}");
        }
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        for plain in [
            "connected to ubuntu@vps:22",
            "forwarding ubuntu@vps:22/tcp",
            "status Ready after 4.4 s",
            "seq 1..=421",
            "invalid bearer token for session",
            r#"{"code":"session_not_found","message":"gone"}"#,
            "tokens rotated",
        ] {
            assert_eq!(redact(plain), plain);
        }
    }
}
