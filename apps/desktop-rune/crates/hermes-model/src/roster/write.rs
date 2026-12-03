//! Bot metadata writes: ordered intents, read-modify-write compare-and-swap over the
//! `hermes-bots` namespace, one chain per row.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WritePhase {
    Read,
    Configure,
}

/// One ordered metadata intent. Section edits are conditional on the membership the replay has
/// reached, so an earlier move/rename cannot be stamped onto a section the user already left.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum MetaEdit {
    Hidden(bool),
    Move(Option<Section>),
    Rename { section_id: String, name: String },
    Clear { section_id: String },
    Restore(Section),
}

impl MetaEdit {
    pub(super) fn apply(&self, object: &mut Map<String, Value>) {
        match self {
            MetaEdit::Hidden(hidden) => {
                object.insert("hidden".into(), json!(*hidden));
            }
            MetaEdit::Move(section) => match section {
                Some(section) => {
                    object.insert("sectionId".into(), json!(section.id));
                    object.insert("sectionName".into(), json!(section.name));
                }
                None => {
                    object.insert("sectionId".into(), Value::Null);
                    object.insert("sectionName".into(), Value::Null);
                }
            },
            MetaEdit::Rename { section_id, name } => {
                if object.get("sectionId").and_then(Value::as_str) == Some(section_id.as_str()) {
                    object.insert("sectionId".into(), json!(section_id));
                    object.insert("sectionName".into(), json!(name));
                }
            }
            MetaEdit::Clear { section_id } => {
                if object.get("sectionId").and_then(Value::as_str) == Some(section_id.as_str()) {
                    object.insert("sectionId".into(), Value::Null);
                    object.insert("sectionName".into(), Value::Null);
                }
            }
            MetaEdit::Restore(section) => {
                let current = object.get("sectionId").and_then(Value::as_str);
                if current.is_none() || current == Some(section.id.as_str()) {
                    object.insert("sectionId".into(), json!(section.id));
                    object.insert("sectionName".into(), json!(section.name));
                }
            }
        }
    }
}

/// A bot metadata write chain. `edits` is the stage being read or configured; `queued` is the
/// next user delta while a configure is outstanding. `sent_fields` is the immutable actual delta
/// of the configure in flight, used only for the local echo after its ack.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteInFlight {
    pub target: String,
    pub generation: u64,
    pub(super) phase: WritePhase,
    pub(super) edits: Vec<MetaEdit>,
    pub(super) queued: Vec<MetaEdit>,
    pub(super) sent_fields: Option<Map<String, Value>>,
}

pub(super) struct ConfigureRequest {
    pub(super) object: Map<String, Value>,
    pub(super) sent_fields: Map<String, Value>,
    pub(super) revision: Option<i64>,
}

pub(super) fn fail_write(roster: &mut Roster, k: &RowKey, why: Text) {
    roster.writes.remove(k);
    roster.write_error = Some((k.clone(), why));
}

/// The namespace object and its revision of the profile named exactly `target` in a listing of
/// the same gateway the write goes to.
fn server_meta(answer: &Value, target: &str) -> Option<(Map<String, Value>, Option<i64>)> {
    let rows = answer.get("profiles")?.as_array()?;
    let row = rows.iter().find(|r| r.get("name").and_then(Value::as_str) == Some(target))?;
    let object =
        row.get("ui_meta").and_then(|m| m.get(META_NS)).and_then(Value::as_object).cloned().unwrap_or_default();
    // A legacy gateway carries no revision contract at all; a current gateway with no namespace
    // revision yet starts at zero.
    let revision = row
        .get("ui_meta_revisions")
        .and_then(Value::as_object)
        .map(|_| row.get("ui_meta_revisions").and_then(|r| r.get(META_NS)).and_then(Value::as_i64).unwrap_or(0));
    Some((object, revision))
}

fn start_read(state: &mut State, connection: &str, k: &RowKey, attempt: u32, out: &mut Vec<Command>) {
    let Some(write) = state.roster.writes.get_mut(k) else { return };
    write.phase = WritePhase::Read;
    let generation = write.generation;
    let serial = next_serial(&mut state.roster);
    roster_call(
        state,
        connection,
        serial,
        "profiles.list",
        json!({"include_sessions": false}),
        Pending::WriteRead { key: k.clone(), attempt, generation },
        out,
    );
}

