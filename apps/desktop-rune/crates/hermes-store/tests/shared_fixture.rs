//! The third normalizer: Electron's `connection-registry.ts` and its Python twin normalize
//! `tests/fixtures/gateway_connections/normalize_cases.json` to the recorded output; so must this
//! crate, or a store one writer saved would read differently in another.

use hermes_store::{StoreError, connection, registry};
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("../../../../../tests/fixtures/gateway_connections/normalize_cases.json");

fn cases() -> Value {
    serde_json::from_str(FIXTURE).expect("fixture parses")
}

#[test]
fn registries_normalize_like_typescript_and_python() {
    let cases = cases();
    for (name, raw) in cases["inputs"].as_object().expect("inputs") {
        let got = registry::normalize(Some(raw));
        assert_eq!(got, cases["expected"][name], "case {name}");
    }
}

#[test]
fn saves_validate_like_typescript_and_python() {
    let cases = cases();
    let reg = registry::normalize(Some(&cases["saveRegistry"]));
    let saves = cases["saves"].as_array().expect("saves");
    let expected = cases["expectedSaves"].as_array().expect("expectedSaves");
    assert_eq!(saves.len(), expected.len());
    for (payload, want) in saves.iter().zip(expected) {
        let data = payload.as_object().expect("payload object");
        let existing = data
            .get("id")
            .filter(|id| !hermes_store::js::falsy(Some(id)))
            .and_then(|id| registry::connections(&reg).iter().find(|c| &c["id"] == id));
        let got = match connection::merge_input(data, existing).and_then(|d| connection::normalize_input(&d, &reg)) {
            Ok(entry) => json!({"entry": entry}),
            Err(StoreError::Duplicate { message, .. } | StoreError::Invalid(message)) => json!({"error": message}),
            Err(other) => json!({"error": other.to_string()}),
        };
        assert_eq!(&got, want, "payload {payload}");
    }
}
