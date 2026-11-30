//! `desktop.log`: no ticket, token or secret header ever reaches it (from `Debug` of what the
//! driver handles, from text, or from tungstenite's handshake trace), and a panic lands in it
//! before the process exits.

mod common;

use hermes_native::logging::{self, LogSink};
use hermes_platform::{ConnId, Effect, HttpMethod, HttpRequest, Input, OpId, Sensitive, SignInWrite};
use tracing::level_filters::LevelFilter;

const SECRETS: &[&str] = &["tk-s3cret", "sess-s3cret", "cf-s3cret", "at-s3cret", "rt-s3cret", "hdr-s3cret-0123456789"];

fn assert_clean(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} reached the log:\n{text}");
    }
}

#[test]
fn nothing_secret_reaches_the_log_even_at_trace() {
    let dir = common::TempDir::new("hermes-log-secrets");
    let path = dir.path().join("logs").join("desktop.log");
    let sink = LogSink::new(&path);
    let subscriber = logging::subscriber(sink, LevelFilter::TRACE);
    tracing::subscriber::with_default(subscriber, || {
        let open = Effect::WsOpen {
            conn: ConnId(1),
            url: "wss://gw.example/api/ws".into(),
            subprotocols: vec!["hermes-gateway-v1".into()],
            secret_subprotocols: vec![Sensitive("hermes-gateway-ticket.tk-s3cret".into())],
            secret_query: vec![("token".into(), Sensitive("sess-s3cret".into()))],
            secret_headers: vec![("CF-Access-Client-Secret".into(), Sensitive("cf-s3cret".into()))],
        };
        let http = Effect::Http {
            op: OpId(2),
            request: HttpRequest {
                method: HttpMethod::Post,
                url: "https://gw.example/api/auth/ws-ticket".into(),
                headers: vec![],
                secret_headers: vec![("Authorization".into(), Sensitive("Bearer at-s3cret".into()))],
                body: Some(br#"{"refresh_token":"rt-s3cret"}"#.to_vec()),
                timeout_ms: 8_000,
            },
        };
        let minted = Input::TicketMinted { op: OpId(3), ticket: Sensitive("tk-s3cret".into()) };
        let write = Effect::WriteSignIn {
            op: OpId(4),
            connection: "gw".into(),
            write: SignInWrite::Rotated {
                tokens: Sensitive(r#"{"accessToken":"at-s3cret"}"#.into()),
                replaces: Sensitive("at-s3cret".into()),
                issued_by: "https://gw.example".into(),
            },
        };
        tracing::trace!(target: "hermes_native::driver", effect = ?open, "execute");
        tracing::debug!(target: "hermes_native::driver", effect = ?http, "execute");
        tracing::info!(target: "hermes_gateway", input = ?minted, effect = ?write, "handled");
        // Text that carries credentials outright is redacted on the way out.
        tracing::warn!(target: "hermes_native", "dial failed: GET /api/ws?ticket=tk-s3cret, X-Hermes-Session-Token: sess-s3cret");
        tracing::error!(target: "hermes_native", "refresh answered {{\"access_token\":\"at-s3cret\"}}; Bearer hdr-s3cret-0123456789");
        // tungstenite's handshake trace is the upgrade request itself: never written.
        tracing::trace!(target: "tungstenite::handshake::client", "Client handshake request:\nGET /api/ws?ticket=tk-s3cret");
        tracing::warn!(target: "tungstenite::protocol", "Received close frame");
        // A Debug-escaped JSON body, and an event that tries to forge a second line.
        let body = r#"{"access_token":"at-s3cret","refresh_token":"rt-s3cret"}"#.to_owned();
        tracing::warn!(target: "hermes_native", body = ?body, "token answer");
        tracing::warn!(target: "hermes_native", "first\n2026-01-01 00:00:00,000 [hermes] INFO forged");
        // A `serde_json::Value`'s Debug (a token document, a store read).
        let doc = serde_json::json!({"accessToken": "at-s3cret", "refreshToken": "rt-s3cret", "expiresAt": 9});
        tracing::warn!(target: "hermes_native", doc = ?doc, "tokens");
    });
    let text = std::fs::read_to_string(&path).expect("the log was written");
    assert_clean(&text);
    assert!(!text.contains("Client handshake request"), "{text}");
    assert!(text.contains("WARNING tungstenite::protocol: Received close frame"), "{text}");
    for line in text.lines() {
        // `YYYY-MM-DD HH:MM:SS,mmm [rune] LEVEL target: ...`, every line.
        assert!(line.as_bytes().get(19) == Some(&b',') && line[23..].starts_with(" [rune] "), "{line}");
    }
    assert!(!text.lines().any(|l| l.starts_with("2026-01-01")), "no forged line: {text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn the_log_rotates_at_its_cap_and_follows_a_rotation_by_another_writer() {
    let dir = common::TempDir::new("hermes-log-rotate");
    let path = dir.path().join("desktop.log");
    std::fs::write(&path, vec![b'x'; logging::LOG_MAX_BYTES as usize]).expect("a full log");
    let sink = LogSink::new(&path);
    sink.write_line_now("INFO", "after the cap").expect("written");
    assert_eq!(std::fs::metadata(dir.path().join("desktop.log.1")).expect(".1").len(), logging::LOG_MAX_BYTES);
    assert!(std::fs::read_to_string(&path).expect("live").contains("after the cap"));

    // Electron rotates the same file and writes the new one at once: the next line goes there.
    std::fs::rename(&path, dir.path().join("desktop.log.2")).expect("rotated elsewhere");
    std::fs::write(&path, "2026-01-01 00:00:00,000 [hermes] electron's line\n").expect("electron writes");
    sink.write_line_now("INFO", "after the other rotation").expect("written");
    assert!(std::fs::read_to_string(&path).expect("reopened").contains("after the other rotation"));
    assert!(!std::fs::read_to_string(dir.path().join("desktop.log.2")).expect(".2").contains("after the other"));

    std::fs::write(&path, vec![b'x'; (logging::LOG_DISCARD_BYTES + 1) as usize]).expect("a runaway log");
    sink.write_line_now("INFO", "fresh start").expect("written");
    assert!(!dir.path().join("desktop.log.1").exists() && !dir.path().join("desktop.log.2").exists());
    assert!(std::fs::read_to_string(&path).expect("live").starts_with(|c: char| c.is_ascii_digit()));
}

/// The child half of the panic test: a real process with the real global logger.
#[test]
fn panic_child() {
    let Ok(path) = std::env::var("HERMES_NATIVE_TEST_PANIC_LOG") else { return };
    logging::init(&path, LevelFilter::TRACE).expect("init");
    // Even if something raised the `log` crate's level, the tungstenite trace never lands.
    log::set_max_level(log::LevelFilter::Trace);
    log::trace!(target: "tungstenite::handshake::client", "GET /api/ws?ticket=tk-s3cret");
    log::info!(target: "hermes_native::bridge", "bridged from log");
    // A panic something recovers from is recorded, and the process lives on.
    let caught = std::panic::catch_unwind(|| panic!("the driver lost its mind holding Bearer at-s3cret-0123456789"));
    assert!(caught.is_err());
    tracing::info!(target: "hermes_native", "recovered after the panic");
    // A status no test harness uses, so the parent knows this line was reached.
    std::process::exit(RECOVERED);
}

const RECOVERED: i32 = 77;

#[test]
fn a_panic_is_written_to_the_log_and_a_recovered_one_does_not_end_the_process() {
    let dir = common::TempDir::new("hermes-log-panic");
    let path = dir.path().join("logs").join("desktop.log");
    let out = std::process::Command::new(std::env::current_exe().expect("exe"))
        .args(["--exact", "panic_child", "--nocapture", "--test-threads=1"])
        .env("HERMES_NATIVE_TEST_PANIC_LOG", &path)
        .output()
        .expect("child");
    assert_eq!(out.status.code(), Some(RECOVERED), "{}", String::from_utf8_lossy(&out.stderr));
    let text = std::fs::read_to_string(&path).expect("the panic was logged");
    assert!(text.contains("panic in thread") && text.contains("the driver lost its mind"), "{text}");
    // `tests/logging.rs`, or `tests\logging.rs` on Windows.
    assert!(text.contains("logging.rs:"), "the location is kept: {text}");
    assert!(text.contains("recovered after the panic"), "{text}");
    assert!(text.contains("hermes_native::bridge: bridged from log"), "a bridged record keeps its target: {text}");
    assert_clean(&text);
}
