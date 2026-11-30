//! The shared control-socket vectors (`apps/shared/src/node/control-socket.vectors.json`), replayed
//! against this client: every request it builds is the vector's line, and every reply means the
//! vector's outcome. The live half (the same lines over a real socket to the gateway's own handler)
//! is `platform/native/tests/control.rs`.

use super::*;

const VECTORS: &str = include_str!("../../../../../shared/src/node/control-socket.vectors.json");

/// Placeholder values for a layout like the Python test's.
fn names() -> Vec<(&'static str, Value)> {
    vec![
        ("$OTHER_INSTANCE", json!("instance-before-restart")),
        ("$INSTANCE", json!("instance-now")),
        ("$BOOT_SHA", json!("1111111111111111111111111111111111111111")),
        ("$FOREIGN", json!("/t/elsewhere")),
        ("$HOME", json!("/t/solo")),
        ("$ROOT", json!("/t/mux/.hermes")),
        ("$SEC", json!("/t/mux/.hermes/profiles/work")),
        // Reply-side wildcards, given concrete values a server could send.
        ("$TICKET", json!("tk-0123456789abcdef0123456789abcdef0123456")),
        ("$INSTALL_SHA", json!("2222222222222222222222222222222222222222")),
        ("$VERBS", json!(["identify", "session-ticket"])),
    ]
}

/// The vector value with every placeholder filled (whole-value ones keep their JSON type).
fn fill(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let names = names();
            if let Some((_, whole)) = names.iter().find(|(n, _)| n == s) {
                return whole.clone();
            }
            let mut out = s.clone();
            let mut sorted = names.clone();
            sorted.sort_by_key(|(n, _)| std::cmp::Reverse(n.len()));
            for (name, value) in sorted {
                if let Some(text) = value.as_str() {
                    out = out.replace(name, text);
                }
            }
            json!(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(fill).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), fill(v))).collect()),
        other => other.clone(),
    }
}

/// The request this client would send for the vector: its builder arguments when given, else
/// the vector's own request read back (only the public verbs).
fn request_of(vector: &Value) -> Option<ControlRequest> {
    let args = vector["client"].get("builds_request").map(fill);
    let (verb, params) = match &args {
        Some(a) => (a["verb"].as_str()?.to_owned(), a.clone()),
        None => {
            let r = fill(vector.get("request")?);
            (r["verb"].as_str()?.to_owned(), r.get("params")?.clone())
        }
    };
    let s = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_owned);
    match verb.as_str() {
        "resolve-profile" => ControlRequest::resolve_profile(&s("home")?).ok(),
        "session-ticket" => Some(ControlRequest::SessionTicket {
            profile_id: s("profile_id")?,
            instance_id: s("instance_id")?,
            refuse_restart_wait: params.get("refuse_restart_wait").and_then(Value::as_bool) == Some(true)
                || params.get("restart_wait").and_then(Value::as_str) == Some("refuse"),
        }),
        _ => None,
    }
}

fn vectors() -> Vec<Value> {
    let doc: Value = serde_json::from_str(VECTORS).expect("vectors");
    assert_eq!(doc["format"], 1);
    doc["vectors"].as_array().expect("vectors").clone()
}

#[test]
fn every_request_this_client_builds_is_the_vectors_line() {
    let mut built = 0;
    for vector in vectors() {
        if vector["client"].get("builds_request").is_none() {
            continue;
        }
        let request = request_of(&vector).expect("a builder for a public verb");
        let expected = fill(&vector["request"]);
        let id = expected["id"].as_u64().expect("numeric id");
        assert_eq!(request.to_value(id), expected, "{}", vector["name"]);
        let line = request.to_line(id);
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1 && line.len() <= REQUEST_MAX);
        built += 1;
    }
    assert_eq!(built, 6, "every vector with a builder");
}

#[test]
fn every_reply_means_the_vectors_outcome() {
    let mut classified = 0;
    for vector in vectors() {
        let Some(outcome) = vector["client"].get("outcome").and_then(Value::as_str) else { continue };
        let request = request_of(&vector).expect("a request for every vector with an outcome");
        let mut reply = fill(&vector["reply"]);
        // `error_prefix` stands for a server-made message starting so.
        if let Some(prefix) = reply.as_object_mut().and_then(|r| r.remove("error_prefix")) {
            reply["error"] = json!(format!("{} (detail)", prefix.as_str().unwrap_or_default()));
        }
        let id = reply["id"].as_u64().expect("numeric id");
        let got = classify(&request, id, &reply);
        assert_eq!(got.label(), outcome, "{}: {got:?}", vector["name"]);
        if let Outcome::Grant { ticket, .. } = &got {
            assert!(!format!("{got:?}").contains(&ticket.0), "a ticket never prints");
        }
        classified += 1;
    }
    assert_eq!(classified, 20, "every vector with a client outcome");
}

#[test]
fn the_vectors_this_client_never_builds_are_refused_by_the_server() {
    // The rest pin the server's envelope checks: no request this client builds looks like them,
    // and any such reply is a refusal to this client.
    let mut rest = 0;
    for vector in vectors() {
        if vector["client"].is_object() {
            continue;
        }
        rest += 1;
        assert_eq!(vector["reply"]["ok"], false, "{}", vector["name"]);
        if let Some(request) = request_of(&vector) {
            let id = vector["reply"]["id"].as_u64().unwrap_or(1);
            let built = request.to_value(id);
            assert_ne!(Some(&built), vector.get("request").map(fill).as_ref(), "{}", vector["name"]);
            // Had this client sent it, the reply would be a refusal (or not its reply at all).
            let mut reply = fill(&vector["reply"]);
            if let Some(prefix) = reply.as_object_mut().and_then(|r| r.remove("error_prefix")) {
                reply["error"] = json!(format!("{} (detail)", prefix.as_str().unwrap_or_default()));
            }
            let got = classify(&request, id, &reply);
            assert!(matches!(got, Outcome::Refused(_) | Outcome::Invalid(_)), "{}: {got:?}", vector["name"]);
        }
    }
    assert_eq!(rest, 13);
}

#[test]
fn a_home_the_server_would_refuse_is_never_sent() {
    for home in ["", "/", "relative", "/a//b", "/a/./b", "/a/../b", "/a/", "/a\0b"] {
        assert!(ControlRequest::resolve_profile(home).is_err(), "{home:?}");
    }
    assert!(ControlRequest::resolve_profile(&format!("/{}", "a".repeat(4095))).is_ok());
    assert!(ControlRequest::resolve_profile(&format!("/{}", "a".repeat(4096))).is_err());
}

#[test]
fn a_reply_to_another_request_is_never_believed() {
    let request =
        ControlRequest::SessionTicket { profile_id: "/p".into(), instance_id: "i".into(), refuse_restart_wait: false };
    let reply = |id: u64, profile: &str| {
        json!({"ok": true, "protocol": 1, "id": id, "result": {"ticket": "t", "expires_in_seconds": 30,
            "instance_id": "i", "profile_id": profile, "runtime_protocol": 1}})
    };
    assert_eq!(classify(&request, 1, &reply(1, "/p")).label(), "grant");
    assert!(matches!(classify(&request, 1, &reply(2, "/p")), Outcome::Invalid(_)));
    assert!(matches!(classify(&request, 1, &reply(1, "/other")), Outcome::Invalid(_)));
}
