//! "Open Settings": the Hermes Webapp, in the system browser, for the connection in use.
//!
//! Electron has no such action (its Settings are native screens; its only browser hand-off is the
//! bare address in Settings > Web Access). The mechanism that exists is `hermes webapp`, which
//! asks the local gateway for a one-use link and opens it in a way that keeps the link's ticket
//! out of any process's arguments (macOS and the BSDs: a 0600 page that carries it to the
//! browser; Windows and Linux: the gateway checks who redeems it). So:
//!
//! - **this computer's gateway**: run `hermes webapp`. Its output may hold the one-use link (when
//!   no browser could be opened it prints it), so it is read only to learn whether it opened one,
//!   and is never shown or logged;
//! - **a remote or cloud gateway by URL**: open its address in the browser, without credentials
//!   (a URL carrying a user and password is opened without them): what Electron's Web Access
//!   link does. No token, session or ticket goes into a URL;
//! - **an SSH host**: not offered yet. Its Webapp listens on the host's own loopback, and only the
//!   gateway's port is forwarded.

use crate::attach::HermesCommand;
use crate::browser::BrowserOpener;
use crate::resolve::{LocalFacts, resolve_hermes};
use std::process::Stdio;
use std::time::Duration;

/// How long `hermes webapp` may take: on a first run it builds the Webapp bundle.
pub const WEBAPP_TIMEOUT: Duration = Duration::from_secs(180);

/// What an SSH host's Settings button says.
pub const SSH_UNAVAILABLE: &str =
    "Settings cannot be opened for an SSH host yet. Open the Hermes Webapp on that host's own address.";

/// Whether `hermes webapp` says it opened a browser (as opposed to printing a link for the user
/// to open by hand, or failing).
pub fn opened(output: &str) -> bool {
    output.contains("Opened the Webapp in your browser")
}

/// What `hermes webapp` said when it failed, if it said it in words a user can use: its last line
/// of output, unless that could hold a link or a ticket (a failed run prints a reason, never a
/// link, but nothing that looks like one is ever shown).
pub fn reason(output: &str) -> Option<String> {
    let line = output.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let lower = line.to_ascii_lowercase();
    let unsafe_to_show =
        lower.contains("://") || lower.contains("ticket") || lower.contains("token") || line.chars().count() > 240;
    (!unsafe_to_show).then(|| line.trim_start_matches(['✗', ' ']).to_owned())
}

/// `url` as a plain web address for the browser: http(s) only, no user or password, no fragment
/// (nothing in it is a secret to leave in a browser's history).
pub fn public_url(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    parsed.set_username("").ok()?;
    parsed.set_password(None).ok()?;
    parsed.set_fragment(None);
    parsed.set_query(None);
    Some(parsed.to_string())
}

/// Open this computer's Webapp with `hermes webapp`.
pub async fn open_local(template: &HermesCommand, facts: &LocalFacts) -> Result<(), String> {
    let mut template = template.clone();
    if template.home.is_none() {
        template.home = Some(facts.hermes_home.clone());
    }
    let resolved = resolve_hermes(&template, facts).await.map_err(|e| e.to_string())?;
    let run = resolved
        .command
        .command(["webapp"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Not read: it can hold the link.
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(WEBAPP_TIMEOUT, run)
        .await
        .map_err(|_| format!("hermes webapp did not finish within {} s", WEBAPP_TIMEOUT.as_secs()))?
        .map_err(|e| format!("cannot run hermes webapp: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && opened(&stdout) {
        return Ok(());
    }
    if out.status.success() {
        return Err("Hermes could not open your browser. Run `hermes webapp` in a terminal for a link.".into());
    }
    match reason(&stdout) {
        Some(why) => Err(format!("Hermes could not open the Webapp: {why}")),
        None => Err(format!("hermes webapp failed (exit {:?}). Run it in a terminal to see why.", out.status.code())),
    }
}

/// Open a remote gateway's address.
pub async fn open_remote(url: &str, opener: &BrowserOpener) -> Result<(), String> {
    let url = public_url(url).ok_or("this connection has no web address to open")?;
    opener(url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_credential_free_web_address_is_opened() {
        assert_eq!(public_url("https://gw.example/base/").as_deref(), Some("https://gw.example/base/"));
        assert_eq!(
            public_url("https://user:pass@gw.example:8443/x?token=abc#frag").as_deref(),
            Some("https://gw.example:8443/x"),
            "a user, password, query and fragment never reach the browser"
        );
        assert_eq!(public_url("ftp://gw.example"), None);
        assert_eq!(public_url("file:///etc/passwd"), None);
        assert_eq!(public_url("not a url"), None);
    }

    #[test]
    fn the_reason_hermes_gives_is_shown_unless_it_could_be_a_link_or_a_ticket() {
        assert_eq!(
            reason("✗ The Webapp is off. Set webapp.enabled: true in config.yaml.\n").as_deref(),
            Some("The Webapp is off. Set webapp.enabled: true in config.yaml.")
        );
        assert_eq!(reason("noise\n\n  Build it explicitly:\n").as_deref(), Some("Build it explicitly:"));
        for risky in [
            "Open this link: http://127.0.0.1:9120/webapp/launch#ticket=abc",
            "  ticket=abcdef",
            "the session token is abc",
            &"x".repeat(300),
        ] {
            assert_eq!(reason(risky), None, "{risky}");
        }
        assert_eq!(reason(""), None);
    }

    #[test]
    fn a_link_printed_instead_of_a_browser_is_not_a_success() {
        assert!(opened(
            "Opened the Webapp in your browser.\nIf no browser opened, run `hermes webapp --no-open` for a link.\n"
        ));
        assert!(!opened(
            "Open this link in your browser within 60 seconds:\n  http://127.0.0.1:1/webapp/launch#ticket=abc\n"
        ));
        assert!(!opened(""));
    }
}
