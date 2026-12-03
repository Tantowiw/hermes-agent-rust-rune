//! User sections: the local list and its preference, membership adoption from the backend,
//! and delete with Undo.

use super::*;

/// A section delete inside its undo window, or whose member clears have not all settled yet.
/// The grave shields the section until the window expires AND every member write chain is
/// terminal; after it, the section's tombstone keeps it out until no member carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingDelete {
    pub section: Section,
    pub index: usize,
    pub members: Vec<RowKey>,
    pub expiry_token: u64,
    pub undo_expired: bool,
    pub(super) undone: bool,
}

/// A row's section as the backend last said: the id, and the name when it is not blank.
fn raw_membership(row: &Row) -> Option<(String, Option<String>)> {
    named(&row.meta.section_id, &row.meta.section_name)
}

fn named(id: &Option<String>, name: &Option<String>) -> Option<(String, Option<String>)> {
    let name = name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
    Some((id.clone()?, name))
}

/// A row's section once its queued metadata edits replay, in order: the id, and the name the row
/// carries for it when that is not blank.
pub(super) fn membership(roster: &Roster, row: &Row) -> Option<(String, Option<String>)> {
    let Some(write) = roster.writes.get(&key(&row.connection, &row.profile)) else { return raw_membership(row) };
    let mut object = Map::new();
    if let Some(id) = &row.meta.section_id {
        object.insert("sectionId".into(), json!(id));
    }
    if let Some(name) = &row.meta.section_name {
        object.insert("sectionName".into(), json!(name));
    }
    for edit in write.edits.iter().chain(write.queued.iter()) {
        edit.apply(&mut object);
    }
    let text = |field: &str| object.get(field).and_then(Value::as_str).map(str::to_owned);
    named(&text("sectionId"), &text("sectionName"))
}

/// The section a row is drawn in once its pending edits replay (`None`: no section).
pub fn row_section(roster: &Roster, row: &Row) -> Option<String> {
    membership(roster, row).map(|(id, _)| id)
}

/// The sections in effect: local records in their order, then backend-adopted sections in first
/// row order. A member carrying an id but no name does not make a section (as in Electron): it is
/// drawn with the bots in no section. A section deleted here stays out while its grave is open or
/// its tombstone stands (see [`snapshot_sections`]), also across a restart.
pub fn effective_sections(roster: &Roster, rows: &[Row]) -> Vec<Section> {
    let mut out = roster.sections.clone();
    let mut known: BTreeSet<String> = out.iter().map(|s| s.id.clone()).collect();
    for row in rows {
        let Some((id, Some(name))) = membership(roster, row) else { continue };
        let deleted =
            roster.pending_deletes.get(&id).is_some_and(|d| !d.undone) || roster.section_tombstones.contains(&id);
        if deleted || !known.insert(id.clone()) {
            continue;
        }
        out.push(Section { id, name });
    }
    out
}

/// A grave leaves once its undo window closed and every member write chain reached a terminal
/// state — on any settle path, not only after a good poll. Its tombstone outlives it until no
/// known member carries the section.
pub(super) fn prune_settled_deletes(roster: &mut Roster) {
    let done: Vec<String> = roster
        .pending_deletes
        .iter()
        .filter(|(_, delete)| delete.undo_expired && !delete.members.iter().any(|k| roster.writes.contains_key(k)))
        .map(|(id, _)| id.clone())
        .collect();
    for id in done {
        roster.pending_deletes.remove(&id);
    }
}

/// The one way a section's name changes: memory and the saved preference never differ. Whether
/// it changed (and was saved).
fn set_section_name(state: &mut State, id: &str, name: &str, out: &mut Vec<Command>) -> bool {
    let Some(section) = state.roster.sections.iter_mut().find(|s| s.id == id) else { return false };
    if section.name == name {
        return false;
    }
    section.name = name.to_owned();
    save_sections(state, out);
    true
}

