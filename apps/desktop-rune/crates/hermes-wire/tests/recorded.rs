//! Frames recorded from a real, isolated gateway (`tests/fixtures/recorded.json`, written by
//! `cargo xtask record-fixtures`: plan Fase 0 step 5c) parse with the generated types: every
//! request this client sent and every result the gateway answered for an allowlisted method
//! (all 27 answered, the collections among them with rows), every event envelope, and the typed
//! payload of every allowlisted event the recording has.
//!
//! What it does not prove, pinned so a change is noticed: 7 allowlisted events a GUI viewer of the
//! session authority was never sent in the recorded flows ([`NOT_RECORDED`]), and the five
//! server requests (`approval` and `clarify` reach a GUI viewer as the untyped
//! `approval.request`/`clarify.request` events instead; `sudo` and `secret` need a password or a
//! secret, which the recorder never provides). Two recordings: this checkout's own Hermes
//! (`recorded.json`), and the installed v0.23.4 a user may still run (`recorded-v0.23.4.json`).

use hermes_wire::{EventFrame, EventKind, Method, canonical, events, legacy, manual};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Recorded from this checkout's own Hermes (`cargo xtask record-fixtures --hermes <checkout>`).
const RECORDED: &str = include_str!("fixtures/recorded.json");
/// Recorded from the installed Hermes v0.23.4: what a user's older gateway sends still parses.
const RECORDED_V0_23_4: &str = include_str!("fixtures/recorded-v0.23.4.json");

fn frames() -> Vec<(String, Value)> {
    frames_of(RECORDED)
}

fn frames_of(text: &str) -> Vec<(String, Value)> {
    let doc: Value = serde_json::from_str(text).expect("the recording is JSON");
    assert_eq!(doc["format"], 1);
    doc["frames"]
        .as_array()
        .expect("frames")
        .iter()
        .map(|f| (f["dir"].as_str().expect("dir").to_owned(), f["frame"].clone()))
        .collect()
}

/// Every key of `original` survives a typed round trip, recursively; an optional key sent as
/// `null` may come back absent. Returns the lost paths.
fn lost_keys(original: &Value, typed: &Value, path: &str, lost: &mut Vec<String>) {
    match (original, typed) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in a {
                match b.get(k) {
                    Some(w) => lost_keys(v, w, &format!("{path}.{k}"), lost),
                    None if v.is_null() => {}
                    None => lost.push(format!("{path}.{k}")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                lost.push(format!("{path}[{} of {}]", b.len(), a.len()));
            }
            for (v, w) in a.iter().zip(b) {
                lost_keys(v, w, &format!("{path}[]"), lost);
            }
        }
        _ => {}
    }
}

/// What a typed parse of `value` as `T` did: `Err` when it failed, else the keys it dropped.
fn parse<T: serde::Serialize + serde::de::DeserializeOwned>(value: &Value) -> Result<Vec<String>, String> {
    let typed: T = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    let mut lost = Vec::new();
    lost_keys(value, &serde_json::to_value(&typed).map_err(|e| e.to_string())?, "", &mut lost);
    Ok(lost)
}

type Check = fn(Option<&Value>, Option<&Value>) -> Vec<String>;

/// What `hermes-proto`'s channel sends on its own: the capabilities on connect, the heartbeat.
const CHANNEL: [&str; 2] = ["client.capabilities", "gateway.ping"];

/// Methods the recorder asks for that the session authority does not serve (each answered with an
/// error, so they stay out of the allowlist): if a gateway starts serving one, this fails and the
/// allowlist is revisited.
const UNSERVED: [&str; 3] = ["image.attach", "pdf.attach", "session.title"];

/// A method's params (as sent) and result (as answered) through its generated types.
fn method<M: Method>(params: Option<&Value>, result: Option<&Value>) -> Vec<String> {
    let mut problems = Vec::new();
    let empty = serde_json::json!({});
    match parse::<M::Params>(params.unwrap_or(&empty)) {
        Err(e) => problems.push(format!("{} params: {e}", M::NAME)),
        Ok(lost) if !lost.is_empty() => problems.push(format!("{} params lost {lost:?}", M::NAME)),
        Ok(_) => {}
    }
    if let Some(result) = result {
        match parse::<M::Result>(result) {
            Err(e) => problems.push(format!("{} result: {e}", M::NAME)),
            // Results are closed models: nothing the recording carries may fall outside them.
            Ok(lost) if !lost.is_empty() => problems.push(format!("{} result lost {lost:?}", M::NAME)),
            Ok(_) => {}
        }
    }
    problems
}

