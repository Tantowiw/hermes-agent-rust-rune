//! The chat's presets: the reasoning effort as a fenced `session.mutate`, the speed as
//! `config.set key=fast`, each answered for the pick that is on screen and no other.

use crate::edits::{Edit, EditState};
use crate::support::{answer, call, open_session, ready, refused};
use crate::{Command, Event, PageEvent, State, Tag, step};
use serde_json::json;

fn open() -> State {
    let mut state = State::default();
    ready(&mut state);
    open_session(&mut state, "s1");
    state
}

fn effort(state: &mut State, level: &str, id: &str) -> Vec<Command> {
    step(
        state,
        Event::Page(PageEvent::SetReasoning { session_id: "s1".into(), effort: level.into(), request_id: id.into() }),
    )
}

fn speed(state: &mut State, tier: &str, id: &str) -> Vec<Command> {
    step(state, Event::Page(PageEvent::SetSpeed { session_id: "s1".into(), tier: tier.into(), request_id: id.into() }))
}

fn shown(state: &State) -> Option<(Edit, EditState)> {
    state.session("s1").and_then(|o| o.edit.clone()).map(|e| (e.edit, e.state))
}

#[test]
fn a_reasoning_pick_is_a_mutation_fenced_by_the_revision_and_the_generation() {
    let mut state = open();
    let out = effort(&mut state, "high", "e-1");
    let (tag, params) = call(&out, "session.mutate");
    assert_eq!(
        params,
        json!({"session_id": "s1", "request_id": "e-1", "expected_revision": 4, "expected_generation": 8,
            "operation": "reasoning", "payload": {"effort": "high"}})
    );
    assert_eq!(shown(&state), Some((Edit::Reasoning { effort: "high".into() }, EditState::Working)));
    answer(&mut state, tag, Ok(json!({"operation": "reasoning", "session_id": "s1", "revision": 5})));
    let open = state.session("s1").expect("open");
    assert_eq!(open.info["reasoning_effort"], "high");
    assert!(open.edit.is_none());
    assert_eq!(open.revision, Some(5), "the receipt's revision is the next fence");
}

#[test]
fn a_reasoning_pick_refused_for_a_stale_fence_is_retried_once_at_the_owners_fences() {
    let mut state = open();
    let (tag, _) = call(&effort(&mut state, "low", "e-1"), "session.mutate");
    let stale = crate::Failure {
        code: Some(4001),
        message: "stale".into(),
        data: Some(json!({"reason": "stale_generation", "revision": 6, "execution_generation": 9})),
        local: None,
    };
    let out = answer(&mut state, tag, Err(stale.clone()));
    let (tag, params) = call(&out, "session.mutate");
    assert_eq!((params["request_id"].as_str(), params["expected_generation"].as_i64()), (Some("e-1-retry"), Some(9)));
    // Refused again: no loop.
    assert!(answer(&mut state, tag, Err(stale)).is_empty());
    assert!(matches!(shown(&state), Some((_, EditState::Failed(_)))));
}

#[test]
fn a_reasoning_pick_made_during_a_turn_waits_for_the_next_and_says_so() {
    let mut state = open();
    let (tag, _) = call(&effort(&mut state, "max", "e-1"), "session.mutate");
    answer(&mut state, tag, Ok(json!({"operation": "reasoning", "status": "deferred", "revision": 5})));
    let open = state.session("s1").expect("open");
    assert!(open.info.get("reasoning_effort").is_none(), "the level in use has not changed");
    assert!(matches!(shown(&state), Some((Edit::Reasoning { .. }, EditState::Deferred(note)))
        if note.name() == Some("edit.reasoning_deferred") && note.english().contains("Max")));
}

#[test]
fn a_speed_pick_is_config_set_on_the_session_and_priority_is_its_fast() {
    let mut state = open();
    let out = speed(&mut state, "fast", "p-1");
    let (tag, params) = call(&out, "config.set");
    assert_eq!(params, json!({"session_id": "s1", "key": "fast", "value": "fast"}));
    assert!(matches!(tag, Tag::Speed { .. }));
    assert_eq!(shown(&state), Some((Edit::Speed { tier: "fast".into() }, EditState::Working)));
    answer(&mut state, tag, Ok(json!({"key": "fast", "value": "fast"})));
    let open = state.session("s1").expect("open");
    assert_eq!((open.info["fast"].clone(), open.info["service_tier"].clone()), (json!(true), json!("fast")));
    assert!(open.edit.is_none());

    assert_eq!(call(&speed(&mut state, "priority", "p-2"), "config.set").1["value"], "fast");
    assert_eq!(call(&speed(&mut state, "ultrafast", "p-3"), "config.set").1["value"], "ultrafast");
    let out = speed(&mut state, "normal", "p-4");
    let (tag, params) = call(&out, "config.set");
    assert_eq!(params["value"], "normal");
    answer(&mut state, tag, Ok(json!({})));
    let open = state.session("s1").expect("open");
    assert_eq!((open.info["fast"].clone(), open.info["service_tier"].clone()), (json!(false), json!("")));
}

#[test]
fn only_the_newest_speed_pick_settles_and_a_refusal_says_why() {
    let mut state = open();
    let (first, _) = call(&speed(&mut state, "fast", "p-1"), "config.set");
    let (second, _) = call(&speed(&mut state, "normal", "p-2"), "config.set");
    // The first answers last (or first): it must not settle what the user picked after it.
    answer(&mut state, first, Ok(json!({})));
    assert_eq!(shown(&state), Some((Edit::Speed { tier: "normal".into() }, EditState::Working)));
    assert!(state.session("s1").expect("open").info.get("fast").is_none());
    answer(&mut state, second, Err(refused("fast mode is not available on this model")));
    assert!(matches!(shown(&state), Some((Edit::Speed { .. }, EditState::Failed(why)))
        if why.english().contains("not available")));
    assert!(state.session("s1").expect("open").info.get("fast").is_none(), "a refused pick changes nothing");
}

#[test]
fn a_preset_of_a_session_not_read_yet_is_refused_in_words() {
    let mut state = State::default();
    ready(&mut state);
    step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let out = effort(&mut state, "high", "e-1");
    assert!(out.is_empty(), "there is no revision to fence: {out:?}");
    assert!(matches!(shown(&state), Some((_, EditState::Failed(why))) if why.name() == Some("edit.loading")));
}

#[test]
fn the_gateways_code_for_a_model_without_fast_mode_is_said_in_words() {
    let mut state = open();
    let (tag, _) = call(&speed(&mut state, "fast", "p-1"), "config.set");
    answer(&mut state, tag, Err(refused("fast_unavailable")));
    assert!(matches!(shown(&state), Some((Edit::Speed { .. }, EditState::Failed(why)))
        if why.name() == Some("edit.fast_unavailable")));
}
