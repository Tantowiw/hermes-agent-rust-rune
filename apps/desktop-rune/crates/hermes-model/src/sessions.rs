//! The session list the sidebar shows: the gateway's two listings, merged.
//!
//! `session.list` answers one scope at a time. `live` is the sessions the gateway holds open
//! (with whether a turn runs); `stored` is every conversation on disk, newest activity first,
//! paged with a cursor (`next_cursor`, `None` once the listing is exhausted). Electron's sidebar
//! reads its first page of 40 and a "load more" button reads the next (`api/sessions.ts`
//! `listSessions(limit = 40)`, `sidebar/load-more-row.tsx`). Here a refresh reads the live feed
//! and the first stored page together, [`SessionList::rows`] is their merge, and
//! [`Event::LoadMoreSessions`](crate::Event::LoadMoreSessions) reads the next stored page.
//!
//! - A refresh that fails keeps the rows it had and says why (`error`): a failed load is not an
//!   empty list (Electron's `failed`/`retry` slice flags).
//! - What the sidebar lists is what Electron's recents list: sessions with at least one message
//!   (the live feed's are always listed: they are open), and not cron runs (their own section
//!   there). The stored listing does not back-fill pinned sessions older than the pages read
//!   (Electron's REST list does), so those wait until their page is loaded.
//! - A change meanwhile (`sessions.changed`) is read once the answer is in, as before. A refresh
//!   asks for as many stored rows as are shown (at most one page of 200), so the rows a user
//!   loaded do not vanish when the list updates.
//! - Answers are tied to the refresh that asked (`generation`): an older one changes nothing.

use crate::{Command, Failure, State, Tag};
use hermes_text::Text;
use hermes_wire::types::CanonicalSessionListRow;
use serde_json::{Value, json};

/// Stored rows per page (Electron's `listSessions(limit = 40)`).
pub const PAGE: usize = 40;
/// The gateway's largest `limit`.
pub const MAX_PAGE: usize = 200;

/// Which listing an answer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListPage {
    /// The sessions the gateway holds open.
    Live,
    /// The first page of stored sessions (replaces what was loaded).
    First,
    /// The page after the one the cursor ended (appended).
    More,
}

/// The session list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionList {
    /// What the sidebar shows: stored and live rows merged, pinned first, then newest activity.
    pub rows: Vec<CanonicalSessionListRow>,
    /// Rows the last answers carried that did not parse (left out; the app logs them).
    pub rejected: Vec<String>,
    /// A refresh is in flight.
    pub loading: bool,
    /// The next stored page is in flight.
    pub loading_more: bool,
    /// Why the last read failed (the rows it had stay).
    pub error: Option<Text>,
    /// `error` is of reading the next page, not of a refresh.
    pub error_is_more: bool,
    /// The stored listing has pages this client has not read.
    pub more: bool,
    /// A refresh finished (both listings answered): `rows` empty before that means "not read",
    /// not "none".
    pub loaded: bool,
    /// The user asked for the next page while a refresh was in flight: it is read right after.
    pending_more: bool,
    pub(crate) generation: u64,
    /// The list changed while a refresh was in flight: refresh again when it answers.
    dirty: bool,
    /// Answers of the current refresh still to come (the live feed and the first stored page).
    awaiting: u8,
    /// The first failure of the current refresh (`error` once the refresh has finished).
    refresh_error: Option<Text>,
    live: Vec<CanonicalSessionListRow>,
    stored: Vec<CanonicalSessionListRow>,
    cursor: Option<String>,
    rejected_live: Vec<String>,
    rejected_stored: Vec<String>,
}

impl SessionList {
    /// Nothing read (another profile's list is another list). The generation keeps moving, so the
    /// answer of a read still on its way for the profile left is older than the next one.
    pub(crate) fn reset(&mut self) {
        *self = SessionList { generation: self.generation + 1, ..SessionList::default() };
    }

    /// The row for `session_id`.
    pub fn row(&self, session_id: &str) -> Option<&CanonicalSessionListRow> {
        self.rows.iter().find(|r| r.session_id == session_id)
    }

    /// A rename landed: the row shows it before the next refresh does.
    pub(crate) fn set_title(&mut self, session_id: &str, title: &str) {
        for rows in [&mut self.live, &mut self.stored] {
            for row in rows.iter_mut().filter(|r| r.session_id == session_id) {
                row.title = title.to_owned();
            }
        }
        self.merge();
    }

    /// An archive landed: the row leaves the list (archived sessions are not listed).
    pub(crate) fn remove(&mut self, session_id: &str) {
        self.live.retain(|r| r.session_id != session_id);
        self.stored.retain(|r| r.session_id != session_id);
        self.merge();
    }