/// What the rows say about sections: for each id the names its members carry after their
/// pending edits (`effective`) and as the backend last said (`raw`), and which ids any row carries.
#[derive(Default)]
struct Votes {
    effective: BTreeMap<String, BTreeSet<String>>,
    raw: BTreeMap<String, BTreeSet<String>>,
    carried: BTreeSet<String>,
}

fn votes(roster: &Roster, rows: &[Row]) -> Votes {
    let mut votes = Votes::default();
    for row in rows {
        if let Some((id, name)) = membership(roster, row) {
            if let Some(name) = name {
                votes.effective.entry(id.clone()).or_default().insert(name);
            }
            votes.carried.insert(id);
        }
        if let Some((id, Some(name))) = raw_membership(row) {
            votes.raw.entry(id).or_default().insert(name);
        }
    }
    votes
}

/// The one name every voter agrees on.
fn agreed(map: BTreeMap<String, BTreeSet<String>>) -> impl Iterator<Item = (String, String)> {
    map.into_iter().filter(|(_, set)| set.len() == 1).filter_map(|(id, set)| Some((id, set.into_iter().next()?)))
}

/// What a trusted snapshot settles about sections.
///
/// - A delete made before this connection listed clears its members now.
/// - A rename made here stays pinned (the pin is saved, with the name the members carried before)
///   until the members' backend rows confirm it; their pending edits never do. Members of this
///   connection still carrying the old name are re-stamped once per connection and session (the
///   user's rename, still owed: made before the listing, on another connection, before a restart,
///   or after a failed write). When every member carries a third name, another desktop renamed it
///   since: the pin gives way.
/// - An unpinned known section takes the name its members carry only when every known member
///   (every source, after its pending edits) carries the same one (Electron's
///   `adoptBotSectionsFromMeta`).
/// - Once every saved connection has been read this session (a passive carrier is known only from
///   its own connection's read), a tombstone nothing carries leaves the preference, and so does a
///   pin nobody is left to confirm.
pub(super) fn snapshot_sections(state: &mut State, out: &mut Vec<Command>) {
    run_owed_clears(state, out);
    let rows = merge_with(&state.roster, &conn_metas(state));
    let votes = votes(&state.roster, &rows);
    let all_read = conn_metas(state).iter().all(|m| state.roster.sources.get(&m.id).is_some_and(|s| s.ever_ready));
    let mut changed = settle_pins(state, &rows, &votes.raw, all_read, out);
    for (id, name) in agreed(votes.effective) {
        if !state.roster.unconfirmed_renames.contains_key(&id) {
            set_section_name(state, &id, &name, out);
        }
    }
    if all_read {
        let roster = &mut state.roster;
        let before = (roster.section_tombstones.len(), roster.unconfirmed_renames.len());
        let graves = &roster.pending_deletes;
        roster.section_tombstones.retain(|id| votes.carried.contains(id) || graves.contains_key(id));
        roster.unconfirmed_renames.retain(|id, _| votes.carried.contains(id));
        changed |= (roster.section_tombstones.len(), roster.unconfirmed_renames.len()) != before;
    }
    if changed {
        save_sections(state, out);
    }
}

/// Release the pins the backend confirmed or overtook (only once every saved connection was read:
/// an unread one may still carry the old name); re-stamp the members a pin is still owed. Whether
/// a pin was released.
fn settle_pins(
    state: &mut State,
    rows: &[Row],
    raw: &BTreeMap<String, BTreeSet<String>>,
    all_read: bool,
    out: &mut Vec<Command>,
) -> bool {
    let mut released = false;
    let pins: Vec<(String, String)> = state.roster.unconfirmed_renames.clone().into_iter().collect();
    for (id, base) in pins {
        let local = state.roster.sections.iter().find(|s| s.id == id).map(|s| s.name.clone());
        let agreed = raw.get(&id).filter(|set| set.len() == 1).and_then(|set| set.iter().next());
        let settled = agreed.is_some_and(|a| local.as_ref() == Some(a) || *a != base);
        let Some(local) = local.filter(|_| !(all_read && settled)) else {
            released |= state.roster.unconfirmed_renames.remove(&id).is_some();
            continue;
        };
        restamp(state, rows, &id, &base, &local, out);
    }
    released
}

