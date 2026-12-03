//! The Bots tab of the sidebar: the roster of `hermes_model::roster`.
//!
//! - `bots.rs` (this file): the view's own state, the actions the pane's controls take, the
//!   toolbar (search, filter, hidden bots) and the grouping of rows: by connection when more than
//!   one has bots, then by user section, then "no section".
//! - [`row`]: one bot row (initials, name, last message and when, unread dot, connection mark)
//!   and its options menu (hide, move to a section).
//! - [`sections`]: a section's header and options (rename, move, delete with Undo), naming a new
//!   section, and dragging a bot onto a section header (Escape cancels the drag).
//!
//! Rows of a connection that is not in use are passive: what was last read from it. Opening one
//! says which connection to switch to instead of dialling it, and nothing is written to it.

pub mod row;
pub mod sections;

use crate::App;
use crate::forms::{input_control, segmented};
use crate::widgets::{dot, muted};
use hermes_model::Event;
use hermes_model::roster::{
    self, Availability, RosterEvent, RosterFilter, Row, RowKey, Section, SidebarTab, effective_sections,
    matches_filter, matches_search, row_section,
};
use rune::tok::{self, type_};
use rune::{El, ScrollSpec, TextEdit, col, row as hrow, text};
use std::collections::BTreeMap;

/// What only the Bots pane needs.
#[derive(Default)]
pub struct BotsUi {
    pub search: TextEdit,
    /// The bot whose options menu is open.
    pub menu: Option<RowKey>,
    /// The section whose options menu is open: (bucket, section id).
    pub section_menu: Option<(usize, String)>,
    /// A section name being typed: a new one, or a rename.
    pub naming: Option<Naming>,
    /// The bot being dragged, and the header it is over (a [`zone`] key).
    pub drag: Option<(RowKey, Option<String>)>,
    /// Where each section header is in the window, by [`zone`] key, as layout last reported it: a
    /// drag drops onto the one under the pointer.
    pub zones: BTreeMap<String, [f32; 4]>,
    /// The bot pressed that has no chat to open yet (it says so).
    pub no_chat: Option<RowKey>,
    /// The wall clock in Unix seconds ("Active now", "2m"): the platform sets it every frame.
    pub now: f64,
}

/// A section name being typed.
pub struct Naming {
    /// The control the focus goes back to when the field closes.
    pub back: String,
    /// The section renamed (`None`: a new one).
    pub section: Option<String>,
    /// The bot the new section is made for (it moves in once the section exists).
    pub member: Option<RowKey>,
    pub edit: TextEdit,
}

/// A group of rows under one header.
pub struct Group {
    /// `None`: the "no section" group.
    pub section: Option<Section>,
    pub rows: Vec<Row>,
}

/// A connection's bucket (one bucket, unlabelled, when only one connection has bots).
pub struct Bucket {
    pub label: Option<String>,
    pub groups: Vec<Group>,
}

impl App {
    pub fn bots_tab(&mut self, tab: SidebarTab) {
        self.bots_ui.menu = None;
        self.dispatch(Event::Roster(RosterEvent::Tab(tab)));
    }

    /// The pane's search field follows what was typed (the model filters by it).
    pub(crate) fn sync_bot_search(&mut self) {
        if self.bots_ui.search.text != self.model.roster.search {
            let text = self.bots_ui.search.text.clone();
            self.dispatch(Event::Roster(RosterEvent::Search(text)));
        }
    }

    /// Open the bot's canonical chat; a bot of a connection not in use says so instead.
    pub fn open_bot(&mut self, key: &RowKey) {
        self.bots_ui.menu = None;
        self.dispatch(Event::Roster(RosterEvent::Open { connection: key.0.clone(), profile: key.1.clone() }));
        let row = roster::merge(&self.model).into_iter().find(|r| r.connection == key.0 && r.profile == key.1);
        let canonical = row.as_ref().and_then(|r| r.canonical.clone());
        self.bots_ui.no_chat = row.filter(|r| r.canonical.is_none() && r.connection == key.0).map(|_| key.clone());
        // On a narrow window the chat takes the screen, also when it was already the open one.
        let open = self.model.active_session.as_deref();
        if canonical.is_some_and(|c| open == Some(c.resolved_id.as_str()) || open == Some(c.id.as_str())) {
            self.show_sessions = false;
        }
    }

