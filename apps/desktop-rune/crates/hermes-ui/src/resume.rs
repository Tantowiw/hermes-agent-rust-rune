//! `/resume`: pick a saved session from the list this client has read (the sidebar's rows, so
//! nothing is asked of the gateway). The words typed after the command fill the filter; a row
//! matches when its title, what it opened with, or its id has every word. Like the model picker it
//! is a dialog the keyboard owns: the filter has the focus, Down goes to the first row, the arrows
//! walk the list, Return opens one and Escape closes it.

use crate::forms::input_control;
use crate::sidebar::{row_detail, row_title};
use crate::widgets::{button, muted};
use crate::{App, Menu};
use hermes_wire::types::CanonicalSessionListRow;
use rune::tok::{self, type_};
use rune::{El, GrowthSpec, ScrollSpec, TextEdit, col, el, row, text};
use std::borrow::Cow;
use std::rc::Rc;

const ROW_HEIGHT: f32 = 46.0;

/// The rows of the session list that have every word of `query` (case aside), in the list's order.
pub fn matching<'a>(s: &'a App, query: &str) -> Vec<&'a CanonicalSessionListRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    s.model
        .sessions
        .rows
        .iter()
        .filter(|r| {
            let hay = format!("{} {} {}", row_title(s, r), r.preview.as_deref().unwrap_or_default(), r.session_id)
                .to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect()
}

impl App {
    /// Open the picker with `query` in its filter.
    pub fn open_resume(&mut self, query: &str) {
        self.close_popover();
        self.menu = Menu::Resume;
        self.resume_filter = TextEdit::default();
        self.resume_filter.replace_text(query);
        let end = self.resume_filter.text.len();
        self.resume_filter.anchor = end;
        self.resume_filter.focus = end;
    }

    pub fn close_resume(&mut self) {
        if self.menu == Menu::Resume {
            self.menu = Menu::Closed;
            self.resume_filter = TextEdit::default();
        }
    }

    /// Open `session_id` and close the picker.
    pub fn resume(&mut self, session_id: &str) {
        self.close_resume();
        self.open_session(session_id);
    }

    /// Return in the filter opens the first row.
    fn resume_first(&mut self) {
        let first = matching(self, &self.resume_filter.text).first().map(|r| r.session_id.clone());
        if let Some(id) = first {
            self.resume(&id);
        }
    }
}

fn frame(panel: El) -> El {
    col()
        .key("resume-overlay")
        .w_full()
        .h_full()
        .absolute(0.0, 0.0)
        .padding(16.0)
        .center()
        .fill(rune::Color::BLACK.alpha(0.28))
        .child(panel)
}

/// The overlay while the picker is open.
pub fn overlay(s: &App) -> Option<El> {
    if s.menu != Menu::Resume {
        return None;
    }
    let t = tok::theme(s.dark);
    let mut panel = col()
        .key("resume-menu")
        .role("dialog")
        .label(t!(s, "resume.title"))
        .modal(true, App::close_resume)
        .w_full()
        .max_w(440.0)
        .max_h(520.0)
        // In a window shorter than the panel, the list gives way (it scrolls), not the button.
        .shrink()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.card);
    let rows: Vec<String> = matching(s, &s.resume_filter.text).iter().map(|r| r.session_id.clone()).collect();
    let first = rows.first().map(|id| format!("resume-{id}"));
    let filter = input_control(&s.resume_filter, "resume-filter", t!(s, "resume.filter"), s.dark)
        .placeholder(t!(s, "resume.filter"), t.text_secondary)
        .autofocus()
        .on_edit(|s: &mut App| &mut s.resume_filter)
        .on_submit(|s: &mut App, _| s.resume_first())
        .on_input_key(move |_: &mut App, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
            if ev.key == rune::Key::Down
                && let Some(first) = &first
            {
                tx.focus(first.clone(), true);
                return true;
            }
            false
        });
    panel = panel.child(filter);
    if rows.is_empty() {
        let message = if !s.model.sessions.loaded {
            t!(s, "sidebar.loading_sessions")
        } else if s.resume_filter.text.trim().is_empty() {
            t!(s, "resume.none")
        } else {
            t!(s, "resume.empty")
        };
        panel = panel.child(muted(message, s.dark).key("resume-empty"));
    } else {
        let count = rows.len();
        let ids = Rc::new(rows);
        let for_keys = ids.clone();
        panel = panel.child(
            col()
                .key("resume-list")
                .w_full()
                .max_h(330.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("resume-rows")
                        .role("listbox")
                        .label(t!(s, "resume.title"))
                        .focus_group()
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            count,
                            ROW_HEIGHT,
                            move |_: &App, i| {
                                for_keys
                                    .get(i)
                                    .map_or(Cow::Borrowed("resume-none"), |id| Cow::Owned(format!("resume-{id}")))
                            },
                            move |s: &App, i| ids.get(i).map_or_else(el, |id| session_row(s, id)),
                        ),
                ),
        );
    }
    panel = panel.child(button("resume-close", t!(s, "resume.close"), s.dark, App::close_resume));
    Some(frame(panel))
}

fn session_row(s: &App, session_id: &str) -> El {
    let t = tok::theme(s.dark);
    let Some(r) = s.model.sessions.row(session_id) else { return el() };
    let title = row_title(s, r);
    let id = session_id.to_owned();
    row()
        .key(format!("resume-{session_id}"))
        .role("option")
        .label(title.clone())
        .checked(s.model.active_session.as_deref() == Some(session_id))
        .focusable(true)
        .press_on_return()
        .focus_fill(t.hover)
        .hover_fill(t.hover)
        .on_press(move |s: &mut App| s.resume(&id))
        .w_full()
        .px(10.0)
        .h(ROW_HEIGHT - 2.0)
        .radius(6.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(text(title).truncate().color(t.text))
                .child(text(row_detail(s, r)).truncate().font(type_::LABEL).color(t.text_secondary)),
        )
}
