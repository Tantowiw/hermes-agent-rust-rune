//! User sections in the Bots pane: a header per section (its name, how many bots, an options
//! menu to rename, move or delete it), naming a new section, the Undo bar of a deleted one, and
//! the headers as drop targets for a dragged bot.

use super::row::{self, item};
use super::{Group, Naming};
use crate::App;
use crate::forms::input_control;
use crate::widgets::{button, link};
use hermes_model::Event;
use hermes_model::roster::{RosterEvent, Section};
use rune::tok::{self, type_};
use rune::{El, TextEdit, Tx, col, el, row as hrow, text};

/// The section name field's key (it takes the focus when it opens).
const NAME_FIELD: &str = "bots-section-name";
/// The "New section" link's key.
const NEW_SECTION: &str = "bots-new-section";

/// A section's options button in a bucket (a section shows in each bucket that has members).
fn options_key(bucket: usize, id: &str) -> String {
    format!("bots-section-{bucket}-{id}-options")
}

impl App {
    /// Start naming a new section (for `member`, which moves in once it exists).
    pub fn start_new_section(&mut self, member: Option<hermes_model::roster::RowKey>) {
        self.bots_ui.menu = None;
        let back = member.as_ref().map_or_else(|| NEW_SECTION.to_owned(), row::key_of);
        self.bots_ui.naming = Some(Naming { section: None, member, edit: TextEdit::default(), back });
        self.focus_wanted = Some(NAME_FIELD.into());
    }

    pub fn start_rename_section(&mut self, bucket: usize, section: &Section) {
        self.bots_ui.section_menu = None;
        let mut edit = TextEdit::default();
        edit.replace_text(&section.name);
        let back = options_key(bucket, &section.id);
        self.bots_ui.naming = Some(Naming { section: Some(section.id.clone()), member: None, edit, back });
        self.focus_wanted = Some(NAME_FIELD.into());
    }

    /// Close the name field; the focus goes back to what opened it.
    pub fn cancel_naming(&mut self) {
        if let Some(naming) = self.bots_ui.naming.take() {
            self.focus_wanted = Some(naming.back);
        }
    }

    /// Create or rename; an empty name only closes the field. The focus goes back to what opened it.
    pub fn commit_naming(&mut self) {
        let Some(naming) = self.bots_ui.naming.take() else { return };
        self.focus_wanted = Some(naming.back.clone());
        let name = naming.edit.text.trim().to_owned();
        if name.is_empty() {
            return;
        }
        match naming.section {
            Some(id) => self.dispatch(Event::Roster(RosterEvent::RenameSection { id, name })),
            None => {
                let id = format!("sec-{}", self.new_id());
                self.dispatch(Event::Roster(RosterEvent::CreateSection { id: id.clone(), name }));
                if let Some(member) = naming.member {
                    self.move_bot(&member, Some(id));
                }
                self.focus_wanted = Some(naming.back);
            }
        }
    }

    /// Move a section up or down; the focus stays on its options.
    pub fn move_section(&mut self, bucket: usize, id: &str, delta: i64) {
        self.bots_ui.section_menu = None;
        self.dispatch(Event::Roster(RosterEvent::MoveSection { id: id.to_owned(), delta }));
        self.focus_wanted = Some(options_key(bucket, id));
    }

    /// Delete a section; the focus goes to its Undo.
    pub fn delete_section(&mut self, id: &str) {
        self.bots_ui.section_menu = None;
        self.dispatch(Event::Roster(RosterEvent::DeleteSection { id: id.to_owned() }));
        self.focus_wanted = Some(format!("bots-undo-{id}-button"));
    }

    /// Undo a delete; the focus goes to the section's options in the first bucket that shows it.
    pub fn undo_section_delete(&mut self, id: &str) {
        self.dispatch(Event::Roster(RosterEvent::UndoSectionDelete { id: id.to_owned() }));
        let shown = super::drawn_zones(self).into_iter().find(|z| z.split_once(':').is_some_and(|(_, x)| x == id));
        let bucket = shown.and_then(|z| z.split_once(':').and_then(|(b, _)| b.parse().ok())).unwrap_or(0);
        self.focus_wanted = Some(options_key(bucket, id));
    }
}

