//! Languages and input methods: every scene in English and in the pseudo locale (what no longer
//! fits, what is still English), the catalog's placeholders, and composing Japanese, Mandarin and
//! Korean in every field that takes text.

use super::*;

// ── languages ───────────────────────────────────────────────────────────────────────────────

/// What in `rt` (already laid out, in a window of `size`) does not fit where it is drawn:
/// - a text element not meant to be cut (`truncate()`) whose laid-out text is wider or taller than
///   its own box, or that its ancestors clip on the sides;
/// - a text or a control that sticks out of the content box of an ancestor (a label in a row is
///   as wide as its words, so its own box always "fits": the row or the column is where it shows)
///   or out of the window;
/// - a scroll viewport with no height left (what it holds cannot be seen at all).
///
/// An ancestor that scrolls sideways may hold wider content; an element on its way out is not
/// judged; nor is the estimated extent of a virtual list.
fn unfit<S: 'static>(rt: &Runtime<S>, size: (f32, f32)) -> Vec<String> {
    let all = rt.elements();
    let mut out = Vec::new();
    let name = |e: &rune::runtime::ElementInfo| e.key.clone().unwrap_or(e.path.clone());
    for e in &all {
        if e.exiting || e.virtual_extent {
            continue;
        }
        if e.scroll_axes[1] && e.rect[3] < 1.0 && e.rect[2] > 0.0 {
            out.push(format!("{} viewport: {:.0} pt tall", name(e), e.rect[3]));
            continue;
        }
        let shown = e.text.as_deref().filter(|t| !t.trim().is_empty() && e.text_size.is_some());
        if shown.is_none() && !e.focusable {
            continue;
        }
        let what =
            shown.map_or_else(|| format!("[{}]", e.role), |t| format!("{:?}", t.chars().take(40).collect::<String>()));
        if let (Some(_), Some(laid_out)) = (shown, e.text_size)
            && !e.truncate
        {
            let room_w = e.rect[2] - e.inset[0] - e.inset[2];
            let room_h = e.rect[3] - e.inset[1] - e.inset[3];
            let mut ancestors = std::iter::successors(e.parent, |&i| all[i].parent);
            let scrolls_sideways = ancestors.any(|i| all[i].scroll_axes[0]);
            let clipped_sideways = e.visible[2] < e.rect[2] - 1.0 && e.visible[3] > 0.0 && !scrolls_sideways;
            if laid_out[0] > room_w + 1.0 || laid_out[1] > room_h + 1.0 || clipped_sideways {
                out.push(format!(
                    "{} {what}: text {:.0}x{:.0} in {:.0}x{:.0} (visible {:.0} wide)",
                    name(e),
                    laid_out[0],
                    laid_out[1],
                    room_w,
                    room_h,
                    e.visible[2]
                ));
                continue;
            }
        }
        if e.rect[2] <= 0.0 || e.visible[3] <= 0.0 {
            continue; // nothing drawn (scrolled away vertically, or collapsed)
        }
        let (left, right) = (e.rect[0], e.rect[0] + e.rect[2]);
        if left < -1.0 || right > size.0 + 1.0 {
            out.push(format!("{} {what}: {left:.0}..{right:.0} outside the window's 0..{:.0}", name(e), size.0));
            continue;
        }
        // Below the window's bottom with nothing to scroll it into view.
        let bottom = e.rect[1] + e.rect[3];
        let scrolls_down = std::iter::successors(e.parent, |&i| all[i].parent).any(|i| all[i].scroll_axes[1]);
        if bottom > size.1 + 1.0 && !scrolls_down {
            out.push(format!("{} {what}: its bottom {bottom:.0} is below the window's {:.0}", name(e), size.1));
            continue;
        }
        let mut parent = e.parent;
        while let Some(index) = parent {
            let p = &all[index];
            parent = p.parent;
            if p.scroll_axes[0] {
                break; // content wider than a sideways scroller is what it scrolls
            }
            let (inner_left, inner_right) = (p.rect[0] + p.inset[0], p.rect[0] + p.rect[2] - p.inset[2]);
            if left < inner_left - 1.0 || right > inner_right + 1.0 {
                out.push(format!(
                    "{} {what}: {left:.0}..{right:.0} sticks out of {} ({inner_left:.0}..{inner_right:.0})",
                    name(e),
                    name(p)
                ));
                break;
            }
        }
    }
    out
}

