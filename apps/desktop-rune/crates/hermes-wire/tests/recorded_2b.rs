//! Fase 2b's recording: the families the settings, onboarding, capabilities, projects and session
//! pages build on, answered by a real, isolated gateway (`tests/fixtures/recorded-2b.json`, written
//! by `cargo xtask record-fixtures --part 2b`), and the HTTP API answers those pages read
//! (`recorded-rest.json`).
//!
//! What it proves: every request the recorder sent and every result the gateway answered for an
//! allowlisted method parses with the generated types and loses no key; the collections a page
//! lists parse row by row (`hermes_wire::rows`), so one malformed row is set aside instead of
//! failing the list. What it pins so a change is noticed: the methods the recorder deliberately
//! never calls ([`NOT_RECORDED`]: they need a password, a credential or a flow that opens a
//! browser, which the prompts that build their cards record), and the legacy names the session authority does not serve
//! ([`UNSERVED`]: branch, compress and workspace are `session.mutate` operations there).
//!
//! The events and server requests of these prompts are typed from the catalog. Two events the
//! recorded flows produce (`projects.changed`, `skills.changed`) are parsed here; the others
//! (`subagent.*`, `onboarding.ended`, `setup.ready`) and the server requests (`setup_beat`,
//! `vault.*`) need a delegation, an onboarding run or a vault card, so their live path is what the
//! prompts that render them must prove ([`NOT_RECORDED_EVENTS`], [`NOT_RECORDED_REQUESTS`]).
//!
//! Schema policy for what these parse into (decided here, stated in `hermes_wire`'s docs): required
//! means required, so a typed parse of a result missing a required key fails as the schema says;
//! the call's answer stays raw JSON until then, so a page can show "unexpected answer" with the
//! gateway's own text instead of nothing; a collection is read row by row.

use hermes_wire::{EventFrame, EventKind, Method, canonical, events, legacy};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const RECORDED: &str = include_str!("fixtures/recorded-2b.json");
const RECORDED_REST: &str = include_str!("fixtures/recorded-rest.json");

/// Allowlisted methods the recorder never calls, and why.
const NOT_RECORDED: [(&str, &str); 13] = [
    ("onboarding.start", "starts an onboarding turn (a session with the model): Prompt 7"),
    ("onboarding.skip", "needs an onboarding session: Prompt 7"),
    ("onboarding.set_run", "writes the onboarding run state: Prompt 7"),
    ("vault.add", "takes a secret: the vault card of Prompt 6 records it with a throwaway vault"),
    ("vault.remove", "needs an entry: Prompt 6"),
    ("vault.unlock", "takes a password, which no automation here provides: Prompt 6"),
    ("vault.source.set", "toggles a source of the user's vault: Prompt 6"),
    ("vault.preview.fill", "needs a browser preview: Fase 6"),
    ("mcp.servers.set_api_key", "takes an API key: Prompt 6"),
    ("mcp.servers.oauth.start", "needs an OAuth server that asks for a browser: Prompt 6"),
    ("mcp.servers.oauth.poll", "the same flow: Prompt 6"),
    ("mcp.servers.oauth.callback", "the same flow: Prompt 6"),
    ("mcp.servers.oauth.cancel", "the same flow: Prompt 6"),
];

/// Typed events of these prompts that the recording does hold, and must parse.
const RECORDED_EVENTS: [&str; 2] = ["projects.changed", "skills.changed"];

/// Typed events no recorded flow produces (and what would).
const NOT_RECORDED_EVENTS: [&str; 8] = [
    "subagent.start",
    "subagent.progress",
    "subagent.thinking",
    "subagent.tool",
    "subagent.complete",
    "subagent.spawn_requested",
    "onboarding.ended",
    "setup.ready",
];

/// Typed server requests no recorded flow produces: a card of the prompt that renders each.
const NOT_RECORDED_REQUESTS: [&str; 4] = ["setup_beat", "vault.unlock_prompt", "vault.save_login", "vault.code"];

/// Legacy names the session authority answers `-32601` (they are `session.mutate` operations).
const UNSERVED: [&str; 5] =
    ["session.branch", "session.branch_whole", "session.compress", "session.cwd.set", "session.workspace.move"];

