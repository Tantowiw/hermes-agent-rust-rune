//! The active transport: tagged `profiles.list` polls, the three-state poll machine, transport
//! status, dial changes and the unread watermark of each snapshot.

use super::*;

fn focused_row(state: &State, row: &Row) -> bool {
    // The profile in view: the launch profile until the user switches (`state.profile` is `None`).
    if row.connection != active_connection_id(state) || crate::profiles::viewing(state) != row.target_profile {
        return false;
    }
    let Some(active) = state.active_session.as_deref() else { return false };
    row.canonical.as_ref().is_some_and(|c| c.resolved_id == active || c.id == active)
}

/// Track newest canonical/last-session activity only; equality is never unread, and the focused
/// canonical chat advances its own watermark without a badge. A source's first snapshot seeds
/// every row. Later, a row seen for the first time is mail only when its activity is newer than
/// all the source showed before (a profile imported with old history is not). A row missing from
/// one snapshot keeps its watermark, so coming back is not mail either.
pub(super) fn track(state: &mut State, connection: &str, rows: &[Row]) {
    let floor = state.roster.watermarks.get(connection).copied();
    let mut high = floor.unwrap_or(0.0);
    for row in rows.iter().filter(|r| r.connection == connection) {
        let k = key(&row.connection, &row.profile);
        let activity = row.message_activity();
        high = high.max(activity);
        let previous = state.roster.seen.get(&k).copied();
        state.roster.seen.insert(k.clone(), previous.unwrap_or(0.0).max(activity));
        let mail = match (floor, previous) {
            (None, _) => false,
            (Some(_), Some(seen)) => activity > seen,
            (Some(floor), None) => activity > floor,
        };
        if focused_row(state, row) {
            state.roster.unread.insert(k, false);
        } else if mail {
            state.roster.unread.insert(k, true);
        }
    }
    state.roster.watermarks.insert(connection.to_owned(), high);
}

pub(super) fn roster_call(
    state: &mut State,
    connection: &str,
    serial: u64,
    method: &'static str,
    params: Value,
    pending: Pending,
    out: &mut Vec<Command>,
) {
    state.roster.pending.insert(serial, (connection.to_owned(), pending));
    state.roster.timers.insert(serial, TimerKind::Call { serial });
    out.push(Command::After { epoch: 0, id: TIMER | serial, millis: CALL_TIMEOUT_MS });
    out.push(Command::Call {
        tag: Tag::Roster { epoch: state.epoch(), connection: connection.to_owned(), serial },
        method,
        params,
    });
}

/// Ask the active connection for its roster. One poll per source is ever in flight.
pub(super) fn poll(state: &mut State, connection: &str, out: &mut Vec<Command>) {
    if connection != active_connection_id(state) {
        return;
    }
    let Some(source) = state.roster.sources.get(connection) else { return };
    if source.availability != Availability::Ready || source.unsupported || source.poll != PollState::Idle {
        return;
    }
    debug_assert!(!state.roster.pending.values().any(|(c, p)| c == connection && matches!(p, Pending::Poll)));
    let serial = next_serial(&mut state.roster);
    if let Some(source) = state.roster.sources.get_mut(connection) {
        source.poll = PollState::InFlight { serial };
    }
    roster_call(state, connection, serial, "profiles.list", json!({"include_sessions": true}), Pending::Poll, out);
}

fn schedule_retry(state: &mut State, connection: &str, out: &mut Vec<Command>) {
    let (failures, delay) = {
        let Some(source) = state.roster.sources.get(connection) else { return };
        if source.availability != Availability::Ready || source.unsupported || source.poll != PollState::Idle {
            return;
        }
        let failures = source.failures.saturating_add(1).min(RETRY_MS.len() as u32);
        (failures, RETRY_MS[(failures - 1) as usize])
    };
    let token = arm_timer(&mut state.roster, delay, TimerKind::Retry { connection: connection.to_owned() }, out);
    if let Some(source) = state.roster.sources.get_mut(connection) {
        source.failures = failures;
        source.poll = PollState::RetryAt { token };
    }
}

/// A new transport generation or an intentional invalidation drops the poll wait and backoff.
fn reset_poll_state(roster: &mut Roster, connection: &str) {
    if let Some(source) = roster.sources.get_mut(connection) {
        if let PollState::RetryAt { token } = source.poll {
            roster.timers.remove(&token);
        }
        source.poll = PollState::Idle;
        source.failures = 0;
    }
}

fn remove_pending_for(roster: &mut Roster, connection: &str) {
    let serials: Vec<u64> =
        roster.pending.iter().filter_map(|(serial, (c, _))| (c == connection).then_some(*serial)).collect();
    for serial in serials {
        roster.pending.remove(&serial);
        roster.timers.remove(&serial);
    }
    reset_poll_state(roster, connection);
}

