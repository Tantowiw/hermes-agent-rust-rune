//! The merge of every source into one row per backend profile (Electron's `buildAgentRoster`),
//! and the view's search, filter and ordering.

use super::*;

/// Electron's `labelSlug`: Unicode lowercase first, then ASCII-only groups become hyphens;
/// hyphens are trimmed before the 48-character cut, never after it.
pub fn label_slug(label: &str) -> String {
    let lower = label.to_lowercase();
    let mut out = String::new();
    let mut dash = false;
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').chars().take(48).collect()
}

pub(super) fn slug_or_default(label: &str) -> String {
    let slug = label_slug(label);
    if slug.is_empty() { "connection".to_owned() } else { slug }
}

fn kind_rank(kind: &str) -> u32 {
    match kind {
        "local" => 0,
        "ssh" => 1,
        "remote" => 2,
        _ => 3,
    }
}

pub(super) fn logical_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() { "default".to_owned() } else { trimmed.to_owned() }
}

/// The visual roster: raw parity rows ordered pinned-first then freshest activity.
pub fn merge(state: &State) -> Vec<Row> {
    let mut rows = merge_with(&state.roster, &conn_metas(state));
    sort_rows(&mut rows);
    rows
}

/// The raw merge, in backend first-enumeration order (Electron parity; no visual activity sort).
pub fn merge_with(roster: &Roster, metas: &[ConnMeta]) -> Vec<Row> {
    struct Winner {
        order: usize,
        profile: String,
        row: hermes_wire::types::CanonicalProfileRow,
        unreachable: bool,
    }

    // Which connection represents a backend reached by several: the one the window routes
    // through now (passive rows are only a cache of an earlier read), then the primary, then the
    // kind priority, then registry order (Electron's `pickCanonicalConnection`).
    let rank = |order: usize| {
        let meta = &metas[order];
        (meta.active, meta.primary, -(kind_rank(&meta.kind) as i64), -(order as i64))
    };
    // One pass in backend enumeration order: a group's first occurrence is its output slot, and
    // only a strictly better rank replaces the row already holding that slot. Exact duplicate
    // identities need no separate dedupe pass: they are the same group, and equality keeps first.
    let mut winners: Vec<Winner> = Vec::new();
    let mut slots: BTreeMap<String, usize> = BTreeMap::new();
    let mut offer = |group: String, item: Winner| match slots.get(&group).copied() {
        None => {
            slots.insert(group, winners.len());
            winners.push(item);
        }
        Some(slot) if rank(item.order) > rank(winners[slot].order) => winners[slot] = item,
        Some(_) => {}
    };
    for (order, meta) in metas.iter().enumerate() {
        let Some(source) = roster.sources.get(&meta.id) else { continue };
        let group_key = |profile: &str| {
            source
                .install_id
                .as_ref()
                .filter(|id| !id.is_empty())
                .map_or_else(|| format!("conn:{}\0{profile}", meta.id), |id| format!("id:{id}\0{profile}"))
        };
        for wire in &source.rows {
            let profile = logical_name(&wire.name);
            let item = Winner { order, profile: profile.clone(), row: wire.clone(), unreachable: !source.up };
            offer(group_key(&profile), item);
        }
        // Connect-on-demand SSH seeds only a bare default. A real failure is not that state and
        // seeds nothing (a publickey refusal must never invent a bot).
        if source.rows.is_empty() && !source.ever_ready && meta.kind == "ssh" && source.error.is_none() {
            let row = serde_json::from_value(json!({"name": "default", "path": ""})).expect("a well-formed seed");
            offer(group_key("default"), Winner { order, profile: "default".into(), row, unreachable: true });
        }
    }

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for winner in &winners {
        *counts.entry(winner.profile.clone()).or_default() += 1;
    }

    let mut rows = Vec::new();
    for item in &winners {
        let meta = &metas[item.order];
        let wire = item.row.clone();
        let meta_ns = BotMeta::of(wire.ui_meta.as_ref());
        let handle = if counts.get(&item.profile).copied().unwrap_or(0) > 1 {
            format!("{}-{}", item.profile, slug_or_default(&meta.label))
        } else {
            item.profile.clone()
        };
        rows.push(Row {
            connection: meta.id.clone(),
            profile: item.profile.clone(),
            target_profile: item.row.name.clone(),
            connection_label: meta.label.clone(),
            connection_kind: meta.kind.clone(),
            handle,
            display_name: wire.display_name.clone().filter(|n| !n.is_empty()),
            title: meta_ns.title.clone(),
            description: wire.description.clone().filter(|d| !d.is_empty()),
            meta: meta_ns,
            canonical: wire.canonical_session,
            last: wire.last_session,
            worker: wire.worker_session,
            has_avatar: wire.has_avatar.unwrap_or(false),
            is_default: wire.is_default.unwrap_or(false),
            unreachable: item.unreachable,
            writing: roster.writes.contains_key(&key(&meta.id, &item.profile)),
            unread: roster.unread.get(&key(&meta.id, &item.profile)).copied().unwrap_or(false),
        });
    }
    rows
}

/// The user-facing ordering (`sortRosterBots`): pinned first, then freshest activity.
pub fn sort_rows(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        (a.profile != crate::profiles::DEFAULT_PROFILE)
            .cmp(&(b.profile != crate::profiles::DEFAULT_PROFILE))
            .then_with(|| b.meta.pinned.cmp(&a.meta.pinned))
            .then_with(|| b.activity().partial_cmp(&a.activity()).unwrap_or(std::cmp::Ordering::Equal))
    });
}

pub fn matches_search(row: &Row, query: &str) -> bool {
    let q = query.trim().trim_start_matches('@').to_lowercase();
    if q.is_empty() {
        return true;
    }
    let preview = row.preview_session().and_then(|s| s.preview.clone()).unwrap_or_default();
    [
        row.name().to_lowercase(),
        row.profile.to_lowercase(),
        row.handle.to_lowercase(),
        row.connection_label.to_lowercase(),
        row.description.clone().unwrap_or_default().to_lowercase(),
        preview.to_lowercase(),
    ]
    .iter()
    .any(|field| field.contains(q.as_str()))
}

pub fn matches_filter(row: &Row, filter: RosterFilter, now_s: f64, focused_owner: bool) -> bool {
    match filter {
        RosterFilter::All => true,
        RosterFilter::Active => focused_owner || row.active_now(now_s),
        RosterFilter::Recent => row.activity() > 0.0 && now_s - row.activity() < RECENT_WINDOW_S,
    }
}