    /// Stored rows first (they carry the activity time and preview), the live feed's fields laid
    /// over them (a turn running now, the model in use); a live row that is not stored yet
    /// (a session just made) is added.
    fn merge(&mut self) {
        // A stored session with no message yet, or a cron run, is not a conversation to list.
        let listed = |r: &&CanonicalSessionListRow| r.message_count > 0 && r.source.as_deref() != Some("cron");
        let mut rows: Vec<CanonicalSessionListRow> = self.stored.iter().filter(listed).cloned().collect();
        for live in &self.live {
            match rows.iter_mut().find(|r| r.session_id == live.session_id) {
                Some(row) => {
                    row.running = live.running;
                    if live.model.is_some() {
                        row.model.clone_from(&live.model);
                    }
                    if row.title.is_empty() {
                        row.title.clone_from(&live.title);
                    }
                    row.message_count = row.message_count.max(live.message_count);
                }
                None => rows.push(live.clone()),
            }
        }
        // Pinned sessions stay on top (the listing back-fills them past its window); the rest by
        // the time of their last activity. The sort is stable, so equal times keep the gateway's
        // own order.
        let activity = |r: &CanonicalSessionListRow| r.last_active_at.or(r.started_at).unwrap_or(0.0);
        rows.sort_by(|a, b| {
            let pinned = |r: &CanonicalSessionListRow| r.pinned == Some(true);
            pinned(b).cmp(&pinned(a)).then(activity(b).total_cmp(&activity(a)))
        });
        self.rows = rows;
        self.rejected = self.rejected_live.iter().chain(&self.rejected_stored).cloned().collect();
    }
}

/// How many stored rows a refresh reads: the ones already shown, within one gateway page.
fn refresh_limit(list: &SessionList) -> usize {
    list.stored.len().clamp(PAGE, MAX_PAGE)
}

/// Read the live feed and the first stored page, one refresh at a time.
pub(crate) fn refresh(state: &mut State, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let list = &mut state.sessions;
    if list.loading {
        // A change meanwhile is read once the answer is in.
        list.dirty = true;
        return;
    }
    let limit = refresh_limit(list);
    list.generation += 1;
    list.loading = true;
    // A page being read is dropped by the refresh (its answer would be of an older generation):
    // read again right after.
    list.pending_more |= std::mem::take(&mut list.loading_more);
    list.awaiting = 2;
    list.refresh_error = None;
    let generation = list.generation;
    let call = |page, params| Command::Call {
        tag: Tag::ListSessions { epoch, generation, page },
        method: "session.list",
        params,
    };
    out.push(call(ListPage::Live, json!({"scope": "live", "picker": true})));
    out.push(call(ListPage::First, json!({"scope": "stored", "picker": true, "limit": limit})));
}

/// Read the stored page after the last one read, when there is one and nothing else is in flight.
pub(crate) fn load_more(state: &mut State, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let list = &mut state.sessions;
    if list.loading && list.more {
        list.pending_more = true; // read once the refresh is in
        return;
    }
    let Some(cursor) = list.cursor.clone().filter(|_| list.more && !list.loading && !list.loading_more) else {
        return;
    };
    list.pending_more = false;
    list.loading_more = true;
    list.error = None;
    let tag = Tag::ListSessions { epoch, generation: list.generation, page: ListPage::More };
    let params = json!({"scope": "stored", "picker": true, "limit": PAGE, "cursor": cursor});
    out.push(Command::Call { tag, method: "session.list", params });
}

/// One listing's answer.
pub(crate) fn answered(
    state: &mut State,
    page: ListPage,
    generation: u64,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let list = &mut state.sessions;
    if generation != list.generation {
        return; // an older ask
    }
    let read = |answer: &Value| {
        let read = hermes_wire::rows::<CanonicalSessionListRow>(answer, "/sessions");
        let rejected = read.rejected.into_iter().map(|(i, _, why)| format!("row {i}: {why}")).collect();
        (read.rows, rejected)
    };
    match (page, result) {
        (ListPage::Live, Ok(answer)) => {
            (list.live, list.rejected_live) = read(&answer);
            list.merge();
        }
        (ListPage::First, Ok(answer)) => {
            let window = list.stored.len().clamp(PAGE, MAX_PAGE);
            let old = std::mem::take(&mut list.stored);
            (list.stored, list.rejected_stored) = read(&answer);
            let next = answer.get("next_cursor").and_then(Value::as_str).map(str::to_owned);
            // More rows were loaded than one refresh can read: the ones past the window stay (the
            // cursor then continues where they ended), so a list update never shortens the list.
            if old.len() > window {
                for row in &old[window..] {
                    if !list.stored.iter().any(|r| r.session_id == row.session_id) {
                        list.stored.push(row.clone());
                    }
                }
            } else {
                list.cursor = next;
                list.more = list.cursor.is_some();
            }
            list.merge();
        }
        (ListPage::More, Ok(answer)) => {
            let (rows, rejected) = read(&answer);
            for row in rows {
                if !list.stored.iter().any(|r| r.session_id == row.session_id) {
                    list.stored.push(row);
                }
            }
            list.rejected_stored.extend(rejected);
            list.cursor = answer.get("next_cursor").and_then(Value::as_str).map(str::to_owned);
            list.more = list.cursor.is_some();
            list.loading_more = false;
            list.error = None;
            list.merge();
        }
        (ListPage::More, Err(e)) => {
            list.loading_more = false;
            list.error = Some(e.text());
            list.error_is_more = true;
        }
        (_, Err(e)) => {
            list.refresh_error.get_or_insert(e.text());
        }
    }
    if page == ListPage::More {
        return;
    }
    list.awaiting = list.awaiting.saturating_sub(1);
    if list.awaiting == 0 {
        list.loading = false;
        // A refresh with a failed half says so and keeps the rows it had; a good one clears it.
        list.error = list.refresh_error.take();
        list.error_is_more = false;
        list.loaded = true;
        if std::mem::take(&mut list.dirty) {
            refresh(state, out);
        } else if std::mem::take(&mut list.pending_more) {
            load_more(state, out);
        }
    }
}