/// The Undo bar of each section deleted within its undo window.
pub fn undo_bars(s: &App) -> Vec<El> {
    let t = tok::theme(s.dark);
    s.model
        .roster
        .pending_deletes
        .values()
        .filter(|d| !d.undo_expired && !s.model.roster.sections.iter().any(|x| x.id == d.section.id))
        .map(|d| {
            let id = d.section.id.clone();
            let words = tf!(s, "bots.deleted", name = d.section.name);
            hrow()
                .key(format!("bots-undo-{id}"))
                .role("status")
                .label(&words)
                .w_full()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(8.0)
                .items_center()
                .fill(t.control_off)
                .child(text(words.clone()).wrap().font(type_::LABEL).color(t.text).grow(1.0).min_w(0.0))
                .child(link(format!("bots-undo-{id}-button"), t!(s, "bots.undo"), s.dark, move |s: &mut App| {
                    s.undo_section_delete(&id)
                }))
        })
        .collect()
}

/// A group: its header (when the pane has sections) and its rows.
pub fn group_view(s: &App, bucket: usize, group: Group, sectioned: bool) -> El {
    let zone = group.section.as_ref().map_or_else(String::new, |x| x.id.clone());
    let mut out = col().key(format!("bots-group-{bucket}-{zone}")).w_full().gap(0.0);
    if sectioned {
        out = out.child(header(s, bucket, group.section.as_ref(), group.rows.len()));
    }
    for row in &group.rows {
        out = out.child(row::view(s, row));
    }
    out
}

/// A section header (`None`: the "no section" one). It reports where it is so a dragged bot can
/// drop on it, and lights up while one is over it.
fn header(s: &App, bucket: usize, section: Option<&Section>, count: usize) -> El {
    let t = tok::theme(s.dark);
    let zone = super::zone(bucket, section.map_or("", |x| x.id.as_str()));
    let name = section.map_or_else(|| t!(s, "bots.no_section").to_owned(), |x| x.name.clone());
    let over = s.bots_ui.drag.as_ref().is_some_and(|(_, z)| z.as_deref() == Some(zone.as_str()));
    let label = tn!(s, "bots.section_count", count as u64, name = name);
    let reported = zone.clone();
    let mut head = hrow()
        .key(format!("bots-section-{bucket}-{}", section.map_or("", |x| x.id.as_str())))
        .role("heading")
        .label(&label)
        .w_full()
        .px(8.0)
        .h(28.0)
        .gap(6.0)
        .radius(6.0)
        .items_center()
        .on_layout(move |s: &mut App, rect| {
            s.bots_ui.zones.insert(reported.clone(), rect);
        })
        .child(text(name.clone()).truncate().font(type_::LABEL).color(t.text_secondary).grow(1.0).min_w(0.0))
        .child(text(s.i18n.integer(count as i64)).font(type_::LABEL).color(t.text_secondary));
    if over {
        head = head.fill(t.hover).description(tf!(s, "bots.drop_here", section = name));
    }
    let Some(section) = section else { return head };
    let mut out = col().w_full().gap(2.0).child(head.child(section_options(s, bucket, section)));
    if s.bots_ui.section_menu == Some((bucket, section.id.clone())) {
        out = out.child(section_menu(s, bucket, section));
    }
    out
}