fn methods() -> BTreeMap<&'static str, Check> {
    let table: [(&str, Check); 29] = [
        (canonical::RuntimeDescribe::NAME, method::<canonical::RuntimeDescribe>),
        (canonical::SessionList::NAME, method::<canonical::SessionList>),
        (canonical::SessionCreate::NAME, method::<canonical::SessionCreate>),
        (canonical::SessionResume::NAME, method::<canonical::SessionResume>),
        (canonical::SessionDetach::NAME, method::<canonical::SessionDetach>),
        (canonical::SessionInfo::NAME, method::<canonical::SessionInfo>),
        (canonical::SessionEventsSince::NAME, method::<canonical::SessionEventsSince>),
        (canonical::SessionTranscript::NAME, method::<canonical::SessionTranscript>),
        (canonical::SessionMutate::NAME, method::<canonical::SessionMutate>),
        (canonical::ProfilesList::NAME, method::<canonical::ProfilesList>),
        (canonical::ConfigGet::NAME, method::<canonical::ConfigGet>),
        (canonical::ConfigSet::NAME, method::<canonical::ConfigSet>),
        (canonical::PromptSubmit::NAME, method::<canonical::PromptSubmit>),
        (canonical::PromptReceipt::NAME, method::<canonical::PromptReceipt>),
        (canonical::PromptCancel::NAME, method::<canonical::PromptCancel>),
        (canonical::PromptResolveUnknown::NAME, method::<canonical::PromptResolveUnknown>),
        (canonical::SessionInterrupt::NAME, method::<canonical::SessionInterrupt>),
        (canonical::SessionSteer::NAME, method::<canonical::SessionSteer>),
        (canonical::ApprovalRespond::NAME, method::<canonical::ApprovalRespond>),
        (canonical::ClarifyRespond::NAME, method::<canonical::ClarifyRespond>),
        (canonical::ClarifyLock::NAME, method::<canonical::ClarifyLock>),
        (legacy::ModelOptions::NAME, method::<legacy::ModelOptions>),
        (legacy::CommandsCatalog::NAME, method::<legacy::CommandsCatalog>),
        (legacy::CompleteSlash::NAME, method::<legacy::CompleteSlash>),
        (legacy::CompletePath::NAME, method::<legacy::CompletePath>),
        (canonical::ImageAttachBytes::NAME, method::<canonical::ImageAttachBytes>),
        (legacy::FileAttach::NAME, method::<legacy::FileAttach>),
        // Sent by the channel itself (not allowlisted): checked as envelopes only.
        (CHANNEL[0], |_, _| Vec::new()),
        (CHANNEL[1], |_, _| Vec::new()),
    ];
    table.into_iter().collect()
}

type EventCheck = fn(&EventFrame) -> Option<Result<Vec<String>, String>>;

fn event<E: EventKind>(frame: &EventFrame) -> Option<Result<Vec<String>, String>> {
    frame.payload_as::<E>().map(|parsed| {
        let typed = parsed.map_err(|e| format!("{}: {e}", E::TYPE))?;
        let mut lost = Vec::new();
        let payload = if frame.payload.is_null() { serde_json::json!({}) } else { frame.payload.clone() };
        lost_keys(&payload, &serde_json::to_value(&typed).map_err(|e| e.to_string())?, "", &mut lost);
        Ok(lost)
    })
}

fn ev<E: EventKind>() -> (&'static str, EventCheck) {
    (E::TYPE, event::<E>)
}

