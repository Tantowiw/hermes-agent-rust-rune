//! What a page can rely on: the newest ask of a slot is the only answer that counts, an answer
//! from a connection the user left changes nothing, a failure keeps the value it interrupts, and
//! what the server sent never reaches a log.

use super::*;
use crate::{Event, State, step};
use hermes_platform::Sensitive;
use serde_json::json;

fn slot(name: &str) -> RestSlot {
    RestSlot::new(name)
}

fn ask(state: &mut State, name: &str, path: &str) -> RestTag {
    let out = step(state, Event::AskRest { slot: slot(name), request: RestRequest::get(path) });
    match &out[..] {
        [Command::Rest { tag, request }] => {
            assert_eq!(request.path, path);
            tag.clone()
        }
        other => panic!("one REST command expected, got {other:?}"),
    }
}

fn answer(state: &mut State, tag: &RestTag, value: Value) {
    step(state, Event::RestAnswered { tag: tag.clone(), result: Ok(Sensitive(value)) });
}

fn fail(state: &mut State, tag: &RestTag, error: &RestError) {
    step(state, Event::RestAnswered { tag: tag.clone(), result: Err(RestFailure::from(error)) });
}

fn value<'a>(state: &'a State, name: &str) -> Option<&'a Value> {
    state.rest.slot(&slot(name))?.value.as_ref().map(|v| &v.0)
}

#[test]
fn the_newest_ask_of_a_slot_is_the_only_answer_that_counts() {
    let mut state = State::default();
    let first = ask(&mut state, "config", "/api/config");
    let second = ask(&mut state, "config", "/api/config");
    assert_ne!(first.generation, second.generation);
    assert!(state.rest.slot(&slot("config")).expect("asked").loading);

    // The older ask answers last (a slow gateway): it must not replace the newer one's answer, nor
    // end the wait for it.
    answer(&mut state, &second, json!({"model": "new"}));
    answer(&mut state, &first, json!({"model": "old"}));
    assert_eq!(value(&state, "config"), Some(&json!({"model": "new"})));
    assert!(!state.rest.slot(&slot("config")).expect("asked").loading);

    // And the other way round: the stale answer arriving first leaves the slot waiting.
    let older = ask(&mut state, "config", "/api/config");
    let newer = ask(&mut state, "config", "/api/config");
    answer(&mut state, &older, json!({"model": "stale"}));
    let waiting = state.rest.slot(&slot("config")).expect("asked");
    assert!(waiting.loading, "the newest ask is still out");
    assert_eq!(value(&state, "config"), Some(&json!({"model": "new"})));
    answer(&mut state, &newer, json!({"model": "newest"}));
    assert_eq!(value(&state, "config"), Some(&json!({"model": "newest"})));
}

#[test]
fn slots_do_not_disturb_each_other() {
    let mut state = State::default();
    let a = ask(&mut state, "config:work", "/api/config?profile=work");
    let b = ask(&mut state, "config:home", "/api/config?profile=home");
    answer(&mut state, &b, json!({"who": "home"}));
    answer(&mut state, &a, json!({"who": "work"}));
    assert_eq!(value(&state, "config:work"), Some(&json!({"who": "work"})));
    assert_eq!(value(&state, "config:home"), Some(&json!({"who": "home"})));
}