/// Re-stamp, once per connection and session, the members of the connection in use that still
/// carry the name a pinned section had before the user renamed it.
fn restamp(state: &mut State, rows: &[Row], id: &str, base: &str, name: &str, out: &mut Vec<Command>) {
    let active = active_connection_id(state);
    if !state.roster.restamped.insert((active.clone(), id.to_owned())) {
        return;
    }
    let owed: Vec<RowKey> = rows
        .iter()
        .filter(|r| r.connection == active && raw_membership(r) == Some((id.to_owned(), Some(base.to_owned()))))
        .map(|r| key(&r.connection, &r.profile))
        .collect();
    for k in owed {
        let edit = MetaEdit::Rename { section_id: id.to_owned(), name: name.to_owned() };
        write_intent(state, &k.0, &k.1, edit, out);
    }
}

/// The connection in use has listed its bots this session (its members are known).
fn listed(state: &State) -> bool {
    state.roster.sources.get(&active_connection_id(state)).is_some_and(|s| s.ever_ready)
}

/// The members of `id` on the connection in use, as drawn now.
fn active_members(state: &State, id: &str) -> Vec<RowKey> {
    let active = active_connection_id(state);
    merge_with(&state.roster, &conn_metas(state))
        .iter()
        .filter(|r| r.connection == active && membership(&state.roster, r).is_some_and(|(section, _)| section == id))
        .map(|r| key(&r.connection, &r.profile))
        .collect()
}

/// Clear the members of the sections deleted on this connection before it listed (an Undo in the
/// meantime took its own clear back).
fn run_owed_clears(state: &mut State, out: &mut Vec<Command>) {
    let active = active_connection_id(state);
    let owed: Vec<String> =
        state.roster.owed_clears.iter().filter(|(c, _)| *c == active).map(|(_, id)| id.clone()).collect();
    state.roster.owed_clears.retain(|(c, _)| *c != active);
    for id in owed {
        let members = active_members(state, &id);
        if let Some(grave) = state.roster.pending_deletes.get_mut(&id) {
            grave.members.extend(members.iter().cloned());
        }
        for k in members {
            write_intent(state, &k.0, &k.1, MetaEdit::Clear { section_id: id.clone() }, out);
        }
    }
}

/// The connection a member is written through: its own when it is the one in use, the one in use
/// when both reach the same backend (`install_id`), else none (a passive member is never dialled).
fn writable(state: &State, k: &RowKey) -> Option<RowKey> {
    let active = active_connection_id(state);
    if k.0 == active {
        return Some(k.clone());
    }
    let install = |c: &str| state.roster.sources.get(c).and_then(|s| s.install_id.clone()).filter(|i| !i.is_empty());
    (install(&k.0).is_some() && install(&k.0) == install(&active)).then(|| key(&active, &k.1))
}

/// Say that a section change skipped a member it cannot write (instead of dropping it silently).
fn report_skipped(state: &mut State, members: &[RowKey]) {
    if let Some(k) = members.iter().find(|k| writable(state, k).is_none()) {
        state.roster.write_error = Some((k.clone(), msg!("roster.write_not_ready").into()));
    }
}

pub(super) fn sections_payload(roster: &Roster) -> String {
    let list: Vec<Value> = roster.sections.iter().map(|s| json!({"id": s.id, "name": s.name})).collect();
    let deleted: Vec<&String> = roster.section_tombstones.iter().collect();
    let renamed: Map<String, Value> =
        roster.unconfirmed_renames.iter().map(|(id, base)| (id.clone(), json!(base))).collect();
    json!({"version": 1, "sections": list, "deleted": deleted, "renamed": renamed}).to_string()
}

