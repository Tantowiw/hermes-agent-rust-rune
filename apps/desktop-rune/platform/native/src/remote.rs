//! Saved remote gateways (`kind: remote` / `cloud`) on the desktop: what to dial from one store
//! read, the randomness and Unix time a sign-in needs, and the shared token store
//! (`gateway-connection-tokens.json`) behind [`Effect::ReadSignIn`] and [`Effect::WriteSignIn`].
//!
//! The store is shared with Electron and with the Python server's Webapp, which sign in to and
//! renew the same connections. So a rotation or a drop lands only while the store still holds the
//! sign-in it replaces (as `hermes_cli/gateway_connections_oauth.py` does), and a completed
//! sign-in lands only while the entry still names the URL that issued it (`Stores::sign_in`): a
//! re-point during the sign-in is refused.

use crate::store::{Conditional, DialSnapshot, Stores};
use hermes_gateway::{LoginSeed, RemoteAuth, RemoteTarget, TokenSet, WallClock};
use hermes_platform::{Effect, Input, Millis, Sensitive, SignInStored, SignInWrite};

/// What to dial for a saved remote or cloud connection, from one [`Stores::dial_snapshot`].
pub fn target(snapshot: &DialSnapshot) -> Result<RemoteTarget, String> {
    let entry = &snapshot.entry;
    let label = entry["label"].as_str().unwrap_or_default();
    if !matches!(entry["kind"].as_str(), Some("remote" | "cloud")) {
        return Err(format!("\"{label}\" is not a remote gateway"));
    }
    let url = snapshot.url.as_deref().ok_or_else(|| format!("\"{label}\" has no gateway address"))?;
    let headers = snapshot
        .headers
        .0
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), Sensitive(value.as_str()?.to_owned()))))
        .collect();
    let auth = if entry["authMode"] == "oauth" {
        // A set that does not parse is no sign-in (Electron's `parseStoredTokenSet` refuses it too).
        let id = entry["id"].as_str().unwrap_or_default().to_owned();
        RemoteAuth::OAuth {
            connection: id,
            tokens: snapshot.tokens.0.as_ref().and_then(|set| TokenSet::from_stored(set).ok()),
        }
    } else {
        let token = snapshot.token.0.clone().ok_or_else(|| {
            format!(
                "\"{label}\" has no session token this app can read (it may be in the Electron app's \
                 keychain): enter it again"
            )
        })?;
        RemoteAuth::Token(Sensitive(token))
    };
    RemoteTarget::new(url, headers, auth)
}

/// Fresh randomness for one sign-in (the PKCE verifier and the `state`), from the OS.
pub fn login_seed() -> Result<LoginSeed, String> {
    let mut verifier = [0u8; 32];
    let mut state = [0u8; 24];
    getrandom::fill(&mut verifier).map_err(|e| format!("no randomness: {e}"))?;
    getrandom::fill(&mut state).map_err(|e| format!("no randomness: {e}"))?;
    Ok(LoginSeed::new(verifier, state))
}

/// The anchor between the driver's clock and Unix time ([`crate::Driver::wall_clock`]).
pub fn wall_clock((at, unix_ms): (Millis, u64)) -> WallClock {
    WallClock { at, unix_ms }
}

/// Run one [`Effect::ReadSignIn`] / [`Effect::WriteSignIn`] against `stores` (blocking: at most the
/// store lock's wait). Any other effect gives `None`.
pub(crate) fn run_store_effect(stores: &Stores, effect: Effect) -> Option<Input> {
    Some(match effect {
        Effect::ReadSignIn { op, connection } => {
            let result = stores
                .dial_snapshot(&connection)
                .map(|snapshot| Sensitive(snapshot.tokens.0.map(|set| set.to_string())))
                .map_err(|e| e.to_string());
            Input::SignInRead { op, result, read_only: stores.tokens_read_only() }
        }
        Effect::WriteSignIn { op, connection, write } => {
            Input::SignInWritten { op, result: write_sign_in(stores, &connection, write) }
        }
        _ => return None,
    })
}

fn write_sign_in(stores: &Stores, id: &str, write: SignInWrite) -> Result<SignInStored, String> {
    let parse = |text: &Sensitive<String>| serde_json::from_str(&text.0).map_err(|e| format!("invalid token set: {e}"));
    let conditional = |found: Conditional| match found {
        Conditional::Landed => SignInStored::Landed,
        Conditional::Superseded(current) => SignInStored::Superseded(Sensitive(current.0.map(|set| set.to_string()))),
    };
    let stored = match write {
        SignInWrite::SignedIn { tokens, issued_by } => {
            stores.sign_in(id, &parse(&tokens)?, &issued_by).map(|()| SignInStored::Landed)
        }
        SignInWrite::Rotated { tokens, replaces, issued_by } => {
            stores.rotate_sign_in(id, &parse(&tokens)?, &issued_by, &replaces.0).map(conditional)
        }
        SignInWrite::Dropped { rejected } => stores.drop_sign_in(id, &rejected.0).map(conditional),
        SignInWrite::SignedOut => stores.sign_out(id).map(|()| SignInStored::Landed),
    };
    stored.map_err(|e| e.to_string())
}