/// A scene rendered in `locale` at `size`, judged by [`unfit`].
fn text_that_does_not_fit(build: fn(&mut App), locale: &str, size: (f32, f32)) -> Vec<String> {
    let fake = Fake::default();
    let mut app = App::default();
    assert!(app.set_locale(locale), "the {locale} locale exists");
    app.set_port(Box::new(fake));
    build(&mut app);
    app.poll();
    let mut rt = Runtime::new(app, app_view, size, Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    rt.frame(0.5);
    unfit(&rt, size)
}

/// What [`unfit`] finds in `view` in a 200×200 window.
fn judged(view: fn() -> El) -> Vec<String> {
    let mut rt =
        Runtime::new(view, |view: &fn() -> El, _| view(), (200.0, 200.0), Env { system_dark: false, scale: 1.0 });
    rt.frame(0.0);
    rt.frame(0.5);
    unfit(&rt, (200.0, 200.0))
}

const LONG: &str = "a sentence much too long for the box it is in";

#[test]
fn the_fit_check_sees_text_that_is_cut_and_leaves_alone_what_wraps_or_truncates_on_purpose() {
    use rune::{col, text};
    assert!(!judged(|| col().w(60.0).child(text(LONG))).is_empty(), "neither wrapped nor truncated, and too wide");
    assert!(judged(|| col().w(60.0).child(text(LONG).wrap())).is_empty(), "wrapped text grows downward");
    assert!(judged(|| col().w(60.0).child(text(LONG).truncate())).is_empty(), "truncated on purpose");
    assert!(!judged(|| col().w(60.0).child(text("words").h(4.0))).is_empty(), "too tall for its box");
}

#[test]
fn the_fit_check_sees_a_label_wider_than_its_row_its_centred_parent_or_the_window() {
    use rune::{col, el, row, text};
    // About 150 pt of text: it fits the 200 pt window, not a 100 pt column. (The window's root
    // always fills the window, so each case sits in a column of its own.)
    const MEDIUM: &str = "a label of some length";
    // A label in a row or a centred column is as wide as its words: its own box always fits,
    // and only the parent shows the overflow.
    let in_row = judged(|| col().child(col().w(100.0).child(row().child(text(MEDIUM)))));
    assert!(in_row.iter().any(|f| f.contains("sticks out")), "a label in a row, wider than the column: {in_row:?}");
    let centred = judged(|| col().items_center().child(col().w(100.0).center().child(text(MEDIUM))));
    assert!(centred.iter().any(|f| f.contains("sticks out")), "a label in a centred column: {centred:?}");
    let padded = judged(|| col().child(col().w(170.0).px(20.0).child(row().child(text(MEDIUM)))));
    assert!(padded.iter().any(|f| f.contains("sticks out")), "a label running into its parent's padding: {padded:?}");
    let off = judged(|| row().child(el().w(190.0).h(10.0)).child(text("words")));
    assert!(off.iter().any(|f| f.contains("outside the window")), "past the window's edge: {off:?}");
    let below = judged(|| col().child(el().w(10.0).h(195.0)).child(text("words")));
    assert!(below.iter().any(|f| f.contains("below the window")), "past the window's bottom: {below:?}");
    let scrolled = judged(|| {
        col()
            .h_full()
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(el().w(10.0).h(195.0))
            .child(text("words"))
    });
    assert!(scrolled.is_empty(), "a scroller brings it into view: {scrolled:?}");
    let control = judged(|| {
        row()
            .child(el().w(190.0).h(10.0))
            .child(el().key("x").role("button").label("x").focusable(true).w(40.0).h(20.0))
    });
    assert!(control.iter().any(|f| f.starts_with("x ")), "a control pushed out of the window: {control:?}");
    // What fits is not a finding, and a sideways scroller may hold what is wider than itself.
    assert!(judged(|| col().child(col().w(190.0).child(row().child(text(MEDIUM))))).is_empty());
    let scroller = judged(|| col().child(col().w(100.0).scroll_x().child(row().child(text(MEDIUM)))));
    assert!(scroller.is_empty(), "it scrolls sideways: {scroller:?}");
}

#[test]
fn the_fit_check_sees_a_viewport_squeezed_to_nothing() {
    use rune::{ScrollSpec, col, el};
    let squeezed = judged(|| {
        col()
            .h(200.0)
            .child(el().w(10.0).h(200.0))
            .child(col().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(el().w(10.0).h(50.0)))
    });
    assert!(squeezed.iter().any(|f| f.contains("viewport")), "{squeezed:?}");
}

#[test]
fn the_scenes_hold_their_text_in_english_and_in_a_language_forty_percent_longer() {
    // Nothing may overflow in English, and nothing in a language 40% longer: a layout that
    // cannot take longer words is found here, before a translation finds it. Each finding is
    // listed once, with the scenes it shows in.
    let mut found: std::collections::BTreeMap<String, Vec<&str>> = std::collections::BTreeMap::new();
    let mut looked = 0;
    // The app's two golden sizes, and a short window where a card and the composer compete with
    // the transcript for height.
    for size in [(960.0, 640.0), (390.0, 700.0), (960.0, 400.0)] {
        for (name, build) in scenes::SCENES {
            if *name == "long-session" {
                continue; // 2,000 rows: the transcript's own tests judge it
            }
            for locale in ["en", "pseudo"] {
                for line in text_that_does_not_fit(*build, locale, size) {
                    found.entry(format!("{locale} @{}x{}: {line}", size.0, size.1)).or_default().push(name);
                }
            }
            looked += 1;
        }
    }
    assert!(looked >= 90, "the scenes were not rendered ({looked})");
    let listed: Vec<String> =
        found.iter().map(|(line, scenes)| format!("{line}\n    in {}", scenes.join(", "))).collect();
    assert!(listed.is_empty(), "text or controls that do not fit:\n{}", listed.join("\n"));
}

// ── what is still English in another language ───────────────────────────────────────────────

/// The words of the `en` catalog a reader would recognise: each run of a message between its
/// placeholders that has two words or more.
fn english_runs() -> Vec<&'static str> {
    let en = hermes_text::translator();
    let mut runs: Vec<&'static str> = hermes_text::KEYS
        .iter()
        .flat_map(|name| {
            hermes_text::template_parts(en.text_in(0, hermes_text::MessageKey::named(hermes_text::KEYS, name)))
        })
        .filter_map(|part| match part {
            hermes_text::TemplatePart::Text(run) => Some(run.trim_matches(|c: char| !c.is_alphanumeric())),
            hermes_text::TemplatePart::Arg(_) => None,
        })
        .filter(|run| run.split_whitespace().count() >= 2 && run.chars().filter(|c| c.is_alphabetic()).count() >= 8)
        .collect();
    runs.sort_unstable();
    runs.dedup();
    runs
}