/// Collections the recording must hold rows of: `(method, pointer to the rows)`.
const ROWS: [(&str, &str); 5] = [
    ("projects.list", "/projects"),
    ("projects.tree", "/projects"),
    ("mcp.catalog", "/servers"),
    ("mcp.servers.list", "/servers"),
    ("toolsets.list", "/toolsets"),
];

fn frames() -> Vec<(String, Value)> {
    let doc: Value = serde_json::from_str(RECORDED).expect("the recording is JSON");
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
        // The shape of a value survives too: an object read as null, a number as a string.
        (a, b) if kind(a) != kind(b) => lost.push(format!("{path}: {} became {}", kind(a), kind(b))),
        _ => {}
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn parse<T: serde::Serialize + serde::de::DeserializeOwned>(value: &Value) -> Result<Vec<String>, String> {
    let typed: T = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    let mut lost = Vec::new();
    lost_keys(value, &serde_json::to_value(&typed).map_err(|e| e.to_string())?, "", &mut lost);
    Ok(lost)
}

type Check = fn(Option<&Value>, Option<&Value>) -> Vec<String>;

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
            Ok(lost) if !lost.is_empty() => problems.push(format!("{} result lost {lost:?}", M::NAME)),
            Ok(_) => {}
        }
    }
    problems
}

/// Methods the recorder asked that earlier recordings and the channel already cover.
const EARLIER: [&str; 6] = [
    "client.capabilities",
    "gateway.ping",
    "runtime.describe",
    "session.create",
    "session.transcript",
    "prompt.submit",
];

