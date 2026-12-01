//! Probing one saved connection from Settings, and signing in to one OAuth remote.
//!
//! Remote probes run the real `hermes-gateway` state machine against a throwaway driver: token
//! mode opens the WebSocket with the saved token (it asks for nothing over HTTP first), and OAuth
//! mode checks the ticket mint path exactly as the app dials it. Nothing is written except the
//! shared sign-in store rotations OAuth itself performs.
//!
//! A remote probe ends at the first failure, with its reason: the app's own connection retries a
//! refused, unreachable or broken gateway for minutes (a restarting gateway looks the same), which
//! a test button must not wait out. A token-mode upgrade refused with 401/403 names the
//! credentials. The reason never carries the token or a header value. Every probe has one
//! deadline: [`PROBE_TIMEOUT`] for a gateway, [`SSH_TEST_TIMEOUT`] for an SSH host.

use crate::attach::HermesCommand;
use crate::bridge::BridgeConfig;
use crate::driver::Driver;
use crate::remote;
use crate::ssh::{SshEntry, SshLink};
use crate::store::{DialSnapshot, Stores};
use crate::tickets::TicketServer;
use hermes_gateway::{Gateway, GatewayConfig, GatewayEvent, SignInEvent, Status};
use hermes_model::{ConnectionTest, Failure};
use hermes_platform::Input;
use hermes_text::msg;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// How long a local or remote probe may take to reach `Ready`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an SSH probe may take in all: opening the channel, finding `hermes` and running
/// `tickets --probe` (each also has its own, shorter deadline).
pub const SSH_TEST_TIMEOUT: Duration = Duration::from_secs(45);
const SIGNIN_TIMEOUT: Duration = Duration::from_secs(150);

fn apply(driver: &mut Driver, out: hermes_gateway::Output) -> Vec<GatewayEvent> {
    for effect in out.effects {
        driver.execute(effect);
    }
    out.events
}

/// The saved entry `id` with what dialing it needs.
async fn snapshot(stores: &Stores, id: &str) -> Result<DialSnapshot, Failure> {
    let (stores, wanted) = (stores.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || stores.dial_snapshot(&wanted))
        .await
        .map_err(|_| Failure::said(msg!("conn.test.read_failed"), "reading the saved connection failed"))?
        .map_err(|e| {
            let english = e.to_string();
            Failure::said(msg!("conn.test.unreadable", error = english.as_str()), english)
        })
}

/// Why a token-mode upgrade refused with `status` failed the probe.
fn refused_token(status: u16) -> Failure {
    if status == 401 {
        let english =
            "the gateway refused the saved session token (HTTP 401): it is wrong or was revoked; enter it again";
        Failure::said(msg!("conn.test.token_refused"), english)
    } else {
        let english = format!(
            "the gateway refused this connection's credentials (HTTP {status}): the session token or an extra \
             header may be wrong, or the gateway is restarting; check them and test again"
        );
        Failure::said(msg!("conn.test.credentials_refused", status = status), english)
    }
}

/// `reason` with every secret the probe dialed with cut out: what a server or the network says
/// may echo the request.
fn scrub(reason: &str, secrets: &[String]) -> String {
    secrets.iter().filter(|s| !s.is_empty()).fold(reason.to_owned(), |text, secret| text.replace(secret.as_str(), "…"))
}

/// How a probe of a remote gateway ends.
struct Remote {
    /// A 401/403 on the upgrade is the answer.
    token_mode: bool,
    /// What the reason of a failure must not carry.
    secrets: Vec<String>,
}

