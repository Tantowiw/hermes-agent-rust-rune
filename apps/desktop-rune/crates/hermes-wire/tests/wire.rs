//! Behaviour of the generated wire types, against hand-written frames that follow the OpenRPC
//! schemas and against frames recorded from a real session authority
//! (`apps/desktop/src/lib/execution-authority.frames.json`, captured by
//! `tests/gateway/fixtures/execution_frames_capture.py`).

use hermes_wire::types::{
    ApprovalChoice, CanonicalListParams, CanonicalListParamsScope, CanonicalListResult, CanonicalListResultScope,
    CanonicalSubmitResult, MessageDeltaPayload,
};
use hermes_wire::{EventFrame, EventKind, Method, canonical, events, legacy, server_requests};
use serde_json::{Value, json};

/// Every key of `original` is in `reserialized`, recursively (values may gain defaults). An
/// optional key the server sent as `null` may come back absent: for the gateway both mean unset.
fn keys_kept(original: &Value, reserialized: &Value, path: &str, lost: &mut Vec<String>) {
    match (original, reserialized) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in a {
                match b.get(k) {
                    Some(w) => keys_kept(v, w, &format!("{path}.{k}"), lost),
                    None if v.is_null() => {}
                    None => lost.push(format!("{path}.{k}")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (v, w)) in a.iter().zip(b).enumerate() {
                keys_kept(v, w, &format!("{path}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

fn recorded_frames() -> Vec<Value> {
    // Embedded at compile time: the core crates do no file IO, tests included.
    let text = include_str!("../../../../desktop/src/lib/execution-authority.frames.json");
    let doc: Value = serde_json::from_str(text).expect("valid JSON");
    let mut frames = Vec::new();
    for epoch in ["epoch1", "epoch2"] {
        for list in doc[epoch].as_object().into_iter().flat_map(|o| o.values()).filter_map(Value::as_array) {
            frames.extend(list.iter().cloned());
        }
    }
    frames
}

#[test]
fn recorded_frames_parse_and_lose_nothing() {
    let frames = recorded_frames();
    assert!(frames.len() >= 10, "fixture shrank: {}", frames.len());
    let mut typed = 0;
    for frame in &frames {
        let params = &frame["params"];
        let event: EventFrame = serde_json::from_value(params.clone()).expect("every frame has an envelope");

        // The envelope keeps every key, payload included.
        let mut lost = Vec::new();
        keys_kept(params, &serde_json::to_value(&event).expect("serializes"), "params", &mut lost);
        assert!(lost.is_empty(), "{} envelope lost {lost:?}", event.kind);

        // Typed payloads parse; open models (session.info) also keep undeclared keys.
        if let Some(parsed) = event.payload_as::<events::SessionInfo>() {
            let info = parsed.expect("session.info payload parses");
            let mut lost = Vec::new();
            keys_kept(&event.payload, &serde_json::to_value(&info).expect("serializes"), "payload", &mut lost);
            assert!(lost.is_empty(), "session.info payload lost {lost:?}");
            assert!(info.extra.contains_key("revision"), "the CAS revision reaches the client");
            typed += 1;
        }
        if let Some(parsed) = event.payload_as::<events::MessageStart>() {
            parsed.expect("message.start payload parses");
            typed += 1;
        }
        if let Some(parsed) = event.payload_as::<events::MessageComplete>() {
            // A schema the authority extends (admission_id, content, outcome): event payloads are
            // open, so the typed view keeps those keys too, as the raw envelope does.
            let complete = parsed.expect("message.complete payload parses");
            assert!(event.payload.get("admission_id").is_some());
            assert!(complete.extra.contains_key("admission_id"), "{complete:?}");
            typed += 1;
        }
    }
    assert!(typed >= 10, "only {typed} frames were checked against a typed payload");
}

#[test]
fn an_absent_payload_reads_as_empty() {
    let frame: EventFrame =
        serde_json::from_value(json!({"type": "message.start", "session_id": "s"})).expect("parses");
    assert!(frame.payload.is_null());
    assert!(frame.payload_as::<events::MessageStart>().expect("is message.start").is_ok());
    assert!(frame.payload_as::<events::MessageDelta>().is_none(), "a different type is not parsed");
}

#[test]
fn optional_params_are_omitted_so_the_gateway_applies_its_defaults() {
    // The contracts forbid unknown keys (`contracts/base.py`), and an omitted key takes the
    // server's default: an all-None params struct must serialize to `{}`.
    assert_eq!(serde_json::to_value(CanonicalListParams::default()).ok(), Some(json!({})));
    let some = CanonicalListParams { query: Some("deploy".into()), limit: Some(50), ..Default::default() };
    assert_eq!(serde_json::to_value(some).ok(), Some(json!({"query": "deploy", "limit": 50})));
    assert_eq!(serde_json::to_value(hermes_wire::Empty {}).ok(), Some(json!({})));
}

fn list_result() -> Value {
    json!({
        "sessions": [{
            "session_id": "s1", "id": "s1", "title": "Deploy", "source": "gui",
            "started_at": 1764460800.5, "message_count": 12, "running": false,
            "model": "claude-opus-5-5"
        }],
        "scope": "live",
        "next_cursor": null
    })
}

#[test]
fn closed_results_tolerate_fields_a_newer_gateway_adds() {
    let mut frame = list_result();
    frame["sessions"][0]["a_field_from_a_newer_gateway"] = json!([1, 2, 3]);
    let parsed: CanonicalListResult = serde_json::from_value(frame).expect("parses");
    assert_eq!(parsed.sessions[0].message_count, 12);
    assert_eq!(parsed.scope, CanonicalListResultScope::Live);
}

#[test]
fn results_round_trip_without_losing_keys() {
    let original = list_result();
    let parsed: CanonicalListResult = serde_json::from_value(original.clone()).expect("parses");
    let mut lost = Vec::new();
    keys_kept(&original, &serde_json::to_value(&parsed).expect("serializes"), "result", &mut lost);
    assert!(lost.is_empty(), "lost {lost:?}");
}

#[test]
fn unknown_enum_values_are_kept_and_sent_back_verbatim() {
    let mut frame = list_result();
    frame["scope"] = json!("archived");
    let parsed: CanonicalListResult = serde_json::from_value(frame).expect("parses");
    assert_eq!(parsed.scope, CanonicalListResultScope::Unrecognized("archived".into()));

    // A choice the server offered that this client does not know goes back unchanged.
    let choice: ApprovalChoice = serde_json::from_value(json!("always_for_tool")).expect("parses");
    assert_eq!(serde_json::to_value(&choice).ok(), Some(json!("always_for_tool")));
    // Known values still map to their variants and serialize to their wire names.
    let known: CanonicalListParamsScope = serde_json::from_value(json!("stored")).expect("parses");
    assert_eq!(known, CanonicalListParamsScope::Stored);
    assert_eq!(serde_json::to_value(&known).ok(), Some(json!("stored")));
}

#[test]
fn required_nullable_fields_are_sent_as_null() {
    let receipt = json!({
        "admission_id": "adm-1", "ref": {"profile_id": "/home/u/.hermes", "session_id": "s1"},
        "sequence": 7, "status": "queued", "outcome": null, "authority_epoch": 3, "execution_generation": null
    });
    let parsed: CanonicalSubmitResult = serde_json::from_value(receipt).expect("parses");
    let back = serde_json::to_value(&parsed).expect("serializes");
    assert_eq!(back["outcome"], Value::Null);
    assert_eq!(back["execution_generation"], Value::Null);
    assert!(back.get("execution_generation").is_some(), "required keys are present even when null");
}

#[test]
fn any_of_results_pick_the_most_specific_shape() {
    let receipt = json!({
        "admission_id": "adm-1", "ref": {"profile_id": "/home/u/.hermes", "session_id": "s1"},
        "sequence": 7, "status": "queued", "outcome": null, "authority_epoch": 3, "execution_generation": 9
    });
    let parsed: CanonicalSubmitResult = serde_json::from_value(receipt).expect("parses");
    assert!(matches!(parsed, CanonicalSubmitResult::AdmissionStatus(ref a) if a.admission_id == "adm-1"), "{parsed:?}");

    let stopped: CanonicalSubmitResult = serde_json::from_value(json!({"voice_stopped": true})).expect("parses");
    assert!(matches!(stopped, CanonicalSubmitResult::CanonicalVoiceStopped(_)), "{stopped:?}");

    // A near-miss receipt (null sequence) does not fail the call; it lands in Other, raw.
    let near = json!({"admission_id": "a", "ref": {"profile_id": "p", "session_id": "s"}, "sequence": null,
        "status": "queued", "outcome": null, "authority_epoch": 1, "execution_generation": null});
    let parsed: CanonicalSubmitResult = serde_json::from_value(near).expect("parses");
    assert!(matches!(parsed, CanonicalSubmitResult::Other(_)), "{parsed:?}");
}

#[test]
fn event_payloads_parse() {
    let p: MessageDeltaPayload =
        serde_json::from_value(json!({"text": "Hal", "turn_id": "t1", "segment": 0})).expect("parses");
    assert_eq!(p.text.as_deref(), Some("Hal"));
    assert_eq!(<events::MessageDelta as EventKind>::TYPE, "message.delta");
}

#[test]
fn server_request_results_round_trip() {
    type Result = <server_requests::Approval as Method>::Result;
    let original = json!({"choice": "once"});
    let parsed: Result = serde_json::from_value(original.clone()).expect("parses");
    let mut lost = Vec::new();
    keys_kept(&original, &serde_json::to_value(&parsed).expect("serializes"), "result", &mut lost);
    assert!(lost.is_empty(), "lost {lost:?}");
}

#[test]
fn descriptors_name_their_wire_methods() {
    assert_eq!(<canonical::SessionList as Method>::NAME, "session.list");
    assert_eq!(<canonical::PromptSubmit as Method>::NAME, "prompt.submit");
    assert_eq!(<legacy::ModelOptions as Method>::NAME, "model.options");
    assert_eq!(<server_requests::Approval as Method>::NAME, "approval");
    let params = std::any::type_name::<<canonical::SessionList as Method>::Params>();
    assert!(params.ends_with("types::CanonicalListParams"), "{params}");
}

#[test]
fn a_password_a_vault_secret_and_an_api_key_never_print() {
    use hermes_wire::types::{McpServersAddParams, McpServersSetApiKeyParams, VaultAddParams, VaultUnlockParams};
    let unlock: VaultUnlockParams =
        serde_json::from_value(serde_json::json!({"name": "v", "password": "MASTER-PW-123"})).expect("params");
    let add: VaultAddParams =
        serde_json::from_value(serde_json::json!({"label": "x", "secret": {"password": "SECRET-456"}}))
            .expect("params");
    let key: McpServersSetApiKeyParams =
        serde_json::from_value(serde_json::json!({"name": "m", "value": "sk-KEY-789"})).expect("params");
    let bearer: McpServersAddParams =
        serde_json::from_value(serde_json::json!({"name": "m", "bearer_token": "BEARER-000"})).expect("params");
    for printed in [format!("{unlock:?}"), format!("{add:?}"), format!("{key:?}"), format!("{bearer:?}")] {
        for secret in ["MASTER-PW-123", "SECRET-456", "sk-KEY-789", "BEARER-000"] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }
    // What is not a secret still prints, and the value still goes on the wire.
    assert!(format!("{key:?}").contains("name: \"m\""));
    assert_eq!(serde_json::to_value(&key).expect("serializes")["value"], "sk-KEY-789");
}