fn save_sections(state: &mut State, out: &mut Vec<Command>) {
    if state.roster.prefs_unread {
        // Writing now would replace a stored list this app never saw; the edit waits for a read.
        state.roster.save_held = true;
        state.roster.pref_error = Some((SECTIONS_PREF.to_owned(), msg!("roster.pref_held").into()));
        return;
    }
    let serial = next_serial(&mut state.roster);
    state.roster.pref_serials.insert(SECTIONS_PREF.to_owned(), serial);
    let value = Some(sections_payload(&state.roster));
    out.push(Command::SavePref { key: SECTIONS_PREF.to_owned(), value, serial });
}

/// Make a backend-adopted section a local record (and save it) before the user edits it.
fn materialize_section(state: &mut State, id: &str, out: &mut Vec<Command>) -> bool {
    if state.roster.sections.iter().any(|s| s.id == id) {
        return true;
    }
    let rows = merge_with(&state.roster, &conn_metas(state));
    let Some(section) = effective_sections(&state.roster, &rows).into_iter().find(|s| s.id == id) else { return false };
    state.roster.sections.push(section);
    save_sections(state, out);
    true
}

fn begin_delete(state: &mut State, id: &str, out: &mut Vec<Command>) {
    let rows = merge_with(&state.roster, &conn_metas(state));
    let effective = effective_sections(&state.roster, &rows);
    let Some(section) = effective.iter().find(|s| s.id == id).cloned() else { return };
    if let Some(existing) = state.roster.pending_deletes.get(id) {
        if existing.undone {
            state.roster.pending_deletes.remove(id);
        } else {
            return;
        }
    }
    let index = state.roster.sections.iter().position(|s| s.id == id).unwrap_or(section_index(&effective, id));
    if let Some(index) = state.roster.sections.iter().position(|s| s.id == id) {
        state.roster.sections.remove(index);
    }
    let members: Vec<RowKey> = rows
        .iter()
        .filter(|r| membership(&state.roster, r).is_some_and(|(section, _)| section == id))
        .map(|r| key(&r.connection, &r.profile))
        .collect();
    state.roster.unconfirmed_renames.remove(id);
    let expiry_token = next_serial(&mut state.roster);
    let delete = PendingDelete {
        section: section.clone(),
        index,
        members: members.clone(),
        expiry_token,
        undo_expired: false,
        undone: false,
    };
    state.roster.section_tombstones.insert(id.to_owned());
    if !listed(state) {
        state.roster.owed_clears.insert((active_connection_id(state), id.to_owned()));
    }
    let active = active_connection_id(state);
    for k in members.iter().filter(|k| k.0 == active) {
        write_intent(state, &k.0, &k.1, MetaEdit::Clear { section_id: id.to_owned() }, out);
    }
    // A member on a passive connection is never written (the roster does not dial it): say the
    // clear was skipped instead of silently dropping it. Its tombstone keeps the section deleted.
    report_skipped(state, &members);
    state.roster.pending_deletes.insert(id.to_owned(), delete);
    save_sections(state, out);
    state.roster.timers.insert(expiry_token, TimerKind::Undo { section: id.to_owned(), token: expiry_token });
    out.push(Command::After { epoch: 0, id: TIMER | expiry_token, millis: UNDO_MS });
}

fn section_index(sections: &[Section], id: &str) -> usize {
    sections.iter().position(|s| s.id == id).unwrap_or(sections.len())
}