fn meta_value(object: &Map<String, Value>, field: &str) -> Value {
    match field {
        "hidden" => object.get(field).and_then(Value::as_bool).map(Value::Bool).unwrap_or(Value::Bool(false)),
        "sectionId" | "sectionName" => object.get(field).cloned().unwrap_or(Value::Null),
        _ => object.get(field).cloned().unwrap_or(Value::Null),
    }
}

fn apply_edits(base: &Map<String, Value>, edits: &[MetaEdit]) -> Map<String, Value> {
    let mut object = base.clone();
    for edit in edits {
        edit.apply(&mut object);
    }
    object
}

/// The actual namespace delta of a configure: only keys whose effective value changed. Missing
/// `hidden` is false and missing section fields are null, so a legacy row need not be rewritten
/// just to say what it already means.
fn changed_fields(before: &Map<String, Value>, after: &Map<String, Value>) -> Map<String, Value> {
    let mut fields = Map::new();
    for field in ["hidden", "sectionId", "sectionName"] {
        let old = meta_value(before, field);
        let new = meta_value(after, field);
        if old != new {
            fields.insert(field.to_owned(), new);
        }
    }
    fields
}

/// Start or merge a metadata intent. Edits stay ordered: while the read is pending they join that
/// read, and while a configure is outstanding they queue behind its immutable sent delta.
pub(super) fn write_intent(state: &mut State, connection: &str, profile: &str, edit: MetaEdit, out: &mut Vec<Command>) {
    if connection != active_connection_id(state)
        || !state.roster.sources.get(connection).is_some_and(|s| s.availability == Availability::Ready)
    {
        let why: Text = msg!("roster.write_not_ready").into();
        state.roster.write_error = Some((key(connection, profile), why));
        return;
    }
    let k = key(connection, profile);
    state.roster.write_error = None;
    if let Some(write) = state.roster.writes.get_mut(&k) {
        match write.phase {
            WritePhase::Read => write.edits.push(edit),
            WritePhase::Configure => write.queued.push(edit),
        }
        return;
    }
    // The configure names the profile exactly as this gateway's own listing did.
    let target = merge_with(&state.roster, &conn_metas(state))
        .iter()
        .find(|r| r.connection == connection && r.profile == profile)
        .map(|r| r.target_profile.clone())
        .unwrap_or_else(|| profile.to_owned());
    let generation = next_serial(&mut state.roster);
    state.roster.writes.insert(
        k.clone(),
        WriteInFlight {
            target,
            generation,
            phase: WritePhase::Read,
            edits: vec![edit],
            queued: Vec::new(),
            sent_fields: None,
        },
    );
    start_read(state, connection, &k, 1, out);
}

fn write_now(
    state: &mut State,
    connection: &str,
    k: &RowKey,
    attempt: u32,
    request: ConfigureRequest,
    out: &mut Vec<Command>,
) {
    let Some(write) = state.roster.writes.get_mut(k) else { return };
    write.phase = WritePhase::Configure;
    write.sent_fields = Some(request.sent_fields);
    let (target, generation) = (write.target.clone(), write.generation);
    let serial = next_serial(&mut state.roster);
    let mut params = json!({
        "name": target,
        "ui_meta": { META_NS: Value::Object(request.object) },
    });
    if let Some(revision) = request.revision {
        params["ui_meta_expected_revisions"] = json!({ META_NS: revision });
    }
    roster_call(
        state,
        connection,
        serial,
        "profiles.configure",
        params,
        Pending::Write { key: k.clone(), attempt, generation },
        out,
    );
}

/// Apply the settled write to the row it was started from.
fn echo_write(roster: &mut Roster, k: &RowKey, fields: &Map<String, Value>) {
    let Some(source) = roster.sources.get_mut(&k.0) else { return };
    let logical = logical_name(&k.1);
    let Some(row) = source.rows.iter_mut().find(|r| logical_name(&r.name) == logical) else { return };
    let mut meta = row.ui_meta.take().and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let mut object = meta.get(META_NS).and_then(Value::as_object).cloned().unwrap_or_default();
    for (field, value) in fields {
        object.insert(field.clone(), value.clone());
    }
    meta.insert(META_NS.to_owned(), Value::Object(object));
    row.ui_meta = Some(Value::Object(meta));
}