    /// Hide or show a bot; the focus goes back to its row.
    pub fn hide_bot(&mut self, key: &RowKey, hidden: bool) {
        self.bots_ui.menu = None;
        let (connection, profile) = key.clone();
        self.dispatch(Event::Roster(RosterEvent::Hide { connection, profile, hidden }));
        self.focus_wanted = Some(row::key_of(key));
    }

    /// Move a bot into a section (or out of its own); the focus goes back to its row.
    pub fn move_bot(&mut self, key: &RowKey, section: Option<String>) {
        self.bots_ui.menu = None;
        let (connection, profile) = key.clone();
        self.dispatch(Event::Roster(RosterEvent::MoveToSection { connection, profile, section }));
        self.focus_wanted = Some(row::key_of(key));
    }

    /// Switch the window to `connection` (a passive bot's "switch" link: the user's choice).
    pub fn switch_to(&mut self, connection: &str) {
        let connection_id = (connection != "local").then(|| connection.to_owned());
        self.dispatch(Event::SelectConnection { connection_id });
    }

    pub fn set_bot_filter(&mut self, filter: RosterFilter) {
        self.dispatch(Event::Roster(RosterEvent::Filter(filter)));
    }

    pub fn toggle_hidden_bots(&mut self) {
        self.dispatch(Event::Roster(RosterEvent::ToggleHidden));
    }

    /// Whether `row` is the bot whose live turn the window shows now.
    pub fn focused_owner(&self, row: &Row) -> bool {
        let Some(open) = self.active() else { return false };
        open.running
            && row.connection == roster::active_connection_id(&self.model)
            && row.canonical.as_ref().is_some_and(|c| c.resolved_id == open.session_id || c.id == open.session_id)
    }

    /// The rows the pane shows: hidden ones only when asked for, then the search and the filter.
    pub fn visible_bots(&self) -> Vec<Row> {
        let r = &self.model.roster;
        roster::merge(&self.model)
            .into_iter()
            .filter(|row| r.show_hidden || !row.meta.hidden)
            .filter(|row| matches_search(row, &self.bots_ui.search.text))
            .filter(|row| matches_filter(row, r.filter, self.bots_ui.now, self.focused_owner(row)))
            .collect()
    }

    /// A hidden bot has new mail or is at work (the eye gets a dot).
    pub fn hidden_activity(&self) -> bool {
        roster::merge(&self.model).iter().any(|row| row.meta.hidden && (row.unread || row.active_now(self.bots_ui.now)))
    }
}

/// A connection's name in the window's language (the roster keeps the English one for its
/// handles).
pub fn connection_label(s: &App, row: &Row) -> String {
    s.model
        .connections
        .iter()
        .find(|c| c.id == row.connection)
        .map_or_else(|| row.connection_label.clone(), |c| s.say(&c.label))
}

/// A drop target's key: a header is drawn once per bucket (`""`: the "no section" header).
pub fn zone(bucket: usize, section: &str) -> String {
    format!("{bucket}:{section}")
}

/// The drop targets drawn now.
pub fn drawn_zones(s: &App) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for (i, bucket) in buckets(s, s.visible_bots()).into_iter().enumerate() {
        if bucket.groups.iter().any(|g| g.section.is_some()) {
            for group in &bucket.groups {
                out.insert(zone(i, group.section.as_ref().map_or("", |x| x.id.as_str())));
            }
        }
    }
    out
}

/// The rows grouped for drawing.
pub fn buckets(s: &App, rows: Vec<Row>) -> Vec<Bucket> {
    let all = roster::merge(&s.model);
    let sections = effective_sections(&s.model.roster, &all);
    let mut connections: Vec<(String, String)> = Vec::new();
    for row in &rows {
        if !connections.iter().any(|(id, _)| *id == row.connection) {
            connections.push((row.connection.clone(), connection_label(s, row)));
        }
    }
    let labelled = connections.len() > 1;
    let active = roster::active_connection_id(&s.model);
    connections
        .into_iter()
        .map(|(id, label)| {
            let mine: Vec<Row> = rows.iter().filter(|r| r.connection == id).cloned().collect();
            // Empty sections stay reachable (drop targets) in the bucket of the connection in use.
            let keep_empty = !labelled || id == active;
            Bucket {
                label: labelled.then(|| tf!(s, "bots.connection_group", connection = label)),
                groups: groups(s, &sections, mine, keep_empty),
            }
        })
        .collect()
}