fn restore_deleted_section(state: &mut State, id: &str, out: &mut Vec<Command>) {
    let Some(delete) = state.roster.pending_deletes.get_mut(id) else { return };
    // Repeating Undo inside the window is a no-op; only a fresh delete re-arms it.
    if delete.undo_expired || delete.undone {
        return;
    }
    delete.undone = true;
    let (section, index, members) = (delete.section.clone(), delete.index, delete.members.clone());
    if !state.roster.sections.iter().any(|s| s.id == id) {
        state.roster.sections.insert(index.min(state.roster.sections.len()), section.clone());
    }
    state.roster.section_tombstones.remove(id);
    state.roster.owed_clears.retain(|(_, owed)| owed != id);
    save_sections(state, out);
    // The restore is an ordinary ordered intent: it joins a pending clear's read or queues
    // behind its configure. It refiles a member that sits in no section by then (as Electron's
    // undo does); unlike Electron it leaves a member the user moved into another section there.
    // A member is refiled through the connection in use when that reaches its backend.
    let refile: Vec<RowKey> = members.iter().filter_map(|k| writable(state, k)).collect();
    for k in refile {
        write_intent(state, &k.0, &k.1, MetaEdit::Restore(section.clone()), out);
    }
    report_skipped(state, &members);
}

pub(super) fn expire_delete(state: &mut State, id: &str, out: &mut Vec<Command>) {
    if let Some(delete) = state.roster.pending_deletes.get_mut(id) {
        delete.undo_expired = true;
    }
    prune_settled_deletes(&mut state.roster);
    // A fresh read settles the tombstone: it leaves once no member carries the section.
    let active = active_connection_id(state);
    poll(state, &active, out);
}

pub(super) fn move_to_section(
    state: &mut State,
    connection: String,
    profile: String,
    section: Option<String>,
    out: &mut Vec<Command>,
) {
    let rows = merge_with(&state.roster, &conn_metas(state));
    let edit = match section {
        Some(id) => match effective_sections(&state.roster, &rows).into_iter().find(|s| s.id == id) {
            Some(section) => MetaEdit::Move(Some(section)),
            None => {
                // A late selection can name a section that is already gone; say so locally
                // rather than fabricating an empty-name section on the backend.
                state.roster.write_error =
                    Some((key(&connection, &profile), msg!("roster.section_unavailable").into()));
                return;
            }
        },
        None => MetaEdit::Move(None),
    };
    write_intent(state, &connection, &profile, edit, out);
}

/// Rename locally (pinned, with the name the members carry now, until they confirm the new one)
/// and re-stamp every writable member, the way Electron carries a name to other desktops. Before
/// the first listing the re-stamp waits for it ([`snapshot_sections`]); a member on a passive
/// connection is reported as skipped.
fn rename_section(state: &mut State, id: &str, name: &str, out: &mut Vec<Command>) {
    if name.is_empty() || !materialize_section(state, id, out) {
        return;
    }
    let base = state.roster.sections.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default();
    let pinned = !state.roster.unconfirmed_renames.contains_key(id);
    state.roster.unconfirmed_renames.entry(id.to_owned()).or_insert(base);
    if !set_section_name(state, id, name, out) && pinned {
        save_sections(state, out);
    }
    if listed(state) {
        state.roster.restamped.insert((active_connection_id(state), id.to_owned()));
        for k in active_members(state, id) {
            let edit = MetaEdit::Rename { section_id: id.to_owned(), name: name.to_owned() };
            write_intent(state, &k.0, &k.1, edit, out);
        }
    }
    let rows = merge_with(&state.roster, &conn_metas(state));
    let members: Vec<RowKey> = rows
        .iter()
        .filter(|r| membership(&state.roster, r).is_some_and(|(section, _)| section == id))
        .map(|r| key(&r.connection, &r.profile))
        .collect();
    report_skipped(state, &members);
}

