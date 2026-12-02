//! Which profile a call is for.
//!
//! One gateway serves several profiles, and a call names the one it is about (`profile`, as
//! Electron's `canonicalProfile` does for every session call). The model never builds that by
//! hand at each call site: every command a step returns passes through [`apply`], which adds it
//! where it belongs:
//!
//! - a call about a session (it names a `session_id` this client has open) carries that session's
//!   own profile, fixed when the session was opened, whatever profile the window looks at now;
//! - a call that is about no session but is about a profile's data (the session list, the model
//!   catalog, the keys, the completions of a new chat) carries the profile the window looks at;
//! - the watch of a session carries its profile, so the gateway replays it from the right store.
//!
//! The launch profile (`None`) names nothing, as before profiles existed: the gateway reads an
//! omitted profile as its own.

use crate::{Command, State};
use serde_json::Value;

/// Methods about a profile's data when they name no session (a method with a session-less caller
/// joins them when it has one). `profiles.list` is not among them:
/// it lists every profile.
const PROFILE_DATA: &[&str] =
    &["session.list", "session.create", "model.options", "model.save_key", "model.disconnect"];

/// Add the profile to every command that needs one.
pub(crate) fn apply(state: &State, commands: &mut [Command]) {
    for command in commands {
        match command {
            Command::Call { method, params, .. } => scope_params(state, method, params),
            Command::Submit { params, .. } => scope_params(state, "prompt.submit", params),
            Command::Watch { session_id, profile, .. } => {
                *profile = state.open.get(session_id.as_str()).and_then(|o| o.profile.clone());
            }
            _ => {}
        }
    }
}

fn scope_params(state: &State, method: &str, params: &mut Value) {
    let Some(object) = params.as_object_mut() else { return };
    if object.get("profile").is_some_and(|p| !p.is_null()) {
        return;
    }
    let session = object.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty());
    let profile = match session {
        Some(id) => match state.open.get(id) {
            Some(open) => open.profile.clone(),
            // A session this client does not hold open is in the profile the window looks at.
            None => state.profile.clone(),
        },
        None if PROFILE_DATA.contains(&method) => state.profile.clone(),
        None => None,
    };
    if let Some(profile) = profile {
        object.insert("profile".into(), Value::String(profile));
    }
}