fn groups(s: &App, sections: &[Section], rows: Vec<Row>, keep_empty: bool) -> Vec<Group> {
    let mut out = Vec::new();
    let mut rest = rows;
    for section in sections {
        let (inside, outside): (Vec<Row>, Vec<Row>) =
            rest.into_iter().partition(|r| row_section(&s.model.roster, r).as_deref() == Some(section.id.as_str()));
        rest = outside;
        if !inside.is_empty() || keep_empty {
            out.push(Group { section: Some(section.clone()), rows: inside });
        }
    }
    if !rest.is_empty() {
        out.push(Group { section: None, rows: rest });
    }
    out
}

/// The sidebar's Sessions | Bots switch.
pub fn tabs(s: &App) -> El {
    let current = match s.model.roster.tab {
        SidebarTab::Sessions => "sessions",
        SidebarTab::Bots => "bots",
    };
    let options = [
        ("sessions".to_owned(), t!(s, "bots.tab.sessions").to_owned()),
        ("bots".to_owned(), t!(s, "bots.tab.bots").to_owned()),
    ];
    segmented("sidebar-tab", t!(s, "bots.tabs"), current, &options, s.dark, |s, value| {
        s.bots_tab(if value == "bots" { SidebarTab::Bots } else { SidebarTab::Sessions })
    })
}

/// The Bots pane: toolbar, the undo bar of a deleted section, the grouped rows.
pub fn pane(s: &App) -> El {
    let mut out = col().key("bots").w_full().grow(1.0).shrink().gap(8.0).child(toolbar(s));
    out = out.children(sections::undo_bars(s));
    // A name is typed at the top of the pane, new or renamed: at the end of a long list the field
    // would sit under the sidebar's footer, out of view.
    if s.bots_ui.naming.is_some() {
        out = out.child(sections::naming_field(s));
    }
    if let Some((key, why)) = &s.model.roster.pref_error {
        out = out.child(crate::forms::alert(&format!("bots-pref-error-{key}"), s.say(why), s.dark));
    }
    out.child(body(s))
}

fn toolbar(s: &App) -> El {
    let t = tok::theme(s.dark);
    let search = input_control(&s.bots_ui.search, "bots-search", t!(s, "bots.search"), s.dark)
        .placeholder(t!(s, "bots.search"), t.text_secondary)
        .on_edit(|s: &mut App| &mut s.bots_ui.search);
    let current = match s.model.roster.filter {
        RosterFilter::All => "all",
        RosterFilter::Active => "active",
        RosterFilter::Recent => "recent",
    };
    let options = [
        ("all".to_owned(), t!(s, "bots.filter.all").to_owned()),
        ("active".to_owned(), t!(s, "bots.filter.active").to_owned()),
        ("recent".to_owned(), t!(s, "bots.filter.recent").to_owned()),
    ];
    let filter = segmented("bots-filter", t!(s, "bots.filter"), current, &options, s.dark, |s, value| {
        let filter = match value.as_str() {
            "active" => RosterFilter::Active,
            "recent" => RosterFilter::Recent,
            _ => RosterFilter::All,
        };
        s.set_bot_filter(filter);
    });
    col()
        .key("bots-toolbar")
        .w_full()
        .gap(6.0)
        .child(search)
        .child(hrow().w_full().gap(6.0).items_center().flex_wrap().child(filter.grow(1.0)).child(hidden_toggle(s)))
}