fn section_options(s: &App, bucket: usize, section: &Section) -> El {
    let t = tok::theme(s.dark);
    let open = s.bots_ui.section_menu == Some((bucket, section.id.clone()));
    let which = (bucket, section.id.clone());
    let d = || el().w(3.0).h(3.0).radius(1.5).fill(t.text_secondary);
    el().key(options_key(bucket, &section.id))
        .role("button")
        .label(tf!(s, "bots.section_options", name = section.name))
        .expanded(open)
        .has_popup(rune::HasPopup::Menu)
        .focusable(true)
        .press_on_return()
        .w(24.0)
        .h(22.0)
        .radius(6.0)
        .center()
        .hover_fill(t.hover)
        .on_press(move |s: &mut App| {
            if s.bots_ui.section_menu.as_ref() == Some(&which) {
                s.bots_ui.section_menu = None;
            } else {
                s.bots_ui.section_menu = Some(which.clone());
                // The focus on its first item, so leaving the menu closes it.
                s.focus_wanted = Some(format!("bots-section-{}-{}-rename", which.0, which.1));
            }
        })
        .on_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut Tx| row::close_on_escape(&mut s.bots_ui.section_menu, ev))
        .child(hrow().gap(2.0).child(d()).child(d()).child(d()))
}

fn section_menu(s: &App, bucket: usize, section: &Section) -> El {
    let t = tok::theme(s.dark);
    let key = |what: &str| format!("bots-section-{bucket}-{}-{what}", section.id);
    let (rename, up, down, delete) = (section.clone(), section.id.clone(), section.id.clone(), section.id.clone());
    col()
        .key(key("menu"))
        .role("menu")
        .label(t!(s, "bots.section_menu"))
        .focus_group()
        .gap(2.0)
        .px(8.0)
        .py(4.0)
        .radius(8.0)
        .fill(t.card)
        .on_focus_within_change(|s: &mut App, within, _: &mut Tx| {
            if !within {
                s.bots_ui.section_menu = None;
            }
        })
        .on_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut Tx| row::close_on_escape(&mut s.bots_ui.section_menu, ev))
        .child(item(key("rename"), t!(s, "bots.rename"), s.dark, move |s| s.start_rename_section(bucket, &rename)))
        .child(item(key("up"), t!(s, "bots.move_up"), s.dark, move |s| s.move_section(bucket, &up, -1)))
        .child(item(key("down"), t!(s, "bots.move_down"), s.dark, move |s| s.move_section(bucket, &down, 1)))
        .child(item(key("delete"), t!(s, "bots.delete_section"), s.dark, move |s| s.delete_section(&delete)))
}

/// The name field of a new section or a rename: Return saves, Escape cancels.
pub fn naming_field(s: &App) -> El {
    let Some(naming) = &s.bots_ui.naming else { return col() };
    let renaming = naming.section.is_some();
    let field = input_control(&naming.edit, NAME_FIELD, t!(s, "bots.section_name"), s.dark)
        // The field is only drawn while a name is typed; an edit landing after it closed goes to
        // the search field rather than nowhere.
        .on_edit(|s: &mut App| match &mut s.bots_ui.naming {
            Some(naming) => &mut naming.edit,
            None => &mut s.bots_ui.search,
        })
        .on_input_key(|s: &mut App, ev: &rune::KeyEvent, _: &mut Tx| match ev.key {
            rune::Key::Enter => {
                s.commit_naming();
                true
            }
            rune::Key::Escape => {
                s.cancel_naming();
                true
            }
            _ => false,
        });
    let commit = if renaming { t!(s, "bots.save") } else { t!(s, "bots.create") };
    col().key("bots-naming").w_full().gap(6.0).px(8.0).py(4.0).child(field).child(
        hrow().gap(8.0).child(button("bots-naming-commit", commit, s.dark, |s| s.commit_naming())).child(link(
            "bots-naming-cancel",
            t!(s, "bots.cancel"),
            s.dark,
            |s| s.cancel_naming(),
        )),
    )
}

/// "New section" at the end of the pane, or its name field while one is being named.
pub fn new_section_control(s: &App) -> El {
    if s.bots_ui.naming.as_ref().is_some_and(|n| n.section.is_none()) {
        return naming_field(s);
    }
    hrow().child(link(NEW_SECTION, t!(s, "bots.new_section"), s.dark, |s| s.start_new_section(None)))
}