/// A connection left the registry: every cached fact and pending claim of it leaves the roster.
fn drop_source(state: &mut State, connection: &str) {
    remove_pending_for(&mut state.roster, connection);
    reset_poll_state(&mut state.roster, connection);
    state.roster.sources.remove(connection);
    state.roster.writes.retain(|(c, _), _| c != connection);
    state.roster.seen.retain(|(c, _), _| c != connection);
    state.roster.unread.retain(|(c, _), _| c != connection);
    state.roster.watermarks.remove(connection);
    state.roster.metas.remove(connection);
    for delete in state.roster.pending_deletes.values_mut() {
        delete.members.retain(|(c, _)| c != connection);
    }
    prune_settled_deletes(&mut state.roster);
}

/// Keep the sources in step with the registry (also right after a dial). The roster never dials:
/// the only command is its own poll clock.
pub fn connections_changed(state: &mut State, out: &mut Vec<Command>) {
    let metas = conn_metas(state);
    let want: BTreeSet<String> = metas.iter().map(|m| m.id.clone()).collect();
    for meta in &metas {
        state.roster.metas.insert(meta.id.clone(), meta.clone());
        state.roster.sources.entry(meta.id.clone()).or_default();
    }
    let had: Vec<String> = state.roster.sources.keys().cloned().collect();
    for id in had {
        if !want.contains(&id) {
            drop_source(state, &id);
        }
    }
    let active = active_connection_id(state);
    for meta in &metas {
        let Some(source) = state.roster.sources.get_mut(&meta.id) else { continue };
        if meta.id == active {
            if source.availability == Availability::Passive {
                source.availability = Availability::Idle;
            }
        } else {
            source.availability = Availability::Passive;
            source.up = false;
        }
    }
    ensure_tick(state, out);
}

/// Writes owed by a transport that is going away cannot be silently forgotten: the row keeps a
/// localized reason instead of looking merely idle.
fn discard_writes(roster: &mut Roster, connection: &str) {
    let dropped: Vec<RowKey> = roster.writes.keys().filter(|(c, _)| c == connection).cloned().collect();
    for k in dropped {
        roster.write_error = Some((k, msg!("roster.write_not_ready").into()));
    }
    roster.writes.retain(|(c, _), _| c != connection);
}

/// The user left one transport for another. Local preferences, deletion graves, serials and passive
/// rows survive; calls of the transport left behind do not.
pub fn dialled(roster: &mut Roster, old: &str, new: &str, same_edited: bool) {
    // "Switch to it to open this bot" was about the connection left behind.
    roster.open_feedback = None;
    remove_pending_for(roster, old);
    reset_poll_state(roster, old);
    discard_writes(roster, old);
    if same_edited {
        roster.sources.remove(new);
        roster.metas.remove(new);
        roster.seen.retain(|(c, _), _| c != new);
        roster.unread.retain(|(c, _), _| c != new);
        roster.watermarks.remove(new);
    } else if let Some(source) = roster.sources.get_mut(old) {
        source.availability = Availability::Passive;
        source.up = false;
    }
    // A grave keeps its members on the connection left: an Undo made through another entry of the
    // same backend refiles them there.
    prune_settled_deletes(roster);
    let source = roster.sources.entry(new.to_owned()).or_default();
    source.availability = Availability::Idle;
    source.up = false;
    source.error = None;
}

/// The dial settings of a saved connection changed while it was passive: its cached host facts
/// belong to the old endpoint.
pub fn passive_dial_edited(roster: &mut Roster, connection: &str) {
    remove_pending_for(roster, connection);
    roster.sources.remove(connection);
    roster.sources.insert(connection.to_owned(), Source::default());
    roster.metas.remove(connection);
    discard_writes(roster, connection);
    roster.seen.retain(|(c, _), _| c != connection);
    roster.unread.retain(|(c, _), _| c != connection);
    roster.watermarks.remove(connection);
    for delete in roster.pending_deletes.values_mut() {
        delete.members.retain(|(c, _)| c != connection);
    }
    prune_settled_deletes(roster);
}

/// Leaving Ready invalidates what the old transport still owes. The bridge also answers those
/// calls unsent, but the model does not depend on that ordering: spinners settle here, their call
/// clocks are cancelled, and a late answer has no pending entry left to consume.
fn invalidate_transport_inflight(state: &mut State, connection: &str) {
    let serials: Vec<u64> =
        state.roster.pending.iter().filter_map(|(serial, (c, _))| (c == connection).then_some(*serial)).collect();
    for serial in &serials {
        state.roster.pending.remove(serial);
    }
    state.roster.timers.retain(|_, kind| !matches!(kind, TimerKind::Call { serial } if serials.contains(serial)));
    let writes: Vec<RowKey> = state.roster.writes.keys().filter(|(c, _)| c == connection).cloned().collect();
    for k in writes {
        fail_write(&mut state.roster, &k, msg!("roster.write_not_ready").into());
    }
    reset_poll_state(&mut state.roster, connection);
    prune_settled_deletes(&mut state.roster);
}