fn fail_configure(state: &mut State, connection: &str, k: &RowKey, why: Text, out: &mut Vec<Command>) {
    state.roster.write_error = Some((k.clone(), why));
    settle_write_chain(state, connection, k, None, out);
}

/// Settle one write stage. `echo` is the actual configure delta on success; `None` is a terminal
/// failure or a no-op read. A queued user delta always gets a fresh read rather than inheriting a
/// guard or a partial map from the stage that just ended.
fn settle_write_chain(
    state: &mut State,
    connection: &str,
    k: &RowKey,
    echo: Option<Map<String, Value>>,
    out: &mut Vec<Command>,
) {
    let Some(write) = state.roster.writes.remove(k) else { return };
    let queued = write.queued;
    let target = write.target;
    let had_echo = echo.is_some();
    if let Some(fields) = echo {
        echo_write(&mut state.roster, k, &fields);
        if let Some(source) = state.roster.sources.get_mut(connection) {
            source.write_floor = state.roster.serial;
        }
        if state.roster.write_error.as_ref().is_some_and(|(ek, _)| ek == k) {
            state.roster.write_error = None;
        }
    }
    if !queued.is_empty() {
        let generation = next_serial(&mut state.roster);
        state.roster.writes.insert(
            k.clone(),
            WriteInFlight {
                target,
                generation,
                phase: WritePhase::Read,
                edits: queued,
                queued: Vec::new(),
                sent_fields: None,
            },
        );
        start_read(state, connection, k, 1, out);
    } else if had_echo {
        poll(state, connection, out);
    }
}

fn conflict_is_meta(value: &Value) -> bool {
    value
        .get("applied")
        .and_then(|a| a.get("ui_meta_conflicts"))
        .and_then(Value::as_object)
        .is_some_and(|conflicts| conflicts.contains_key(META_NS))
}

pub(super) fn finish_write_read(
    state: &mut State,
    connection: &str,
    key: &RowKey,
    attempt: u32,
    generation: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    if !state.roster.writes.get(key).is_some_and(|w| w.generation == generation && w.phase == WritePhase::Read) {
        return;
    }
    let mut fail = |state: &mut State, why: Text| {
        state.roster.write_error = Some((key.clone(), why));
        settle_write_chain(state, connection, key, None, out);
    };
    let value = match result {
        Ok(value) => value,
        Err(failure) => {
            fail(state, failure.text());
            return;
        }
    };
    let target = state.roster.writes.get(key).map(|w| w.target.clone()).unwrap_or_else(|| key.1.clone());
    let Some((object, revision)) = server_meta(&value, &target) else {
        fail(state, msg!("roster.write_refused").into());
        return;
    };
    let Some(write) = state.roster.writes.get(key) else { return };
    let desired = apply_edits(&object, &write.edits);
    let sent = changed_fields(&object, &desired);
    if sent.is_empty() {
        settle_write_chain(state, connection, key, None, out);
        return;
    }
    write_now(state, connection, key, attempt, ConfigureRequest { object: desired, sent_fields: sent, revision }, out);
}

pub(super) fn finish_configure(
    state: &mut State,
    connection: &str,
    key: &RowKey,
    attempt: u32,
    generation: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    if !state.roster.writes.get(key).is_some_and(|w| w.generation == generation && w.phase == WritePhase::Configure) {
        return;
    }
    match result {
        Ok(value) => {
            let applied = value.get("applied").cloned().unwrap_or_default();
            if applied.get("ui_meta").and_then(Value::as_bool) == Some(true) {
                let echo = state.roster.writes.get(key).and_then(|w| w.sent_fields.clone()).unwrap_or_default();
                settle_write_chain(state, connection, key, Some(echo), out);
            } else if conflict_is_meta(&value) && attempt < CAS_ATTEMPTS {
                // Flatten the stage edits and the queued delta in user order, then replay them
                // against a fresh backend object. Section conditions are re-evaluated there.
                if let Some(write) = state.roster.writes.get_mut(key) {
                    let mut edits = std::mem::take(&mut write.edits);
                    edits.extend(std::mem::take(&mut write.queued));
                    write.edits = edits;
                    write.sent_fields = None;
                }
                start_read(state, connection, key, attempt + 1, out);
            } else {
                fail_configure(state, connection, key, msg!("roster.write_refused").into(), out);
            }
        }
        Err(failure) => {
            let why = failure.text();
            fail_configure(state, connection, key, why, out);
        }
    }
}