fn methods() -> BTreeMap<&'static str, Check> {
    let table: Vec<(&str, Check)> = vec![
        (legacy::OnboardingState::NAME, method::<legacy::OnboardingState>),
        (legacy::OnboardingStart::NAME, method::<legacy::OnboardingStart>),
        (legacy::OnboardingSkip::NAME, method::<legacy::OnboardingSkip>),
        (legacy::OnboardingSetRun::NAME, method::<legacy::OnboardingSetRun>),
        (legacy::SetupStatus::NAME, method::<legacy::SetupStatus>),
        (legacy::SetupRuntimeCheck::NAME, method::<legacy::SetupRuntimeCheck>),
        (legacy::ProfilesDescribe::NAME, method::<legacy::ProfilesDescribe>),
        (legacy::ProfilesConfigure::NAME, method::<legacy::ProfilesConfigure>),
        (legacy::ProfilesCreate::NAME, method::<legacy::ProfilesCreate>),
        (legacy::VaultList::NAME, method::<legacy::VaultList>),
        (legacy::VaultAdd::NAME, method::<legacy::VaultAdd>),
        (legacy::VaultRemove::NAME, method::<legacy::VaultRemove>),
        (legacy::VaultLock::NAME, method::<legacy::VaultLock>),
        (legacy::VaultUnlock::NAME, method::<legacy::VaultUnlock>),
        (legacy::VaultSources::NAME, method::<legacy::VaultSources>),
        (legacy::VaultSourceSet::NAME, method::<legacy::VaultSourceSet>),
        (legacy::VaultPreviewFill::NAME, method::<legacy::VaultPreviewFill>),
        (legacy::SkillsManage::NAME, method::<legacy::SkillsManage>),
        (legacy::SkillsReload::NAME, method::<legacy::SkillsReload>),
        (legacy::ToolsetsList::NAME, method::<legacy::ToolsetsList>),
        (legacy::ToolsList::NAME, method::<legacy::ToolsList>),
        (legacy::ToolsShow::NAME, method::<legacy::ToolsShow>),
        (legacy::ToolsConfigure::NAME, method::<legacy::ToolsConfigure>),
        (legacy::McpCatalog::NAME, method::<legacy::McpCatalog>),
        (legacy::McpServersList::NAME, method::<legacy::McpServersList>),
        (legacy::McpServersAdd::NAME, method::<legacy::McpServersAdd>),
        (legacy::McpServersRemove::NAME, method::<legacy::McpServersRemove>),
        (legacy::McpServersTest::NAME, method::<legacy::McpServersTest>),
        (legacy::McpServersStatus::NAME, method::<legacy::McpServersStatus>),
        (legacy::McpServersSetApiKey::NAME, method::<legacy::McpServersSetApiKey>),
        (legacy::McpServersOauthStart::NAME, method::<legacy::McpServersOauthStart>),
        (legacy::McpServersOauthPoll::NAME, method::<legacy::McpServersOauthPoll>),
        (legacy::McpServersOauthCallback::NAME, method::<legacy::McpServersOauthCallback>),
        (legacy::McpServersOauthCancel::NAME, method::<legacy::McpServersOauthCancel>),
        (legacy::ProjectsList::NAME, method::<legacy::ProjectsList>),
        (legacy::ProjectsGet::NAME, method::<legacy::ProjectsGet>),
        (legacy::ProjectsCreate::NAME, method::<legacy::ProjectsCreate>),
        (legacy::ProjectsUpdate::NAME, method::<legacy::ProjectsUpdate>),
        (legacy::ProjectsDelete::NAME, method::<legacy::ProjectsDelete>),
        (legacy::ProjectsArchive::NAME, method::<legacy::ProjectsArchive>),
        (legacy::ProjectsSetActive::NAME, method::<legacy::ProjectsSetActive>),
        (legacy::ProjectsSetPrimary::NAME, method::<legacy::ProjectsSetPrimary>),
        (legacy::ProjectsAddFolder::NAME, method::<legacy::ProjectsAddFolder>),
        (legacy::ProjectsRemoveFolder::NAME, method::<legacy::ProjectsRemoveFolder>),
        (legacy::ProjectsTree::NAME, method::<legacy::ProjectsTree>),
        (legacy::ProjectsForCwd::NAME, method::<legacy::ProjectsForCwd>),
        (legacy::ProjectsProjectSessions::NAME, method::<legacy::ProjectsProjectSessions>),
        (legacy::ProjectsDiscoverRepos::NAME, method::<legacy::ProjectsDiscoverRepos>),
        (legacy::ProjectsRecordRepos::NAME, method::<legacy::ProjectsRecordRepos>),
        (legacy::ProjectFacts::NAME, method::<legacy::ProjectFacts>),
        (legacy::SubagentList::NAME, method::<legacy::SubagentList>),
        (legacy::SubagentRoster::NAME, method::<legacy::SubagentRoster>),
        (legacy::SubagentTail::NAME, method::<legacy::SubagentTail>),
        (legacy::SubagentSteer::NAME, method::<legacy::SubagentSteer>),
        (legacy::SubagentInterrupt::NAME, method::<legacy::SubagentInterrupt>),
        (legacy::UsageBars::NAME, method::<legacy::UsageBars>),
        (legacy::InsightsGet::NAME, method::<legacy::InsightsGet>),
        (legacy::SessionContextBreakdown::NAME, method::<legacy::SessionContextBreakdown>),
        (canonical::SessionAccountUsage::NAME, method::<canonical::SessionAccountUsage>),
        // Typed in Fase 1 and 2a; the recorder uses them as the flows' own steps.
        (canonical::SessionResume::NAME, method::<canonical::SessionResume>),
        (canonical::SessionMutate::NAME, method::<canonical::SessionMutate>),
        (canonical::SessionInfo::NAME, method::<canonical::SessionInfo>),
        (canonical::SessionCreate::NAME, method::<canonical::SessionCreate>),
        (canonical::SessionTranscript::NAME, method::<canonical::SessionTranscript>),
        (canonical::PromptSubmit::NAME, method::<canonical::PromptSubmit>),
        (canonical::RuntimeDescribe::NAME, method::<canonical::RuntimeDescribe>),
        // The channel's own.
        ("client.capabilities", |_, _| Vec::new()),
        ("gateway.ping", |_, _| Vec::new()),
    ];
    table.into_iter().collect()
}

/// The 2b methods (the table above without the steps and the channel's own).
fn methods_2b() -> BTreeSet<&'static str> {
    let steps: BTreeSet<&str> = [
        "session.resume",
        "session.mutate",
        "session.info",
        "session.create",
        "session.transcript",
        "prompt.submit",
        "runtime.describe",
        "client.capabilities",
        "gateway.ping",
    ]
    .into();
    methods().keys().copied().filter(|m| !steps.contains(m)).collect()
}