/// The active gateway's epoch-fenced status. Transient down states only wait for `Ready`; permanent
/// auth/transport failure has no roster retry (manual Reconnect is the user's action).
pub fn transport_status(state: &mut State, status: &hermes_gateway::Status, out: &mut Vec<Command>) {
    use hermes_gateway::Status;
    let connection = active_connection_id(state);
    {
        let source = state.roster.sources.entry(connection.clone()).or_default();
        match status {
            Status::Ready => {
                source.availability = Availability::Ready;
                source.up = false;
                source.error = None;
            }
            Status::Idle => {
                source.availability = Availability::Idle;
                source.up = false;
            }
            Status::SignInRequired { reason } => {
                source.availability = Availability::SignInRequired;
                source.up = false;
                source.error = Some(Text::raw(reason.clone()));
            }
            Status::Failed { reason } => {
                source.availability = Availability::Failed;
                source.up = false;
                source.error = Some(Text::raw(reason.clone()));
            }
            Status::Discovering | Status::Minting | Status::Connecting | Status::WaitingForUpdate { .. } => {
                source.availability = Availability::Down;
                source.up = false;
            }
            Status::Reconnecting { last_error, .. } => {
                source.availability = Availability::Down;
                source.up = false;
                source.error = Some(Text::raw(last_error.clone()));
            }
        }
    }
    if matches!(status, Status::Ready) {
        let in_flight = state
            .roster
            .sources
            .get(&connection)
            .is_some_and(|source| matches!(source.poll, PollState::InFlight { .. }));
        if let Some(source) = state.roster.sources.get_mut(&connection) {
            source.unsupported = false;
        }
        if !in_flight {
            reset_poll_state(&mut state.roster, &connection);
        }
        poll(state, &connection, out);
    } else {
        invalidate_transport_inflight(state, &connection);
    }
    ensure_tick(state, out);
}

fn parse_rows(
    answer: &Value,
) -> (Vec<hermes_wire::types::CanonicalProfileRow>, Option<String>, BTreeMap<String, String>) {
    let install = answer.get("install_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let mut rows = Vec::new();
    let mut rejected = BTreeMap::new();
    if let Some(list) = answer.get("profiles").and_then(Value::as_array) {
        for (index, value) in list.iter().enumerate() {
            let mut value = value.clone();
            // Legacy gateways omit resolved_id in last_session only; ingress fills it from id.
            if let Some(last) = value.get_mut("last_session").and_then(Value::as_object_mut)
                && last.get("resolved_id").is_none()
                && let Some(id) = last.get("id").and_then(Value::as_str).map(str::to_owned)
            {
                last.insert("resolved_id".into(), json!(id));
            }
            match serde_json::from_value::<hermes_wire::types::CanonicalProfileRow>(value.clone()) {
                Ok(row) => rows.push(row),
                Err(e) => {
                    let name = value
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("#{index}"));
                    rejected.insert(name, e.to_string());
                }
            }
        }
    }
    (rows, install, rejected)
}

pub(super) fn timeout_call(state: &mut State, serial: u64, out: &mut Vec<Command>) {
    let Some((connection, pending)) = state.roster.pending.remove(&serial) else { return };
    state.roster.timers.remove(&serial);
    let failure = Failure::said(msg!("roster.timeout"), "the roster call timed out");
    finish_answer(state, &connection, serial, pending, Err(failure), out);
}

pub(super) fn finish_poll(
    state: &mut State,
    connection: &str,
    serial: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let Some(source) = state.roster.sources.get_mut(connection) else { return };
    // Pending removal on leaving Ready makes a late answer unreachable; these are the invariants
    // that keep the one-active-poll path honest rather than runtime guards on every answer.
    debug_assert_eq!(source.availability, Availability::Ready);
    debug_assert!(matches!(source.poll, PollState::InFlight { serial: s } if s == serial));
    source.poll = PollState::Idle;
    let result = result.and_then(|value| {
        if value.get("profiles").and_then(Value::as_array).is_some() {
            Ok(value)
        } else {
            Err(Failure::said(msg!("roster.poll_failed"), "the profiles list was malformed"))
        }
    });
    let serial_floor = state.roster.sources.get(connection).map(|s| s.write_floor).unwrap_or(0);
    match result {
        Ok(value) => {
            // A snapshot dispatched at or before the configure ack can predate the write.
            // Reject the whole snapshot (not individual fields), drop the backoff and read fresh.
            if serial_floor > 0 && serial <= serial_floor {
                if let Some(source) = state.roster.sources.get_mut(connection) {
                    source.failures = 0;
                }
                poll(state, connection, out);
                return;
            }
            let (rows, install, rejected) = parse_rows(&value);
            if let Some(source) = state.roster.sources.get_mut(connection) {
                source.rows = rows;
                source.install_id = install;
                source.ever_ready = true;
                source.up = true;
                source.error = None;
                source.unsupported = false;
                source.rejected = rejected;
                source.failures = 0;
            }
            snapshot_sections(state, out);
            let rows = merge_with(&state.roster, &conn_metas(state));
            track(state, connection, &rows);
        }
        Err(failure) => {
            if let Some(source) = state.roster.sources.get_mut(connection) {
                if failure.code == Some(-32601) {
                    source.unsupported = true;
                }
                source.up = false;
                source.error = Some(failure.text());
            }
            schedule_retry(state, connection, out);
        }
    }
}