/// The eye: show or hide hidden bots; a dot when a hidden bot has new activity.
fn hidden_toggle(s: &App) -> El {
    let t = tok::theme(s.dark);
    let on = s.model.roster.show_hidden;
    let activity = s.hidden_activity();
    let label = match (on, activity) {
        (true, _) => t!(s, "bots.hide_hidden"),
        (false, true) => t!(s, "bots.show_hidden_activity"),
        (false, false) => t!(s, "bots.show_hidden"),
    };
    let mut eye = hrow()
        .key("bots-hidden")
        .role("button")
        .label(label)
        .checked(on)
        .focusable(true)
        .press_on_return()
        .w(30.0)
        .h(28.0)
        .radius(7.0)
        .center()
        .fill(if on { crate::look::look(s.dark).selected } else { t.card })
        .hover_fill(t.hover)
        .on_press(|s: &mut App| s.toggle_hidden_bots())
        .child(eye_shape(s.dark));
    if activity {
        eye = eye.child(dot(tok::accent(3, s.dark)));
    }
    eye
}

/// An eye drawn with shapes (a glyph would fall back to a system font).
fn eye_shape(dark: bool) -> El {
    let t = tok::theme(dark);
    rune::el()
        .w(16.0)
        .h(10.0)
        .radius(5.0)
        .border(1.5, t.text_secondary)
        .center()
        .child(rune::el().w(4.0).h(4.0).radius(2.0).fill(t.text_secondary))
}

/// Why there is nothing to list, or the grouped rows.
fn body(s: &App) -> El {
    let rows = s.visible_bots();
    if rows.is_empty() {
        return col()
            .key("bots-list")
            .w_full()
            .gap(6.0)
            // No "New section" here: with no bot listed there is nothing to file in it.
            .child(muted(empty_reason(s), s.dark));
    }
    let mut list = col().key("bots-list").w_full().gap(4.0);
    if let Some(note) = source_note(s) {
        list = list.child(muted(note, s.dark).key("bots-source-note"));
    }
    for (i, bucket) in buckets(s, rows).into_iter().enumerate() {
        list = list.child(bucket_view(s, i, bucket));
    }
    list = list.child(sections::new_section_control(s));
    col().key("bots-scroll").w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: false }).child(list)
}

fn bucket_view(s: &App, index: usize, bucket: Bucket) -> El {
    let t = tok::theme(s.dark);
    let mut out = col().key(format!("bots-bucket-{index}")).w_full().gap(2.0);
    if let Some(label) = &bucket.label {
        out = out.role("group").label(label).child(
            text(label.clone()).key(format!("bots-bucket-{index}-label")).font(type_::LABEL).color(t.text_secondary),
        );
    }
    let sectioned = bucket.groups.iter().any(|g| g.section.is_some());
    for group in bucket.groups {
        out = out.child(sections::group_view(s, index, group, sectioned));
    }
    out
}

/// The connection in use could not list its bots: say why above what was read before.
fn source_note(s: &App) -> Option<String> {
    let source = s.model.roster.sources.get(&roster::active_connection_id(&s.model))?;
    if source.unsupported {
        return Some(t!(s, "bots.unsupported").to_owned());
    }
    let why = source.error.as_ref().filter(|_| source.availability == Availability::Ready)?;
    Some(tf!(s, "bots.read_failed", why = s.say(why)))
}

fn empty_reason(s: &App) -> String {
    if let Some(note) = source_note(s) {
        return note;
    }
    let source = s.model.roster.sources.get(&roster::active_connection_id(&s.model));
    let any = !roster::merge(&s.model).is_empty();
    if any {
        t!(s, "bots.no_match").to_owned()
    } else if source.is_some_and(|src| src.ever_ready) {
        t!(s, "bots.empty").to_owned()
    } else {
        t!(s, "bots.after_ready").to_owned()
    }
}

/// "now", "5m", "3h", "2d" since `at` (Unix seconds).
pub fn ago(s: &App, at: f64) -> String {
    let secs = (s.bots_ui.now - at).max(0.0);
    let n = |v: f64| s.i18n.integer(v.floor() as i64);
    if secs < 60.0 {
        t!(s, "bots.time.now").to_owned()
    } else if secs < 3_600.0 {
        tf!(s, "bots.time.minutes", n = n(secs / 60.0))
    } else if secs < 86_400.0 {
        tf!(s, "bots.time.hours", n = n(secs / 3_600.0))
    } else {
        tf!(s, "bots.time.days", n = n(secs / 86_400.0))
    }
}