#[test]
fn every_recorded_request_and_answer_parses_with_the_generated_types() {
    let checks = methods();
    let mut sent: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let (mut answered, mut failed, mut unserved) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut problems, mut events_seen) = (Vec::new(), BTreeSet::new());
    for (dir, frame) in frames() {
        match (dir.as_str(), frame.get("method").and_then(Value::as_str)) {
            ("out", Some(name)) => {
                let id = frame["id"].to_string();
                if UNSERVED.contains(&name) {
                    sent.insert(id, (name.to_owned(), Value::Null));
                    continue;
                }
                let check = checks.get(name).unwrap_or_else(|| panic!("an unlisted request {name}"));
                problems.extend(check(frame.get("params"), None));
                sent.insert(id, (name.to_owned(), frame.get("params").cloned().unwrap_or(Value::Null)));
            }
            ("in", Some("event")) => {
                let envelope: EventFrame = serde_json::from_value(frame["params"].clone()).expect("an envelope");
                let mut lost = Vec::new();
                lost_keys(&frame["params"], &serde_json::to_value(&envelope).expect("serializes"), "", &mut lost);
                assert!(lost.is_empty(), "{} envelope lost {lost:?}", envelope.kind);
                for (name, check) in typed_events() {
                    match check(&envelope) {
                        Some(Ok(lost)) => {
                            assert!(lost.is_empty(), "{name} dropped {lost:?}");
                            events_seen.insert(name);
                        }
                        Some(Err(e)) => problems.push(e),
                        None => {}
                    }
                }
            }
            ("in", Some(other)) => panic!("a server request this recording has none of: {other}"),
            ("in", None) => {
                let (name, params) = sent.get(&frame["id"].to_string()).cloned().expect("a response to a request");
                if UNSERVED.contains(&name.as_str()) {
                    assert_eq!(frame["error"]["code"], -32601, "{name} is served now: type it and use it");
                    unserved.insert(name);
                } else if let Some(result) = frame.get("result") {
                    problems.extend(checks[name.as_str()](Some(&params), Some(result)));
                    answered.insert(name);
                } else {
                    let error = &frame["error"];
                    assert!(error["code"].is_i64() && error["message"].is_string(), "{name}: {error}");
                    failed.insert(name);
                }
            }
            (dir, method) => panic!("an unexpected frame ({dir}, {method:?})"),
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    assert_eq!(
        unserved,
        UNSERVED.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>(),
        "every legacy name was asked"
    );

    // Every 2b method is accounted for: answered with a result, only ever an error, or named in
    // NOT_RECORDED with the reason: a new allowlist entry without a recording fails here.
    let not_recorded: BTreeSet<&str> = NOT_RECORDED.iter().map(|(m, _)| *m).collect();
    for m in methods_2b() {
        let result = answered.contains(m);
        let named = not_recorded.contains(m);
        assert!(result || named, "{m} has no recording and no reason in NOT_RECORDED");
        assert!(!(result && named), "{m} is recorded now: drop it from NOT_RECORDED");
    }
    // Only an error was ever answered to a request the recorder meant to succeed: none.
    for m in &failed {
        assert!(answered.contains(m.as_str()), "{m} was only ever answered with an error");
    }
    assert_eq!(events_seen, RECORDED_EVENTS.iter().copied().collect(), "the 2b events the recording holds");
    let recorded_2b = methods_2b().into_iter().filter(|m| answered.contains(*m)).count();
    assert_eq!(
        recorded_2b + not_recorded.len(),
        methods_2b().len(),
        "recorded {recorded_2b} of {}",
        methods_2b().len()
    );
    for m in EARLIER {
        assert!(answered.contains(m) || m == "gateway.ping" && frames().iter().any(|(_, f)| f["method"] == m), "{m}");
    }
}

type EventCheck = fn(&EventFrame) -> Option<Result<Vec<String>, String>>;

fn ev<E: EventKind>() -> (&'static str, EventCheck) {
    (E::TYPE, |frame| {
        frame.payload_as::<E>().map(|parsed| {
            let typed = parsed.map_err(|e| format!("{}: {e}", E::TYPE))?;
            let payload = if frame.payload.is_null() { serde_json::json!({}) } else { frame.payload.clone() };
            let mut lost = Vec::new();
            lost_keys(&payload, &serde_json::to_value(&typed).map_err(|e| e.to_string())?, "", &mut lost);
            Ok(lost)
        })
    })
}

/// The events of these prompts.
fn typed_events() -> Vec<(&'static str, EventCheck)> {
    vec![
        ev::<events::SubagentStart>(),
        ev::<events::SubagentProgress>(),
        ev::<events::SubagentThinking>(),
        ev::<events::SubagentTool>(),
        ev::<events::SubagentComplete>(),
        ev::<events::SubagentSpawnRequested>(),
        ev::<events::ProjectsChanged>(),
        ev::<events::SkillsChanged>(),
        ev::<events::OnboardingEnded>(),
        ev::<events::SetupReady>(),
    ]
}

const ALLOWLIST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/allowlist.txt"));

/// What the allowlist holds from the Fase 2b section on: `(kind, name)`.
fn allowlisted_2b() -> Vec<(String, String)> {
    let section = ALLOWLIST.split("# Fase 2b").nth(1).expect("the allowlist has a Fase 2b section");
    section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .map(|(kind, name)| (kind.to_owned(), name.trim().to_owned()))
        .collect()
}

#[test]
fn every_name_the_allowlist_types_for_2b_is_recorded_or_says_why_not() {
    let listed = allowlisted_2b();
    let of =
        |kind: &str| -> BTreeSet<&str> { listed.iter().filter(|(k, _)| k == kind).map(|(_, n)| n.as_str()).collect() };
    // Methods: the table the test checks them with is exactly the allowlist's.
    let typed: BTreeSet<&str> = of("legacy").union(&of("canonical")).copied().collect();
    assert_eq!(methods_2b(), typed, "a method typed for 2b has no entry in `methods()` (or the reverse)");
    // Events: parsed from the recording, or named as not recorded.
    let events: BTreeSet<&str> = of("event");
    let recorded: BTreeSet<&str> = RECORDED_EVENTS.into();
    let named: BTreeSet<&str> = NOT_RECORDED_EVENTS.into();
    assert!(recorded.is_disjoint(&named));
    assert_eq!(
        recorded.union(&named).copied().collect::<BTreeSet<_>>(),
        events,
        "an event typed for 2b is unaccounted for"
    );
    let checked: BTreeSet<&str> = typed_events().into_iter().map(|(name, _)| name).collect();
    assert_eq!(checked, events, "typed_events() lists the allowlist's 2b events");
    // Server requests.
    assert_eq!(of("server-request"), NOT_RECORDED_REQUESTS.into_iter().collect::<BTreeSet<_>>());
}

/// A result of `method` the recording has, with at least one row at `pointer`.
fn result_with_rows(method: &str, pointer: &str) -> Value {
    let frames = frames();
    let ids: BTreeSet<String> =
        frames.iter().filter(|(d, f)| d == "out" && f["method"] == method).map(|(_, f)| f["id"].to_string()).collect();
    frames
        .iter()
        .filter(|(d, f)| d == "in" && ids.contains(&f["id"].to_string()))
        .filter_map(|(_, f)| f.get("result"))
        .find(|r| r.pointer(pointer).and_then(Value::as_array).is_some_and(|a| !a.is_empty()))
        .unwrap_or_else(|| panic!("{method} was recorded without rows at {pointer}"))
        .clone()
}

#[test]
fn every_collection_a_page_lists_is_in_the_recording_with_rows() {
    for (method, pointer) in ROWS {
        let result = result_with_rows(method, pointer);
        assert!(result.pointer(pointer).and_then(Value::as_array).is_some_and(|a| !a.is_empty()), "{method}");
    }
}

/// The policy for a collection: the result is strict as a whole (a required key is required), and
/// read row by row one malformed row is set aside and the others are kept.
fn one_malformed_row_is_set_aside<Whole, Row>(method: &str, pointer: &str, required_key: &str)
where
    Whole: serde::de::DeserializeOwned,
    Row: serde::de::DeserializeOwned,
{
    let result = result_with_rows(method, pointer);
    let all = hermes_wire::rows::<Row>(&result, pointer);
    assert!(all.rejected.is_empty(), "{method}: {:?}", all.rejected);
    assert!(!all.rows.is_empty(), "{method}");
    serde_json::from_value::<Whole>(result.clone()).unwrap_or_else(|e| panic!("{method} parses whole: {e}"));
    let mut broken = result.clone();
    let rows = broken.pointer_mut(pointer).and_then(Value::as_array_mut).expect("rows");
    rows[0].as_object_mut().expect("a row").remove(required_key);
    let count = rows.len();
    assert!(serde_json::from_value::<Whole>(broken.clone()).is_err(), "{method}: strict as a whole");
    let read = hermes_wire::rows::<Row>(&broken, pointer);
    assert_eq!(read.rows.len(), count - 1, "{method}: every other row is kept");
    assert_eq!(read.rejected.len(), 1, "{method}");
    assert_eq!(read.rejected[0].0, 0, "{method}: the malformed row, for the log");
}

#[test]
fn one_malformed_row_is_set_aside_not_the_whole_list_for_every_new_collection() {
    use hermes_wire::types::{
        McpCatalogEntry, McpCatalogResult, McpServerSummary, McpServersListResult, ProjectTreeNode, ProjectsTreeResult,
        ToolsetRow, ToolsetsListResult,
    };
    one_malformed_row_is_set_aside::<ProjectsTreeResult, ProjectTreeNode>("projects.tree", "/projects", "id");
    one_malformed_row_is_set_aside::<McpCatalogResult, McpCatalogEntry>("mcp.catalog", "/servers", "name");
    one_malformed_row_is_set_aside::<McpServersListResult, McpServerSummary>("mcp.servers.list", "/servers", "name");
    one_malformed_row_is_set_aside::<ToolsetsListResult, ToolsetRow>("toolsets.list", "/toolsets", "name");
}

/// The HTTP API answers Settings reads: `(path, what the body is)`.
const REST: [(&str, &str); 15] = [
    ("/api/status", "object"),
    ("/api/config", "object"),
    ("/api/config/defaults", "object"),
    ("/api/config/schema", "object"),
    ("/api/env", "object"),
    ("/api/model/info", "object"),
    ("/api/model/options", "object"),
    ("/api/providers/oauth", "object"),
    ("/api/providers/custom-endpoints", "object"),
    ("/api/delegation/routing", "object"),
    ("/api/skills", "array"),
    ("/api/tools/toolsets", "array"),
    ("/api/mcp/servers", "object"),
    ("/api/mcp/catalog", "object"),
    ("/api/profiles", "object"),
];

#[test]
fn the_http_answers_the_settings_pages_read_are_recorded_and_say_what_they_are() {
    let doc: Value = serde_json::from_str(RECORDED_REST).expect("the REST recording is JSON");
    assert_eq!(doc["format"], 1);
    let requests = doc["requests"].as_array().expect("requests");
    let paths: Vec<&str> = requests.iter().map(|r| r["path"].as_str().expect("path")).collect();
    assert_eq!(paths, REST.iter().map(|(p, _)| *p).collect::<Vec<_>>());
    for (record, (path, shape)) in requests.iter().zip(REST) {
        assert_eq!(record["method"], "GET");
        assert_eq!(record["status"], 200, "{path}");
        let body = &record["body"];
        let is = match shape {
            "array" => body.is_array(),
            _ => body.is_object(),
        };
        assert!(is, "{path} is not an {shape}: {body}");
    }
    // What Prompt 4 builds the config form from: the schema names every field with a type, and the
    // values and defaults are the same shape.
    let body = |path: &str| requests.iter().find(|r| r["path"] == path).map(|r| &r["body"]).expect(path);
    let schema = body("/api/config/schema");
    assert!(schema["fields"].as_object().is_some_and(|f| f.len() > 50), "a schema with fields");
    assert!(schema["category_order"].as_array().is_some(), "and its categories");
    let types: BTreeSet<&str> =
        schema["fields"].as_object().expect("fields").values().filter_map(|f| f["type"].as_str()).collect();
    for needed in ["string", "boolean", "select"] {
        assert!(types.contains(needed), "the schema has no {needed} field: {types:?}");
    }
    assert!(body("/api/config").as_object().is_some_and(|c| c.contains_key("model")));
    // No secret in the recording: nothing in any answer looks like a key or a bearer token, and the
    // env listing carries redacted values only.
    let all = RECORDED_REST.to_owned() + RECORDED;
    // A credential is a known prefix followed by a token's worth of characters (the env
    // descriptions mention the prefixes: "Slack bot tokens start with xoxb-").
    for prefix in ["sk-", "ghp_", "xoxb-", "AKIA", "-----BEGIN", "Bearer "] {
        for (at, _) in all.match_indices(prefix) {
            let after = &all[at + prefix.len()..];
            let token = after.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).count();
            assert!(token < 16, "the recording holds something that looks like a credential: {prefix}{:.20}", after);
        }
    }
    for (name, var) in body("/api/env").as_object().expect("env") {
        if let Some(shown) = var["redacted_value"].as_str() {
            assert!(shown.starts_with("«redacted:"), "{name} shows a value: {shown}");
        }
    }
}