/// Drive `gateway` until it is ready or explains why not; a remote one ends at its first failure.
/// The pair is stopped before returning.
async fn probe_pair(
    mut gateway: Gateway,
    mut driver: Driver,
    mut rx: mpsc::UnboundedReceiver<Input>,
    remote: Option<Remote>,
) -> Result<(), Failure> {
    let now = driver.now();
    let out = gateway.start(now);
    apply(&mut driver, out);
    let deadline = tokio::time::sleep(PROBE_TIMEOUT);
    tokio::pin!(deadline);
    let secrets = remote.as_ref().map_or(&[][..], |r| &r.secrets[..]);
    let reason = |text: &str| Failure::new(scrub(text, secrets));
    let answer = loop {
        match gateway.status() {
            Status::Ready => break Ok(()),
            Status::Failed { reason: why } | Status::SignInRequired { reason: why } => break Err(reason(why)),
            Status::Reconnecting { last_error, .. } if remote.is_some() => {
                let english = scrub(last_error, secrets);
                break Err(Failure::said(msg!("conn.test.unreachable", reason = english.as_str()), english));
            }
            _ => {}
        }
        tokio::select! {
            input = rx.recv() => {
                let Some(input) = input else {
                    break Err(Failure::said(msg!("conn.test.stopped"), "the probe driver stopped"));
                };
                if let Input::WsRefused { status: status @ (401 | 403), .. } = input
                    && remote.as_ref().is_some_and(|r| r.token_mode)
                {
                    break Err(refused_token(status));
                }
                let now = driver.now();
                let out = gateway.handle(now, input);
                apply(&mut driver, out);
            }
            _ = &mut deadline => {
                let seconds = PROBE_TIMEOUT.as_secs();
                let english = format!("the connection test did not finish within {seconds} s");
                break Err(Failure::said(msg!("conn.test.timed_out", seconds = seconds), english));
            }
        }
    };
    let now = driver.now();
    let out = gateway.stop(now);
    apply(&mut driver, out);
    answer
}

/// Probe `id`. SSH: open its ControlMaster channel, find Hermes and run `tickets --probe`, within
/// [`SSH_TEST_TIMEOUT`]. Local/remote: dial as the app dials, with the probe's own driver and
/// gateway, within [`PROBE_TIMEOUT`].
pub async fn test(config: &BridgeConfig, id: &str) -> Result<ConnectionTest, Failure> {
    let snapshot = snapshot(&config.stores, id).await?;
    match snapshot.entry["kind"].as_str() {
        Some("local") => {
            let (tx, rx) = mpsc::unbounded_channel();
            let driver = Driver::new(tx)
                .with_stores(config.stores.clone())
                .with_local(config.local.clone(), config.facts.clone());
            let gateway = Gateway::new(GatewayConfig::desktop(&config.version));
            probe_pair(gateway, driver, rx, None).await?;
            Ok(ConnectionTest { transport: "local".into(), detail: None })
        }
        Some("ssh") => {
            let entry = SshEntry::from_entry(&snapshot.entry).map_err(Failure::new)?;
            // Dropped with the probe on the deadline: the link's drop closes the channel.
            tokio::time::timeout(SSH_TEST_TIMEOUT, probe_ssh(config, &entry)).await.map_err(|_| {
                let seconds = SSH_TEST_TIMEOUT.as_secs();
                let english = format!("the SSH connection test did not finish within {seconds} s");
                Failure::said(msg!("conn.test.ssh_timed_out", seconds = seconds), english)
            })?
        }
        Some("remote" | "cloud") => {
            let target = remote::target(&snapshot).map_err(Failure::new)?;
            let mut secrets: Vec<String> = snapshot.token.0.iter().cloned().collect();
            secrets.extend(snapshot.headers.0.values().filter_map(|v| v.as_str()).map(str::to_owned));
            let (tx, rx) = mpsc::unbounded_channel();
            let driver = Driver::new(tx).with_stores(config.stores.clone());
            let wall = remote::wall_clock(driver.wall_clock());
            let token_mode = snapshot.entry["authMode"] != "oauth";
            let gateway = Gateway::remote(GatewayConfig::desktop(&config.version), target, wall);
            probe_pair(gateway, driver, rx, Some(Remote { token_mode, secrets })).await?;
            Ok(ConnectionTest { transport: "remote".into(), detail: None })
        }
        other => {
            let kind = format!("{other:?}");
            Err(Failure::said(
                msg!("conn.test.unknown_kind", kind = kind.as_str()),
                format!("unknown connection kind {kind}"),
            ))
        }
    }
}