#[test]
fn a_failure_keeps_the_value_it_interrupts_and_the_next_ask_clears_it() {
    let mut state = State::default();
    let first = ask(&mut state, "env", "/api/env");
    answer(&mut state, &first, json!({"OPENAI": {"is_set": true}}));
    let again = ask(&mut state, "env", "/api/env");
    let refused = RestError::Status { status: 503, body: r#"{"detail":"draining"}"#.into() };
    fail(&mut state, &again, &refused);
    let slot_state = state.rest.slot(&slot("env")).expect("asked");
    assert!(!slot_state.loading);
    assert_eq!(slot_state.value.as_ref().map(|v| &v.0), Some(&json!({"OPENAI": {"is_set": true}})));
    let failure = slot_state.failure.as_ref().expect("the failure");
    assert_eq!((failure.kind, failure.status), (RestFailureKind::Status, Some(503)));
    assert_eq!(failure.message, "503: draining", "the server's own words");

    ask(&mut state, "env", "/api/env");
    assert!(state.rest.slot(&slot("env")).expect("asked").failure.is_none());
}

#[test]
fn an_answer_from_a_connection_the_user_left_changes_nothing() {
    let mut state = State::default();
    let old = ask(&mut state, "config", "/api/config");
    step(&mut state, Event::SelectConnection { connection_id: Some("vps".into()) });
    assert!(state.rest.slot(&slot("config")).is_none(), "nothing of the old gateway carries over");

    // The new gateway is asked the same thing; the old one's late answer must not land in it.
    let new = ask(&mut state, "config", "/api/config");
    assert_ne!(old.epoch, new.epoch);
    answer(&mut state, &old, json!({"gateway": "old"}));
    assert!(value(&state, "config").is_none());
    assert!(state.rest.slot(&slot("config")).expect("asked").loading);
    answer(&mut state, &new, json!({"gateway": "new"}));
    assert_eq!(value(&state, "config"), Some(&json!({"gateway": "new"})));
}

#[test]
fn an_answer_nobody_asked_for_is_ignored() {
    let mut state = State::default();
    let tag = RestTag { epoch: state.epoch(), generation: 9, slot: slot("never-asked") };
    answer(&mut state, &tag, json!({}));
    assert!(state.rest.slot(&slot("never-asked")).is_none());
}

fn failure_of(error: RestError) -> RestFailure {
    RestFailure::from(&error)
}

#[test]
fn failures_say_what_a_page_acts_on() {
    let status = |status| failure_of(RestError::Status { status, body: String::new() });
    let detail =
        |status, text: &str| failure_of(RestError::Status { status, body: format!(r#"{{"detail":"{text}"}}"#) });
    // The route does not exist here (FastAPI's own answers): the feature hides with an explanation.
    assert!(detail(404, "Not Found").is_unserved() && detail(405, "Method Not Allowed").is_unserved());
    // The dashboard's catch-all for an unknown /api path (what a real gateway answered).
    assert!(detail(404, "No such API endpoint: /api/this-route-does-not-exist").is_unserved());
    assert!(failure_of(RestError::Html { status: 200 }).is_unserved());
    // A handler's own 404 says its thing is missing, not that the feature is: it must not hide it.
    assert!(!detail(404, "Session not found").is_unserved() && !detail(404, "Profile 'x' not found").is_unserved());
    assert!(!status(404).is_unserved(), "a 404 that says nothing is not evidence of a missing route");
    assert!(!status(500).is_unserved() && !status(403).is_unserved());
    // The credentials were refused.
    assert!(status(401).is_refused() && status(403).is_refused());
    assert!(!detail(404, "Not Found").is_refused());
    // A write lost to another writer.
    assert!(status(409).is_conflict() && !status(400).is_conflict());
    // Sign in again.
    assert!(failure_of(RestError::SignInRequired("sign in".into())).needs_sign_in());
    assert!(failure_of(RestError::SignInUnavailable("offline".into())).needs_sign_in());
    assert_eq!(failure_of(RestError::NotReady).kind, RestFailureKind::NotConnected);
    assert_eq!(failure_of(RestError::InvalidRequest("x".into())).kind, RestFailureKind::InvalidRequest);
    assert_eq!(failure_of(RestError::Ticket("x".into())).kind, RestFailureKind::Ticket);
    let redirect = failure_of(RestError::Redirected { status: 302, location: None });
    assert_eq!((redirect.kind, redirect.status), (RestFailureKind::Redirected, Some(302)));
    let json = failure_of(RestError::InvalidJson { status: 200, snippet: "<<".into() });
    assert_eq!((json.kind, json.status), (RestFailureKind::InvalidJson, Some(200)));
    let transport = |failure| RestError::Transport { failure, message: "x".into() };
    assert_eq!(failure_of(transport(HttpFailure::TimedOut)).kind, RestFailureKind::TimedOut);
    for f in [HttpFailure::Unreachable, HttpFailure::Dropped, HttpFailure::Other] {
        assert_eq!(failure_of(transport(f)).kind, RestFailureKind::Network);
    }
}

#[test]
fn what_the_server_sent_never_reaches_a_log() {
    let mut state = State::default();
    let tag = ask(&mut state, "env", "/api/env");
    let secret = "sk-live-0123456789";
    let body = json!({"OPENAI_API_KEY": {"value": secret}});
    let echoing = RestError::Status { status: 422, body: format!(r#"{{"detail":"bad {secret}"}}"#) };
    let answered = Event::RestAnswered { tag: tag.clone(), result: Ok(Sensitive(body.clone())) };
    let refused = Event::RestAnswered { tag: tag.clone(), result: Err(RestFailure::from(&echoing)) };
    let sent = Command::Rest {
        tag: tag.clone(),
        request: RestRequest::new(hermes_platform::HttpMethod::Post, "/api/env").with_body(body),
    };
    answer(&mut state, &tag, json!({"OPENAI_API_KEY": {"value": secret}}));
    for printed in [format!("{answered:?}"), format!("{refused:?}"), format!("{sent:?}"), format!("{state:?}")] {
        assert!(!printed.contains(secret), "{printed}");
    }
    // The shape is still there for whoever reads the log.
    assert!(format!("{state:?}").contains("{1 keys}"), "{state:?}");
}

#[test]
fn a_page_that_is_done_forgets_its_slot_and_a_late_answer_finds_none() {
    let mut state = State::default();
    let tag = ask(&mut state, "reveal", "/api/env/reveal");
    answer(&mut state, &tag, json!({"value": "sk-live-0123456789"}));
    assert!(value(&state, "reveal").is_some());
    step(&mut state, Event::ForgetRest { slot: slot("reveal") });
    assert!(state.rest.slot(&slot("reveal")).is_none(), "the revealed value left the state");

    // An answer still on its way when the page left must not bring the slot back.
    let late = ask(&mut state, "reveal", "/api/env/reveal");
    step(&mut state, Event::ForgetRest { slot: slot("reveal") });
    answer(&mut state, &late, json!({"value": "sk-live-0123456789"}));
    assert!(state.rest.slot(&slot("reveal")).is_none());
}

#[test]
fn a_query_never_prints_but_the_path_does() {
    let request = RestRequest::get("/api/env/reveal?key=sk-SECRET-123&profile=work");
    let printed = format!("{request:?}");
    assert!(!printed.contains("sk-SECRET") && !printed.contains("profile=work"), "{printed}");
    assert!(printed.contains("/api/env/reveal"), "{printed}");
}