/// Text or labels in `rt` that hold a sentence of the `en` catalog: rendered in another language,
/// that is a sentence of ours that never reached the translator (a view that took `.english()`, a
/// model or bridge that wrote its own words, a failure whose sentence of ours was dropped).
fn english_left<S: 'static>(rt: &Runtime<S>, runs: &[&str]) -> Vec<String> {
    english_under(rt, runs, "")
}

/// [`english_left`] for the element keyed `key` and what it holds (`""`: the whole window).
fn english_under<S: 'static>(rt: &Runtime<S>, runs: &[&str], key: &str) -> Vec<String> {
    let all = rt.elements();
    let root = all.iter().find(|e| !key.is_empty() && e.key.as_deref() == Some(key)).map(|e| e.path.clone());
    let mut out = Vec::new();
    for e in all.iter().filter(|e| root.as_ref().is_none_or(|r| e.path == *r || e.path.starts_with(&format!("{r}/")))) {
        for shown in [&e.text, &e.label].into_iter().flatten() {
            if let Some(run) = runs.iter().find(|run| shown.contains(**run)) {
                out.push(format!("{} {:?}: {run:?}", e.key.clone().unwrap_or(e.path.clone()), shown));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Answers every call of `method` in the app's outbox with `result` (other commands are dropped).
fn answer_calls(app: &mut App, method: &str, result: Result<serde_json::Value, hermes_model::Failure>) {
    let asked = app.outbox().to_vec();
    app.drain_outbox();
    for c in asked {
        if let Command::Call { tag, method: m, .. } = c
            && m == method
        {
            app.dispatch(Event::Answered { tag, result: result.clone() });
        }
    }
}

fn said(msg: hermes_text::Msg) -> hermes_model::Failure {
    let english = hermes_model::Text::from(msg.clone()).english();
    hermes_model::Failure::said(msg, english)
}

fn rename_asked(app: &mut App) {
    scenes::connected(app, 4, false);
    scenes::open(app, scenes::messages(2), json!({}));
    app.drain_outbox();
    app.dispatch(Event::RenameSession {
        session_id: scenes::SESSION.into(),
        title: "X".into(),
        request_id: "r1".into(),
    });
}

/// States that put a sentence of the model or the bridge on screen, through the model's own
/// paths where it has one, each with the element that must show it.
const SAID: &[scenes::Scene] = &[
    ("edit-failed", |app| {
        // No answer came: the bridge's sentence inside the model's.
        rename_asked(app);
        answer_calls(app, "session.mutate", Err(said(hermes_text::msg!("call.dropped"))));
    }),
    ("edit-failed", |app| {
        rename_asked(app);
        let refusal = hermes_model::Failure {
            code: Some(4001),
            message: "stale".into(),
            data: Some(json!({"reason": "stale_generation"})),
            local: None,
        };
        answer_calls(app, "session.mutate", Err(refusal));
    }),
    ("edit-deferred", |app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({}));
        app.drain_outbox();
        let (session_id, request_id) = (scenes::SESSION.into(), "m1".into());
        app.dispatch(Event::SelectModel {
            session_id,
            model: "claude-x".into(),
            provider: "anthropic".into(),
            request_id,
        });
        answer_calls(app, "session.mutate", Ok(json!({"status": "deferred"})));
    }),
    ("read-error", |app| {
        scenes::connected(app, 4, false);
        app.open_session(scenes::SESSION);
        answer_calls(app, "session.resume", Err(said(hermes_text::msg!("call.timed_out", seconds = 30u64))));
    }),
    ("control-error", |app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({"running": true}));
        app.drain_outbox();
        app.dispatch(Event::Interrupt { session_id: scenes::SESSION.into() });
        answer_calls(app, "session.interrupt", Err(said(hermes_text::msg!("call.not_connected"))));
    }),
    ("transcript-s-open", |app| {
        scenes::connected(app, 4, false);
        scenes::open(app, scenes::messages(2), json!({}));
        let open = app.model.open.get_mut(scenes::SESSION).expect("open");
        open.transcript.notice("steer", hermes_text::msg!("note.not_taken", text = "pakai tabel").into());
        open.version += 1;
    }),
    ("prompt-description", |app| {
        // An approval that does not say what the command does gets our words.
        scenes::approval(app);
        let p = json!({"kind": "approval", "prompt_id": "ap2", "command": "ls", "choices": ["once", "deny"]});
        app.model.open.get_mut(scenes::SESSION).expect("open").prompts.clear();
        scenes::frame(app, "approval.request", "a1", p);
    }),
    ("conn-test-result-vps", |app| {
        // The bridge's sentence of a failed test, inside the page's.
        scenes::settings_connections(app);
        app.drain_outbox();
        app.dispatch(Event::TestConnection { id: "vps".into() });
        let generation = app
            .outbox()
            .iter()
            .find_map(|c| match c {
                Command::TestConnection { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("asked");
        let result = Err(said(hermes_text::msg!("conn.test.ssh_timed_out", seconds = 45u64)));
        app.dispatch(Event::ConnectionTested { generation, id: "vps".into(), result });
    }),
    ("conn-form-error", |app| {
        // The store's refusal, said by the bridge, inside the form's sentence.
        scenes::settings_new_ssh(app);
        app.dispatch(Event::ConnectionField { field: "label".into(), value: "Box".into() });
        app.dispatch(Event::ConnectionField { field: "host".into(), value: "box.example".into() });
        app.drain_outbox();
        app.save_connection_editor();
        let generation = app
            .outbox()
            .iter()
            .find_map(|c| match c {
                Command::SaveConnection { generation, .. } => Some(*generation),
                _ => None,
            })
            .expect("asked");
        let result = Err(said(hermes_text::msg!("conn.store_refused", error = "busy")));
        app.dispatch(Event::ConnectionStoreAnswered { generation, result });
    }),
    ("connection-status", |app| app.failed_to_start(hermes_text::msg!("startup.no_home").into())),
    ("connections", |app| {
        scenes::connected(app, 4, false);
        app.picker_open = true;
    }),
];

#[test]
fn in_another_language_no_sentence_of_ours_is_left_in_english() {
    let runs = english_runs();
    assert!(runs.len() > 100, "the catalog's sentences: {}", runs.len());
    let mut found = Vec::new();
    let render = |build: &dyn Fn(&mut App), locale: &str| {
        let mut app = App::default();
        assert!(app.set_locale(locale));
        app.set_port(Box::new(Fake::default()));
        build(&mut app);
        app.poll();
        let mut rt = Runtime::new(app, app_view, (960.0, 640.0), Env { system_dark: false, scale: 1.0 });
        rt.frame(0.0);
        rt.frame(0.5);
        rt
    };
    for (name, build) in scenes::SCENES.iter().filter(|(name, _)| *name != "long-session") {
        found.extend(english_left(&render(build, "pseudo"), &runs).into_iter().map(|f| format!("{name}: {f}")));
    }
    for (key, build) in SAID {
        let rt = render(build, "pseudo");
        assert!(rt.find(key).is_some(), "{key} is on screen");
        found.extend(english_left(&rt, &runs).into_iter().map(|f| format!("{key}: {f}")));
        // Not vacuous: in English the same element does show a sentence of the catalog.
        let en = render(build, "en");
        assert!(!english_under(&en, &runs, key).is_empty(), "{key}: no sentence of ours in English");
    }
    assert!(found.is_empty(), "English left in the pseudo locale:\n{}", found.join("\n"));
}

#[test]
fn every_view_speaks_the_language_of_its_app_and_a_language_change_reaches_what_is_on_screen() {
    let (mut app, _) = app_with(Some(Status::Ready));
    let english = status_text(&app).title;
    assert_eq!(english, "Connected to VPS");
    assert!(app.set_locale("pseudo"));
    let pseudo = status_text(&app).title;
    assert!(pseudo.starts_with('[') && pseudo.contains("VPS"), "{pseudo}");
    // What the model holds as a message is rendered in the language the view speaks now.
    let said = hermes_model::Text::from(hermes_text::msg!("edit.busy"));
    assert!(app.say(&said).starts_with('['), "{}", app.say(&said));
    assert!(app.set_locale("en") && app.say(&said) == said.english());
    // An unknown language changes nothing; two apps speak their own.
    assert!(!app.set_locale("zz"));
    let mut other = App::default();
    other.set_locale("pseudo");
    assert!(app.say(&said).starts_with('T') && other.say(&said).starts_with('['));
    // The preference order: the saved choice first, then the system's.
    app.prefer_languages(["xx", "en-GB"]);
    assert_eq!(app.say(&said), said.english());
    // The test locale is never what a system language or a saved choice negotiates to.
    app.set_locale("pseudo");
    app.prefer_languages(["en-XA", "en"]);
    assert_eq!(app.say(&said), said.english());
    // The language is chosen by an event too (the bridge says which the user wants at startup).
    app.set_locale("pseudo");
    app.dispatch(Event::LanguagesPreferred { tags: vec!["en-GB".into()] });
    assert_eq!((app.say(&said), app.model.languages.clone()), (said.english(), vec!["en-GB".to_owned()]));
    // A number in a sentence is in the language's digits and grouping.
    let (app, _) = app_with(Some(Status::Reconnecting {
        attempt: 1234,
        retry_at: Default::default(),
        last_error: "reset".into(),
    }));
    assert!(status_text(&app).title.contains("1,234"), "{}", status_text(&app).title);
}

// ── input methods: Japanese, Mandarin (pinyin) and Korean (Hangul) ──────────────────────────

use rune::Ime;

/// One thing an input method does: show marked text at the caret (not part of the field's text)
/// or commit text into the field.
#[derive(Clone, Copy)]
enum Step {
    Pre(&'static str),
    Commit(&'static str),
}

/// What an input method does for a word: its steps, the last one a preedit still open; then the
/// text it commits to end the word.
struct Composition {
    language: &'static str,
    steps: &'static [Step],
    last: &'static str,
}

impl Composition {
    /// All the word commits into the field.
    fn whole(&self) -> String {
        let mid: String =
            self.steps.iter().filter_map(|s| if let Step::Commit(t) = s { Some(*t) } else { None }).collect();
        mid + self.last
    }
}

const COMPOSITIONS: [Composition; 3] = [
    Composition {
        language: "Japanese",
        steps: &[Step::Pre("に"), Step::Pre("にほ"), Step::Pre("にほん")],
        last: "日本",
    },
    Composition {
        language: "Mandarin (pinyin)",
        steps: &[Step::Pre("n"), Step::Pre("ni"), Step::Pre("ni h"), Step::Pre("ni hao")],
        last: "你好",
    },
    // Korean 2-Set, "한국" (ㅎ ㅏ ㄴ ㄱ ㅜ ㄱ): the syllable changes under the caret as each jamo
    // arrives; a consonant that cannot join the syllable before commits it and opens the next one.
    Composition {
        language: "Korean (Hangul, 2-Set)",
        steps: &[
            Step::Pre("ㅎ"),
            Step::Pre("하"),
            Step::Pre("한"),
            Step::Commit("한"),
            Step::Pre("ㄱ"),
            Step::Pre("구"),
            Step::Pre("국"),
        ],
        last: "국",
    },
];

fn preedit(rt: &mut Runtime<App>, text: &str) {
    rt.ime(Ime::Preedit(text.to_owned(), Some((0, text.len())), Vec::new()));
    rt.frame(1.0 / 60.0);
}

fn commit(rt: &mut Runtime<App>, text: &str) {
    rt.ime(Ime::Commit(text.to_owned()));
    rt.frame(1.0 / 60.0);
}

/// Run `c`'s steps in the focused field, which holds `before`: a preedit never lands in
/// `text_of`, a commit does.
fn compose_steps(rt: &mut Runtime<App>, c: &Composition, text_of: fn(&App) -> String, before: &str) {
    let mut committed = before.to_owned();
    for step in c.steps {
        match step {
            Step::Pre(marked) => {
                preedit(rt, marked);
                assert!(rt.state.composing(), "{}: {marked:?} composes", c.language);
            }
            Step::Commit(text) => {
                commit(rt, text);
                committed.push_str(text);
            }
        }
        assert_eq!(text_of(&rt.state), committed, "{}: after {:?}", c.language, step_text(step));
    }
}

fn step_text(step: &Step) -> &'static str {
    match step {
        Step::Pre(t) | Step::Commit(t) => t,
    }
}

/// The keys of a field that act when nothing composes: in the middle of a word they must do
/// nothing (the input method's). Then the word is committed.
fn keys_mid_word_then_commit(rt: &mut Runtime<App>, c: &Composition, keys: &[Key]) {
    for k in keys {
        key(rt, k.clone());
    }
    commit(rt, c.last);
    assert!(!rt.state.composing(), "{}: the commit ends the composition", c.language);
}

fn draft_text(s: &App) -> String {
    s.model.active_session.as_ref().and_then(|id| s.drafts.get(id)).map(|d| d.edit.text.clone()).unwrap_or_default()
}

#[test]
fn composing_in_the_message_field_never_sends_or_stops_and_the_commit_lands() {
    // The field already holds text, so Enter would send it and Esc would stop the running turn:
    // the same keys without a composition show they would (the test is not empty).
    for composing in [true, false] {
        for c in &COMPOSITIONS {
            let (mut rt, fake) = composing_field(running_session);
            typed(&mut rt, "halo ");
            sent(&mut rt, &fake);
            if composing {
                compose_steps(&mut rt, c, draft_text, "halo ");
            }
            let before = draft_text(&rt.state);
            key(&mut rt, Key::Enter);
            key(&mut rt, Key::Escape);
            let out = sent(&mut rt, &fake);
            // Enter sends the words (a running turn takes them as a redirect, the busy mode here).
            let words_went = !submits_of(&out).is_empty() || call_of(&out, "session.redirect").is_some();
            if !composing {
                assert!(words_went, "{}: without a composition Enter sends: {out:?}", c.language);
                assert!(
                    call_of(&out, "session.interrupt").is_some(),
                    "{}: without a composition Esc stops: {out:?}",
                    c.language
                );
                continue;
            }
            assert!(!words_went, "{}: Enter mid-word sent: {out:?}", c.language);
            assert!(
                call_of(&out, "session.interrupt").is_none(),
                "{}: Esc mid-word stopped the turn: {out:?}",
                c.language
            );
            assert_eq!(draft_text(&rt.state), before, "{}", c.language);
            keys_mid_word_then_commit(&mut rt, c, &[]);
            assert_eq!(draft_text(&rt.state), format!("halo {}", c.whole()), "{}: the commit is the text", c.language);
        }
    }
}

/// [`composing`] with the composer focused for keys and the input method alike.
fn composing_field(build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let (mut rt, fake) = composing(build);
    rt.frame(0.5);
    (rt, fake)
}

#[test]
fn what_was_committed_goes_out_whole_and_a_second_word_composes_after_it() {
    let (mut rt, fake) = composing(idle_session);
    for c in &COMPOSITIONS {
        let before = draft_text(&rt.state);
        compose_steps(&mut rt, c, draft_text, &before);
        commit(&mut rt, c.last);
    }
    let all: String = COMPOSITIONS.iter().map(Composition::whole).collect();
    assert_eq!(draft_text(&rt.state), all);
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(submits_of(&out).first().map(|p| p["text"].clone()), Some(json!(all)), "{out:?}");
}

#[test]
fn tab_and_the_arrows_mid_word_never_reach_a_card_or_a_completion() {
    // The message field is empty (the word is still marked text): without a composition Tab
    // would go to the approval, and the Enter after it would answer it.
    for composing in [false, true] {
        let (mut rt, fake) = composing_field(scenes::approval);
        settle_card(&mut rt);
        if composing {
            preedit(&mut rt, "かん");
        }
        key(&mut rt, Key::Tab);
        if !composing {
            assert_eq!(rt.presented_focus_key(), Some("approval-once"), "the control: Tab goes to the card");
            continue;
        }
        assert_ne!(rt.presented_focus_key(), Some("approval-once"), "Tab mid-word moved the focus to the card");
        key(&mut rt, Key::Enter);
        assert!(call_of(&sent(&mut rt, &fake), "approval.respond").is_none(), "an approval answered mid-word");
        commit(&mut rt, "漢");
        assert_eq!(draft_text(&rt.state), "漢", "the word lands where it was composed");
    }
    // A completion's highlight and its Tab are the input method's too while it composes.
    let (mut rt, _fake) = composing_field(scenes::composer_slash);
    assert!(rt.state.popover_open(), "the slash completion is open");
    let (pick, text) = (rt.state.pick, draft_text(&rt.state));
    preedit(&mut rt, "ㅎ");
    for k in [Key::Down, Key::Up, Key::Down, Key::Tab] {
        key(&mut rt, k);
    }
    assert_eq!((rt.state.pick, draft_text(&rt.state)), (pick, text), "nothing moved and nothing was taken");
    // With the word committed the keys are the completion's again.
    commit(&mut rt, "한");
    key(&mut rt, Key::Down);
    assert!(rt.state.pick != pick || !rt.state.popover_open(), "Down moves the highlight again");
}

fn other_text(s: &App) -> String {
    s.prompt_ui.other.get("cl1").map(|e| e.text.clone()).unwrap_or_default()
}

#[test]
fn composing_in_the_other_answer_of_a_question_does_not_answer_it_until_the_commit_is_entered() {
    for composing in [true, false] {
        for c in &COMPOSITIONS {
            let (mut rt, fake) = scene(scenes::clarify);
            press(&mut rt, "clarify-other");
            typed(&mut rt, "warna ");
            if composing {
                compose_steps(&mut rt, c, other_text, "warna ");
            }
            key(&mut rt, Key::Enter);
            let answered = call_of(&sent(&mut rt, &fake), "clarify.respond");
            if !composing {
                assert!(answered.is_some(), "{}: without a composition Enter answers", c.language);
                continue;
            }
            assert!(answered.is_none(), "{}: answered mid-composition", c.language);
            keys_mid_word_then_commit(&mut rt, c, &[Key::Tab]);
            let whole = format!("warna {}", c.whole());
            assert_eq!(other_text(&rt.state), whole, "{}", c.language);
            // Enter after the commit answers with exactly what was committed.
            key(&mut rt, Key::Enter);
            let answered = call_of(&sent(&mut rt, &fake), "clarify.respond").map(|p| p["answer"].clone());
            assert_eq!(answered, Some(json!(whole)), "{}", c.language);
        }
    }
}

fn rename_text(s: &App) -> String {
    s.rename.as_ref().map(|d| d.edit.text.clone()).unwrap_or_default()
}

#[test]
fn composing_a_new_title_does_not_save_it_until_the_commit_is_entered() {
    for composing in [true, false] {
        for c in &COMPOSITIONS {
            let (mut rt, fake) = scene(scenes::empty_session);
            rt.frame(0.0);
            press(&mut rt, "session-title");
            rt.update(|s, _| {
                if let Some(draft) = s.rename.as_mut() {
                    draft.edit.replace_text("Judul ");
                }
            });
            press(&mut rt, "rename-field");
            if composing {
                compose_steps(&mut rt, c, rename_text, "Judul ");
            }
            key(&mut rt, Key::Enter);
            let out = sent(&mut rt, &fake);
            let saved = out.iter().any(|c| matches!(c, Command::Call { method: "session.mutate", .. }));
            if !composing {
                assert!(saved, "{}: without a composition Enter saves: {out:?}", c.language);
                continue;
            }
            assert!(!saved && rt.state.rename.is_some(), "{}: saved or closed mid-composition: {out:?}", c.language);
            keys_mid_word_then_commit(&mut rt, c, &[Key::Tab]);
            let whole = format!("Judul {}", c.whole());
            assert_eq!(rename_text(&rt.state), whole, "{}", c.language);
            key(&mut rt, Key::Enter);
            let params = mutate(&sent(&mut rt, &fake));
            assert_eq!(params["payload"], json!({"title": whole}), "{}", c.language);
        }
    }
}

#[test]
fn a_password_field_takes_no_composition_and_marked_text_never_enters_the_value() {
    // A platform's password field turns its input methods off (macOS secure input, Windows'
    // password edit); should marked text arrive anyway, it is neither the value nor shown, and
    // what Enter sends is what was typed.
    let (mut rt, fake) = scene(scenes::sudo);
    rt.frame(0.0);
    settle_card(&mut rt);
    typed(&mut rt, "hunter2");
    preedit(&mut rt, "한");
    assert!(!rt.state.composing(), "a hidden field does not compose");
    assert!(
        rt.elements().iter().all(|e| e.text.as_deref().is_none_or(|t| !t.contains('한') && !t.contains("hunter2"))),
        "neither the marked text nor the value is drawn as text"
    );
    commit(&mut rt, "한");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(responds(&out), [("srq-1".to_owned(), Ok(json!({"value": "hunter2"})))]);
}