/// Open `entry`'s ControlMaster channel, find Hermes there and run `tickets --probe`.
async fn probe_ssh(config: &BridgeConfig, entry: &SshEntry) -> Result<ConnectionTest, Failure> {
    let link = SshLink::new(entry.target.clone(), &config.ssh_control_dir);
    link.ensure().await.map_err(|e| Failure::new(e.message.clone()))?;
    let program =
        link.locate_hermes(entry.remote_hermes_path.as_deref()).await.map_err(|e| Failure::new(e.to_string()))?;
    let mut command = HermesCommand::new(program);
    command.ssh = Some(std::sync::Arc::new(link));
    if let Some(profile) = &entry.remote_profile {
        command.prefix = vec!["--profile".into(), profile.into()];
    }
    let probe = TicketServer::probe(&command).await.map_err(|e| Failure::new(e.message.clone()))?;
    let detail = msg!("conn.test.tickets_protocol", protocol = probe.protocol.to_string().as_str());
    Ok(ConnectionTest { transport: "ssh".into(), detail: Some(detail.into()) })
}

/// Sign in to saved OAuth remote `id` in the system browser, until it ends, [`SIGNIN_TIMEOUT`]
/// passes, or `stop` is sent. The shared store write is the sign-in state machine's own
/// conditional write: a re-pointed or removed connection cannot receive tokens for its old URL.
pub async fn oauth_sign_in(config: &BridgeConfig, id: &str, stop: oneshot::Receiver<()>) -> Result<(), Failure> {
    let snapshot = snapshot(&config.stores, id).await?;
    if snapshot.entry["authMode"] != "oauth" {
        return Err(Failure::said(msg!("conn.oauth.not_oauth"), "that connection does not use OAuth"));
    }
    let target = remote::target(&snapshot).map_err(Failure::new)?;
    let seed = remote::login_seed().map_err(Failure::new)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut driver = Driver::new(tx).with_stores(config.stores.clone());
    let wall = remote::wall_clock(driver.wall_clock());
    let mut gateway = Gateway::remote(GatewayConfig::desktop(&config.version), target, wall);
    let (offered, out) = gateway.sign_in(driver.now(), &seed, None);
    if !offered {
        return Err(Failure::said(msg!("conn.oauth.not_offered"), "that connection does not offer OAuth sign-in"));
    }
    let mut events = apply(&mut driver, out);
    let deadline = tokio::time::sleep(SIGNIN_TIMEOUT);
    tokio::pin!(deadline, stop);
    let answer = loop {
        if events.iter().any(|e| matches!(e, GatewayEvent::SignIn(SignInEvent::Done))) {
            break Ok(());
        }
        if let Some(reason) = events.iter().find_map(|e| match e {
            GatewayEvent::SignIn(SignInEvent::Failed { reason }) => Some(reason.clone()),
            _ => None,
        }) {
            break Err(Failure::new(reason));
        }
        events = tokio::select! {
            input = rx.recv() => {
                let Some(input) = input else {
                    break Err(Failure::said(msg!("conn.oauth.stopped"), "the sign-in driver stopped"));
                };
                let now = driver.now();
                let out = gateway.handle(now, input);
                apply(&mut driver, out)
            }
            _ = &mut stop => break Err(Failure::said(msg!("conn.oauth.cancelled"), "the sign-in was cancelled")),
            _ = &mut deadline => {
                let seconds = SIGNIN_TIMEOUT.as_secs();
                break Err(Failure::said(msg!("conn.oauth.timed_out", seconds = seconds), "sign-in timed out"));
            }
        };
    };
    let now = driver.now();
    let out = gateway.cancel_sign_in(now);
    apply(&mut driver, out);
    answer
}