pub(super) fn section_step(state: &mut State, event: RosterEvent, out: &mut Vec<Command>) {
    match event {
        RosterEvent::CreateSection { id, name } => {
            let name = name.trim().to_owned();
            if name.is_empty() || state.roster.sections.iter().any(|s| s.id == id) {
                return;
            }
            state.roster.section_tombstones.remove(&id);
            state.roster.sections.push(Section { id, name });
            save_sections(state, out);
        }
        RosterEvent::RenameSection { id, name } => rename_section(state, &id, name.trim(), out),
        RosterEvent::MoveSection { id, delta } => {
            if !materialize_section(state, &id, out) {
                return;
            }
            let index = state.roster.sections.iter().position(|s| s.id == id);
            if let Some(index) = index {
                let target = index as i64 + delta;
                if target >= 0 && (target as usize) < state.roster.sections.len() {
                    state.roster.sections.swap(index, target as usize);
                    save_sections(state, out);
                }
            }
        }
        RosterEvent::DeleteSection { id } => begin_delete(state, &id, out),
        RosterEvent::UndoSectionDelete { id } => restore_deleted_section(state, &id, out),
        _ => {}
    }
}

/// The startup read of the preferences failed: until one succeeds, section edits are held.
pub fn prefs_unreadable(state: &mut State) {
    state.roster.prefs_unread = true;
}

pub(super) fn pref_saved(state: &mut State, event: RosterEvent) {
    if let RosterEvent::PrefSaved { key, serial, result } = event
        && state.roster.pref_serials.get(&key) == Some(&serial)
    {
        state.roster.pref_error = result.err().map(|why| (key.clone(), why));
    }
}

/// The sections preference, loaded at startup. Local edits made before the late load win their
/// fields, previously known ids keep the loaded order, and unrelated saved rows are kept. When an
/// early write already went out and the merge changed the snapshot, it is written again once.
pub fn sections_loaded(state: &mut State, values: &Map<String, Value>, out: &mut Vec<Command>) {
    let held = std::mem::take(&mut state.roster.save_held);
    if std::mem::take(&mut state.roster.prefs_unread) && held {
        state.roster.pref_error = None;
    }
    let stored = values.get(SECTIONS_PREF).and_then(Value::as_str);
    let parsed = stored.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let (Some(raw), Some(parsed)) = (stored, parsed) else {
        // Nothing usable is stored: the held edits are the whole list.
        if held {
            save_sections(state, out);
        }
        return;
    };
    let (list, deleted): (Vec<Value>, BTreeSet<String>) = if let Some(list) = parsed.as_array() {
        (list.clone(), BTreeSet::new())
    } else {
        (
            parsed.get("sections").and_then(Value::as_array).cloned().unwrap_or_default(),
            parsed
                .get("deleted")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        )
    };
    state.roster.section_tombstones.extend(deleted);
    let renamed = parsed.get("renamed").and_then(Value::as_object).into_iter().flatten();
    let renamed = renamed.filter_map(|(id, base)| Some((id.clone(), base.as_str()?.to_owned())));
    state.roster.unconfirmed_renames.extend(renamed);
    let mut loaded = Vec::new();
    for entry in list {
        if let (Some(id), Some(name)) =
            (entry.get("id").and_then(Value::as_str), entry.get("name").and_then(Value::as_str))
        {
            loaded.push(Section { id: id.to_owned(), name: name.to_owned() });
        }
    }
    let local = state.roster.sections.clone();
    let mut merged: Vec<Section> = Vec::new();
    for saved in loaded {
        if state.roster.section_tombstones.contains(&saved.id) || state.roster.pending_deletes.contains_key(&saved.id) {
            continue;
        }
        let section = local.iter().find(|s| s.id == saved.id).cloned().unwrap_or(saved);
        merged.push(section);
    }
    for section in local {
        if !merged.iter().any(|s| s.id == section.id)
            && !state.roster.section_tombstones.contains(&section.id)
            && !state.roster.pending_deletes.contains_key(&section.id)
        {
            merged.push(section);
        }
    }
    state.roster.sections = merged;
    // A pin is owed by a section of this list; one of a section it no longer has is dropped.
    let roster = &mut state.roster;
    let sections = &roster.sections;
    roster.unconfirmed_renames.retain(|id, _| sections.iter().any(|s| &s.id == id));
    if (held || state.roster.pref_serials.contains_key(SECTIONS_PREF)) && sections_payload(&state.roster) != raw {
        save_sections(state, out);
    }
}