/// Allowlisted events no recorded flow produced for a GUI viewer: `message.interim` (only for
/// text the stream did not carry), `reasoning.available`, `tool.progress` and `session.title`
/// (the older `tui_gateway` path), `error` (a refused turn ends in `status.update` +
/// `message.complete`), `notice`, and `request.cancel` (server requests only).
const NOT_RECORDED: [&str; 7] =
    ["message.interim", "reasoning.available", "tool.progress", "session.title", "error", "notice", "request.cancel"];

/// Collections whose rows must be in the recording, so their row types are exercised:
/// `(method, pointer to the rows)`.
const ROWS: [(&str, &str); 6] = [
    ("session.list", "/sessions"),
    ("profiles.list", "/profiles"),
    ("session.events.since", "/events"),
    ("session.transcript", "/rows"),
    ("session.resume", "/messages"),
    ("complete.path", "/items"),
];

/// A result typed as an untagged union with an `Other` catch-all parses whatever arrives: it must
/// land in a known variant.
fn known_variant(name: &str, result: &Value) -> Option<String> {
    use hermes_wire::types::{CanonicalCorrectionResult, CanonicalSubmitResult};
    let other = match name {
        "prompt.submit" => {
            matches!(serde_json::from_value(result.clone()), Ok(CanonicalSubmitResult::Other(_)) | Err(_))
        }
        "session.steer" => {
            matches!(serde_json::from_value(result.clone()), Ok(CanonicalCorrectionResult::Other(_)) | Err(_))
        }
        _ => false,
    };
    other.then(|| format!("{name} result fell to Other: {result}"))
}

/// The events typed by hand (`hermes_wire::manual`), all of which the recording has.
fn manual_events() -> Vec<(&'static str, EventCheck)> {
    vec![
        ev::<manual::ApprovalRequest>(),
        ev::<manual::ApprovalSettled>(),
        ev::<manual::ClarifyRequest>(),
        ev::<manual::ClarifySettled>(),
        ev::<manual::SessionUpdated>(),
        ev::<manual::AgentStep>(),
    ]
}

/// The keys a hand-typed payload did not declare (they land in its `extra`): none may, in the
/// recordings, or a field name is wrong.
fn undeclared(frame: &EventFrame) -> Vec<String> {
    fn extra<E: EventKind>(frame: &EventFrame, keys: impl Fn(&E::Payload) -> Vec<String>) -> Vec<String> {
        frame.payload_as::<E>().and_then(Result::ok).map(|p| keys(&p)).unwrap_or_default()
    }
    let keys = |m: &std::collections::BTreeMap<String, Value>| m.keys().cloned().collect::<Vec<_>>();
    let mut out = extra::<manual::ApprovalRequest>(frame, |p| keys(&p.extra));
    out.extend(extra::<manual::ClarifyRequest>(frame, |p| keys(&p.extra)));
    out.extend(extra::<manual::ApprovalSettled>(frame, |p| keys(&p.extra)));
    out.extend(extra::<manual::ClarifySettled>(frame, |p| keys(&p.extra)));
    out.extend(extra::<manual::SessionUpdated>(frame, |p| keys(&p.extra)));
    out.extend(extra::<manual::AgentStep>(frame, |p| keys(&p.extra)));
    out
}

fn typed_events() -> Vec<(&'static str, EventCheck)> {
    vec![
        ev::<events::GatewayReady>(),
        ev::<events::MessageStart>(),
        ev::<events::MessageDelta>(),
        ev::<events::MessageInterim>(),
        ev::<events::MessageComplete>(),
        ev::<events::ReasoningDelta>(),
        ev::<events::ReasoningAvailable>(),
        ev::<events::ThinkingDelta>(),
        ev::<events::ToolStart>(),
        ev::<events::ToolProgress>(),
        ev::<events::ToolGenerating>(),
        ev::<events::ToolComplete>(),
        ev::<events::StatusUpdate>(),
        ev::<events::SessionInfo>(),
        ev::<events::SessionTitle>(),
        ev::<events::SessionUsage>(),
        ev::<events::SessionsChanged>(),
        ev::<events::TodoUpdated>(),
        ev::<events::Error>(),
        ev::<events::Notice>(),
        ev::<events::RequestCancel>(),
        ev::<events::AgentPrint>(),
    ]
}

