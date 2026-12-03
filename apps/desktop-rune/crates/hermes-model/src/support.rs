//! What the tests of the pages share: a gateway that is ready, the commands a step made picked
//! apart, and answers to them.

use crate::{Command, Event, Failure, RestFailure, RestTag, State, Tag, step};
use hermes_gateway::{GatewayEvent, RestError, RestRequest, Status};
use hermes_platform::Sensitive;
use serde_json::{Value, json};

/// A state whose gateway is ready; the commands that made.
pub(crate) fn ready(state: &mut State) -> Vec<Command> {
    let epoch = state.epoch();
    step(state, Event::Gateway { epoch, event: GatewayEvent::Status(Status::Ready) })
}

/// The `method` call among `commands`: its tag and params.
pub(crate) fn call(commands: &[Command], method: &str) -> (Tag, Value) {
    commands
        .iter()
        .find_map(|c| match c {
            Command::Call { tag, method: m, params } if *m == method && !matches!(tag, Tag::Roster { .. }) => {
                Some((tag.clone(), params.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {method} in {commands:?}"))
}

/// Every `method` call among `commands`.
pub(crate) fn calls(commands: &[Command], method: &str) -> Vec<(Tag, Value)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { tag, method: m, params } if *m == method && !matches!(tag, Tag::Roster { .. }) => {
                Some((tag.clone(), params.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The REST requests among `commands`.
pub(crate) fn rests(commands: &[Command]) -> Vec<(RestTag, RestRequest)> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Rest { tag, request } => Some((tag.clone(), request.clone())),
            _ => None,
        })
        .collect()
}

/// The one REST request among `commands`.
pub(crate) fn rest(commands: &[Command]) -> (RestTag, RestRequest) {
    let mut all = rests(commands);
    assert_eq!(all.len(), 1, "one REST request expected in {commands:?}");
    all.remove(0)
}

pub(crate) fn answer(state: &mut State, tag: Tag, result: Result<Value, Failure>) -> Vec<Command> {
    step(state, Event::Answered { tag, result })
}

pub(crate) fn rest_ok(state: &mut State, tag: &RestTag, value: Value) -> Vec<Command> {
    step(state, Event::RestAnswered { tag: tag.clone(), result: Ok(Sensitive(value)) })
}

/// A REST answer with an error status and the server's `detail`.
pub(crate) fn rest_status(state: &mut State, tag: &RestTag, status: u16, detail: &str) -> Vec<Command> {
    let body = json!({"detail": detail}).to_string();
    let failure = RestFailure::from(&RestError::Status { status, body });
    step(state, Event::RestAnswered { tag: tag.clone(), result: Err(failure) })
}

/// A call's refusal by the gateway.
pub(crate) fn refused(message: &str) -> Failure {
    Failure { code: Some(4001), message: message.into(), data: None, local: None }
}

/// `s1` open in the profile the window looks at, read at revision 4, generation 8.
pub(crate) fn open_session(state: &mut State, id: &str) {
    let read = step(state, Event::OpenSession { session_id: id.into() });
    let (tag, _) = call(&read, "session.resume");
    let snapshot = json!({"session_id": id, "messages": [], "revision": 4, "execution_generation": 8,
        "running": false, "last_sequence": 10, "replay_epoch": "e1", "info": {"title": "Awal"}, "prompts": []});
    answer(state, tag, Ok(snapshot));
}

/// The profile list the gateway answers.
pub(crate) fn profile_rows(names: &[&str]) -> Value {
    let rows: Vec<Value> =
        names.iter().map(|n| json!({"name": n, "path": format!("/h/{n}"), "is_default": *n == "default"})).collect();
    json!({"profiles": rows})
}