#[test]
fn every_recorded_frame_parses_with_the_generated_types() {
    check_recording(RECORDED);
}

#[test]
fn every_frame_an_older_gateway_sent_still_parses() {
    check_recording(RECORDED_V0_23_4);
}

fn check_recording(text: &str) {
    let frames = frames_of(text);
    let checks = methods();
    let mut sent: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut problems = Vec::new();
    let (mut calls, mut results, mut typed) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut dropped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut rows: BTreeMap<&str, usize> = BTreeMap::new();
    let mut hand_typed: BTreeSet<&str> = BTreeSet::new();
    let mut unserved: BTreeSet<String> = BTreeSet::new();
    for (dir, frame) in &frames {
        assert_eq!(frame["jsonrpc"], "2.0");
        match (dir.as_str(), frame.get("method").and_then(Value::as_str)) {
            ("out", Some(name)) => {
                let id = frame["id"].to_string();
                assert!(frame["id"].is_u64() || frame["id"].is_string(), "every request carries an id");
                if UNSERVED.contains(&name) {
                    sent.insert(frame["id"].to_string(), (name.to_owned(), Value::Null));
                    continue;
                }
                let check = checks.get(name).unwrap_or_else(|| panic!("an unlisted request {name}"));
                problems.extend(check(frame.get("params"), None));
                calls.insert(name.to_owned());
                sent.insert(id, (name.to_owned(), frame.get("params").cloned().unwrap_or(Value::Null)));
            }
            ("in", Some("event")) => {
                let envelope: EventFrame = serde_json::from_value(frame["params"].clone()).expect("an envelope");
                let mut lost = Vec::new();
                lost_keys(&frame["params"], &serde_json::to_value(&envelope).expect("serializes"), "", &mut lost);
                assert!(lost.is_empty(), "{} envelope lost {lost:?}", envelope.kind);
                let stray = undeclared(&envelope);
                assert!(
                    stray.is_empty(),
                    "{} has keys its hand-typed payload does not declare: {stray:?}",
                    envelope.kind
                );
                for (name, check) in manual_events() {
                    match check(&envelope) {
                        Some(Ok(lost)) => {
                            assert!(lost.is_empty(), "{name} dropped {lost:?}");
                            hand_typed.insert(name);
                        }
                        Some(Err(e)) => problems.push(e),
                        None => {}
                    }
                }
                for (_, check) in typed_events() {
                    match check(&envelope) {
                        Some(Ok(lost)) => {
                            typed.insert(envelope.kind.clone());
                            if !lost.is_empty() {
                                dropped.entry(envelope.kind.clone()).or_default().extend(lost);
                            }
                        }
                        Some(Err(e)) => problems.push(e),
                        None => {}
                    }
                }
            }
            ("in", Some(other)) => panic!("a server request this recording has none of: {other}"),
            ("in", None) => {
                let id = frame["id"].to_string();
                let (name, params) = sent.get(&id).cloned().expect("a response to a sent request");
                if UNSERVED.contains(&name.as_str()) {
                    assert!(frame.get("error").is_some(), "{name} is served now: type it (allowlist) and use it");
                    unserved.insert(name);
                    continue;
                }
                if let Some(result) = frame.get("result") {
                    problems.extend(checks[name.as_str()](Some(&params), Some(result)));
                    problems.extend(known_variant(&name, result));
                    for (method, pointer) in ROWS {
                        if method == name {
                            let n = result.pointer(pointer).and_then(Value::as_array).map_or(0, Vec::len);
                            *rows.entry(method).or_default() += n;
                        }
                    }
                    if !CHANNEL.contains(&name.as_str()) {
                        results.insert(name);
                    }
                } else {
                    let error = &frame["error"];
                    assert!(error["code"].is_i64() && error["message"].is_string(), "{name}: {error}");
                }
            }
            (dir, method) => panic!("an unexpected frame ({dir}, {method:?})"),
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    // Event payloads are open (`xtask/src/contract.rs`): the typed view keeps the keys the
    // authority adds beyond the schema (`tool_call_id`, `admission_id`, ...).
    assert!(dropped.is_empty(), "a typed event view dropped {dropped:?}");

    let allowlisted_methods = checks.len() - CHANNEL.len();
    assert_eq!(results.len(), allowlisted_methods, "every allowlisted method answered: {results:?}");
    assert!(calls.contains(CHANNEL[0]));
    let pinned: BTreeSet<&str> = [
        "gateway.ready",
        "message.start",
        "message.delta",
        "message.complete",
        "reasoning.delta",
        "thinking.delta",
        "tool.start",
        "tool.generating",
        "tool.complete",
        "status.update",
        "session.info",
        "session.usage",
        "sessions.changed",
        "todo.updated",
        "agent.print",
    ]
    .into();
    assert_eq!(typed.iter().map(String::as_str).collect::<BTreeSet<_>>(), pinned, "allowlisted events recorded");
    let all: BTreeSet<&str> = typed_events().into_iter().map(|(name, _)| name).collect();
    let missing: BTreeSet<&str> = all.difference(&pinned).copied().collect();
    assert_eq!(missing, NOT_RECORDED.into(), "the allowlisted events still unrecorded");
    assert_eq!(unserved.len(), UNSERVED.len(), "every unserved method was asked and refused: {unserved:?}");
    let manual: BTreeSet<&str> = manual_events().into_iter().map(|(name, _)| name).collect();
    assert_eq!(hand_typed, manual, "every hand-typed event is in the recording and parses");
    for (method, _) in ROWS {
        assert!(rows.get(method).copied().unwrap_or(0) > 0, "{method} was recorded without rows: {rows:?}");
    }
}

#[test]
fn one_malformed_row_is_set_aside_not_the_whole_list() {
    use hermes_wire::types::{CanonicalListResult, CanonicalSessionListRow};
    // A recorded `session.list` with rows, then the same with one row missing a required field.
    let frames = frames();
    let ids: BTreeSet<String> = frames
        .iter()
        .filter(|(d, f)| d == "out" && f["method"] == "session.list")
        .map(|(_, f)| f["id"].to_string())
        .collect();
    let result = frames
        .iter()
        .filter(|(d, f)| d == "in" && ids.contains(&f["id"].to_string()))
        .filter_map(|(_, f)| f.get("result"))
        .find(|r| r["sessions"].as_array().is_some_and(|s| !s.is_empty()))
        .expect("a session.list with rows")
        .clone();
    let all = hermes_wire::rows::<CanonicalSessionListRow>(&result, "/sessions");
    assert!(all.rejected.is_empty(), "{:?}", all.rejected);
    serde_json::from_value::<CanonicalListResult>(result.clone()).expect("the recorded list parses whole");
    let mut broken = result.clone();
    broken["sessions"][0].as_object_mut().expect("a row").remove("session_id");
    assert!(serde_json::from_value::<CanonicalListResult>(broken.clone()).is_err(), "strict as a whole");
    let read = hermes_wire::rows::<CanonicalSessionListRow>(&broken, "/sessions");
    assert_eq!(read.rows.len(), all.rows.len() - 1, "every other row is kept");
    assert_eq!(read.rejected.len(), 1);
    assert_eq!(read.rejected[0].0, 0, "the malformed row, for the log");
}

#[test]
fn a_replay_gap_payload_parses_as_gateway_events_ts_types_it() {
    let frame: EventFrame = serde_json::from_value(serde_json::json!({
        "type": "session.replay_gap", "session_id": "s1",
        "payload": {"latest_seq": 41, "replay_epoch": "e2"}
    }))
    .expect("an envelope");
    let gap = frame.payload_as::<manual::SessionReplayGap>().expect("a gap").expect("parses");
    assert_eq!((gap.latest_seq, gap.replay_epoch.as_deref()), (Some(41), Some("e2")));
    assert!(gap.extra.is_empty());
    // The gateway may send it with no payload at all.
    let bare: EventFrame =
        serde_json::from_value(serde_json::json!({"type": "session.replay_gap", "session_id": "s1"}))
            .expect("envelope");
    assert_eq!(bare.payload_as::<manual::SessionReplayGap>().expect("a gap").expect("parses"), Default::default());
}
