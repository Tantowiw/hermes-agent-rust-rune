//! The composer as a user drives it beyond typing and sending: commands, what Enter and Escape
//! may answer, the history and the queue, pastes and the file dialog, `/skin` and `/resume`.

use super::*;
use hermes_model::composer::AttachKind;

/// A runtime with the window's key handler as the app installs it.
fn windowed(build: impl FnOnce(&mut App)) -> (Runtime<App>, Fake) {
    let (mut rt, fake) = scene(build);
    rt.on_key = Some(|s, ev, tx| s.global_key(ev, tx));
    rt.frame(0.0);
    (rt, fake)
}

/// Drop the focus from whatever has it (a click on the transcript does the same).
fn unfocus(rt: &mut Runtime<App>) {
    rt.update(|s, tx| {
        for d in s.drafts.values_mut() {
            d.edit.focused = false;
        }
        s.scratch.focused = false;
        tx.blur();
    });
    rt.frame(1.0 / 60.0);
}

fn responds(commands: &[Command]) -> Vec<serde_json::Value> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Call { method: "approval.respond", params, .. }
            | Command::Call { method: "clarify.respond", params, .. } => Some(params.clone()),
            _ => None,
        })
        .collect()
}

// ── commands ────────────────────────────────────────────────────────────────

#[test]
fn a_command_typed_in_the_field_is_run_and_never_sent_to_the_model() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "/status");
    // No completion is on offer yet: Enter is not the popover's, so the command runs.
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(submits_of(&out).is_empty(), "{out:?}");
    assert_eq!(call_of(&out, "slash.exec"), Some(json!({"session_id": scenes::SESSION, "command": "status"})));
    assert!(rt.state.drafts[scenes::SESSION].edit.text.is_empty(), "the field is emptied");
    // What it said lands in the transcript.
    let tag = out.iter().find_map(|c| match c {
        Command::Call { tag, method: "slash.exec", .. } => Some(tag.clone()),
        _ => None,
    });
    fake.events
        .borrow_mut()
        .push(Event::Answered { tag: tag.expect("a call"), result: Ok(json!({"output": "all well"})) });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    let said = rt.state.active().expect("open").transcript.rows.iter().any(
        |r| matches!(&r.entry, hermes_model::transcript::Entry::Notice { kind, text } if kind == "slash" && text.english().contains("all well")),
    );
    assert!(said);
}

#[test]
fn a_command_with_an_attachment_is_not_run_and_the_composer_says_why() {
    let (mut rt, fake) = composing(idle_session);
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    rt.update(move |s, _| s.attach_image(&png));
    rt.frame(1.0 / 60.0);
    sent(&mut rt, &fake);
    typed(&mut rt, "/status");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(call_of(&out, "slash.exec").is_none() && submits_of(&out).is_empty());
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "/status", "the words stay");
    assert!(rt.find("control-error").is_some(), "and it says why");
}

#[test]
fn skin_changes_the_theme_and_says_so() {
    let (mut rt, _fake) = composing(idle_session);
    assert!(!rt.state.dark);
    typed(&mut rt, "/skin dark");
    key(&mut rt, Key::Enter);
    assert!(rt.state.dark);
    assert!(rt.state.drafts[scenes::SESSION].edit.text.is_empty());
    let notes: Vec<String> = rt
        .state
        .active()
        .expect("open")
        .transcript
        .rows
        .iter()
        .filter_map(|r| match &r.entry {
            hermes_model::transcript::Entry::Notice { kind, text } if kind == "slash" => Some(text.english()),
            _ => None,
        })
        .collect();
    assert_eq!(notes, ["Theme: dark."]);
    // `next` flips it back; an unknown name changes nothing and lists the themes.
    typed(&mut rt, "/skin next");
    key(&mut rt, Key::Enter);
    assert!(!rt.state.dark);
    typed(&mut rt, "/skin sepia");
    key(&mut rt, Key::Enter);
    assert!(!rt.state.dark);
}

#[test]
fn resume_lists_the_saved_sessions_and_a_row_opens_one() {
    let (mut rt, fake) = composing(|app| {
        scenes::connected(app, 6, false);
        scenes::open(app, scenes::messages(2), json!({}));
    });
    typed(&mut rt, "/resume 3");
    key(&mut rt, Key::Enter);
    assert!(rt.find("resume-menu").is_some(), "the picker opens");
    assert_eq!(rt.state.resume_filter.text, "3", "the words after the command filter it");
    let out = sent(&mut rt, &fake);
    assert!(
        call_of(&out, "slash.exec").is_none() && submits_of(&out).is_empty(),
        "the command is the window's: {out:?}"
    );
    // Only the sessions that have the word.
    assert!(rt.find("resume-s-3").is_some() && rt.find("resume-s-2").is_none());
    press(&mut rt, "resume-s-3");
    assert!(rt.find("resume-menu").is_none(), "the picker closes");
    assert_eq!(rt.state.model.active_session.as_deref(), Some("s-3"));
    assert!(call_of(&sent(&mut rt, &fake), "session.resume").is_some(), "and the session is read");
}

#[test]
fn resume_with_nothing_to_match_says_so() {
    let (mut rt, _fake) = composing(idle_session);
    rt.update(|s, _| s.open_resume("zzz"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("resume-empty").is_some());
    rt.update(|s, _| s.close_resume());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("resume-menu").is_none());
}

#[test]
fn the_popover_lists_commands_and_skills_under_their_own_headings() {
    let (mut rt, fake) = composing(idle_session);
    typed(&mut rt, "/he");
    let out = sent(&mut rt, &fake);
    answer(
        &mut rt,
        &fake,
        &out,
        "complete.slash",
        json!({"items": [
            {"text": "help", "display": "/help", "meta": "", "kind": "command"},
            {"text": "help-me-write", "display": "/help-me-write", "meta": "", "kind": "skill"}]}),
    );
    // The newest wanted query goes next; answer that too.
    let out = sent(&mut rt, &fake);
    if call_of(&out, "complete.slash").is_some() {
        answer(
            &mut rt,
            &fake,
            &out,
            "complete.slash",
            json!({"items": [
                {"text": "help", "display": "/help", "meta": "", "kind": "command"},
                {"text": "help-me-write", "display": "/help-me-write", "meta": "", "kind": "skill"}]}),
        );
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.find("completion-heading-0").is_some() && rt.find("completion-heading-1").is_some());
}

// ── Enter and Escape ────────────────────────────────────────────────────────

#[test]
fn enter_and_escape_in_the_message_field_never_answer_a_card() {
    let (mut rt, fake) = windowed(scenes::approval);
    rt.update(|s, _| s.draft_mut().focused = true);
    rt.frame(1.0 / 60.0);
    settle_card(&mut rt);
    // An empty field (Electron treats this Enter as "run"; here it is nothing).
    key(&mut rt, Key::Enter);
    key(&mut rt, Key::Escape);
    assert!(responds(&sent(&mut rt, &fake)).is_empty());
    // Words that read like consent are a message, queued behind the blocked turn.
    for word in ["once", "yes", "y", "ok", "run"] {
        typed(&mut rt, word);
        key(&mut rt, Key::Enter);
        let out = sent(&mut rt, &fake);
        assert!(responds(&out).is_empty(), "{word:?} approved something: {out:?}");
        assert_eq!(submits_of(&out).len(), 1, "{word:?} is a message");
    }
    assert!(rt.state.model.session(scenes::SESSION).is_some_and(|o| o.prompts.iter().all(|p| !p.answered)));
}

#[test]
fn with_nothing_focused_enter_runs_a_command_once_and_escape_rejects_it() {
    let (mut rt, fake) = windowed(scenes::approval);
    unfocus(&mut rt);
    // The card has just come in (the clock has met it): a press now would answer a command nobody
    // has read.
    rt.update(|s, tx| {
        s.drive(1.0, tx);
    });
    key(&mut rt, Key::Enter);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "a new card ignores keys while it settles");
    settle_card(&mut rt);
    unfocus(&mut rt);
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert_eq!(responds(&out).len(), 1);
    assert_eq!(responds(&out)[0]["choice"], "once");

    let (mut rt, fake) = windowed(scenes::approval);
    settle_card(&mut rt);
    unfocus(&mut rt);
    key(&mut rt, Key::Escape);
    let out = sent(&mut rt, &fake);
    assert_eq!(responds(&out).iter().map(|p| p["choice"].clone()).collect::<Vec<_>>(), [json!("deny")]);
}

#[test]
fn escape_while_another_control_has_the_focus_is_not_the_cards() {
    let (mut rt, fake) = windowed(scenes::approval);
    settle_card(&mut rt);
    unfocus(&mut rt);
    // A button elsewhere has the focus: a key it passes on reaches the window handler too, and that
    // must not reject a command the user was not looking at.
    rt.update(|_, tx| tx.focus("check-update", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some("check-update"));
    key(&mut rt, Key::Escape);
    assert!(responds(&sent(&mut rt, &fake)).is_empty());
}

#[test]
fn a_card_that_is_not_in_front_of_the_user_is_not_answered_by_a_key() {
    let (mut rt, fake) = windowed(scenes::approval);
    settle_card(&mut rt);
    // A Settings page: the chat is not on screen.
    rt.update(|s, _| s.open_settings(hermes_model::SettingsPage::Connections));
    unfocus(&mut rt);
    key(&mut rt, Key::Enter);
    key(&mut rt, Key::Escape);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "Settings is showing");
    rt.update(|s, _| s.navigate(hermes_model::Route::Chat));

    // A narrow window that shows the session list, not the session.
    rt.update(|s, _| {
        s.width = 420.0;
        s.show_sessions = true;
    });
    unfocus(&mut rt);
    key(&mut rt, Key::Enter);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "the card is not drawn");
    rt.update(|s, _| {
        s.width = 960.0;
        s.show_sessions = false;
    });

    // The connection picker is open over the sidebar.
    rt.update(|s, _| s.picker_open = true);
    unfocus(&mut rt);
    key(&mut rt, Key::Enter);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "a popup is open");
    rt.update(|s, _| s.picker_open = false);

    // A modal menu keeps Escape for itself: it closes the menu and rejects nothing.
    rt.update(|s, _| s.open_model_menu(crate::Menu::Model));
    unfocus(&mut rt);
    key(&mut rt, Key::Escape);
    assert!(responds(&sent(&mut rt, &fake)).is_empty());
    rt.update(|s, _| s.close_model_menu());
}

#[test]
fn escape_answers_the_always_allow_question_not_the_command() {
    let (mut rt, fake) = windowed(scenes::approval);
    settle_card(&mut rt);
    press(&mut rt, "approval-always");
    assert!(rt.state.prompt_ui.confirm_always.is_some(), "asked to confirm first");
    unfocus(&mut rt);
    key(&mut rt, Key::Enter);
    assert!(
        responds(&sent(&mut rt, &fake)).is_empty() && rt.state.prompt_ui.confirm_always.is_some(),
        "Enter is not a yes"
    );
    key(&mut rt, Key::Escape);
    assert!(responds(&sent(&mut rt, &fake)).is_empty(), "Escape is a no to the question, not a rejection");
    assert!(rt.state.prompt_ui.confirm_always.is_none());
}

#[test]
fn a_question_is_skipped_with_escape_and_answered_with_enter_only_when_nothing_is_focused() {
    let (mut rt, fake) = windowed(scenes::clarify);
    settle_card(&mut rt);
    unfocus(&mut rt);
    // `hijau` was picked by the scene: Enter sends that answer.
    key(&mut rt, Key::Enter);
    assert_eq!(responds(&sent(&mut rt, &fake))[0]["answer"], "hijau");

    let (mut rt, fake) = windowed(scenes::clarify);
    settle_card(&mut rt);
    unfocus(&mut rt);
    key(&mut rt, Key::Escape);
    assert_eq!(responds(&sent(&mut rt, &fake))[0]["answer"], "", "an empty answer is a skip");
}

#[test]
fn a_held_key_a_modifier_or_a_composing_field_never_answers() {
    let (mut rt, _fake) = scene(scenes::approval);
    let app = &mut rt.state;
    let enter = KeyEvent { key: Key::Enter, mods: Mods::default() };
    settle_for(app);
    // Held down: the next card would be answered by the same press.
    assert!(!app.card_key(&enter, true));
    for mods in [
        Mods { shift: true, ..Mods::default() },
        Mods { cmd: true, ..Mods::default() },
        Mods { alt: true, ..Mods::default() },
        Mods { ctrl: true, ..Mods::default() },
    ] {
        assert!(!app.card_key(&KeyEvent { key: Key::Enter, mods }, false), "{mods:?}");
    }
    assert!(!app.card_key(&KeyEvent { key: Key::Tab, mods: Mods::default() }, false));
    assert!(app.outbox().iter().all(|c| !matches!(c, Command::Call { method: "approval.respond", .. })));
    // Plain and not held: it answers.
    assert!(app.card_key(&enter, false));
    assert!(app.outbox().iter().any(|c| matches!(c, Command::Call { method: "approval.respond", .. })));
}

fn settle_for(app: &mut App) {
    let now = app.clock + 100.0;
    app.tick(now);
    app.tick(now + 1.0);
}

// ── history and the queue ───────────────────────────────────────────────────

#[test]
fn up_and_down_walk_the_messages_sent_and_a_typed_draft_is_kept() {
    let (mut rt, _fake) = composing(idle_session);
    typed(&mut rt, "sedang");
    key(&mut rt, Key::Up);
    // A typed draft is not taken away by Up.
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "sedang");
    rt.update(|s, _| {
        s.draft_mut().replace_text("");
        s.draft_changed();
    });
    key(&mut rt, Key::Up);
    assert!(
        rt.state.drafts[scenes::SESSION].edit.text.starts_with("Pertanyaan #0"),
        "{:?}",
        rt.state.drafts[scenes::SESSION].edit.text
    );
    // Once walking, Up and Down move through them and back to what was typed.
    key(&mut rt, Key::Down);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "");
}

#[test]
fn up_in_an_empty_field_opens_the_newest_queued_prompt_and_enter_saves_it() {
    let (mut rt, fake) = composing(scenes::queue);
    key(&mut rt, Key::Up);
    assert!(rt.find("queue-edit").is_some(), "the banner says a queued prompt is open");
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "Setelah itu, jalankan tesnya");
    typed(&mut rt, " dan lintnya");
    key(&mut rt, Key::Enter);
    let out = sent(&mut rt, &fake);
    assert!(submits_of(&out).is_empty(), "saving sends no new message: {out:?}");
    let params = call_of(&out, "prompt.replace_queued").expect("a replacement");
    assert_eq!(params["admission_id"], "adm-q");
    assert_eq!(params["text"], "Setelah itu, jalankan tesnya dan lintnya");
}

#[test]
fn escape_stops_the_edit_and_gives_back_what_was_typed() {
    let (mut rt, fake) = composing(scenes::queue);
    key(&mut rt, Key::Up);
    assert!(rt.find("queue-edit").is_some());
    key(&mut rt, Key::Escape);
    assert!(rt.find("queue-edit").is_none());
    assert!(rt.state.drafts[scenes::SESSION].edit.text.is_empty());
    let out = sent(&mut rt, &fake);
    assert!(call_of(&out, "session.interrupt").is_none(), "Escape ended the edit, it did not stop the turn");
    // With no edit open, Escape still stops the running turn.
    key(&mut rt, Key::Escape);
    assert!(call_of(&sent(&mut rt, &fake), "session.interrupt").is_some());
}

#[test]
fn the_edit_link_opens_the_row_in_the_field_and_a_refusal_is_said_where_it_is_typed() {
    let (mut rt, fake) = composing(scenes::queue);
    unfocus(&mut rt);
    press(&mut rt, "edit-queued-adm-q");
    settle_card(&mut rt);
    assert!(rt.find("queue-edit").is_some());
    assert!(rt.state.drafts[scenes::SESSION].edit.focused, "the field has the focus to type in");
    // The rows the gateway offers no `replace` for have no Edit.
    assert!(rt.find("edit-queued-adm-x").is_none());
    typed(&mut rt, " lagi");
    press(&mut rt, "send");
    let out = sent(&mut rt, &fake);
    let tag = out.iter().find_map(|c| match c {
        Command::Call { tag, method: "prompt.replace_queued", .. } => Some(tag.clone()),
        _ => None,
    });
    let refusal =
        hermes_model::Failure { code: Some(4001), message: "admission_started".into(), data: None, local: None };
    fake.events.borrow_mut().push(Event::Answered { tag: tag.expect("a call"), result: Err(refusal) });
    rt.update(|s, _| {
        s.poll();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("queue-edit-error").is_some(), "the refusal shows on the banner");
    assert!(rt.state.drafts[scenes::SESSION].edit.text.ends_with("lagi"), "and what was typed stays");
}

#[test]
fn a_row_is_moved_to_the_back_only_when_another_follows_it() {
    let (mut rt, fake) = composing(|app| {
        scenes::connected(app, 6, false);
        let pending = json!([
            {"admission_id": "q1", "status": "queued", "text": "satu", "controls": ["replace"]},
            {"admission_id": "q2", "status": "queued", "text": "dua", "controls": ["replace"]}]);
        scenes::open(app, scenes::messages(2), json!({"running": true, "pending": pending}));
    });
    assert!(rt.find("move-back-q1").is_some() && rt.find("move-back-q2").is_none());
    press(&mut rt, "move-back-q1");
    let params = call_of(&sent(&mut rt, &fake), "prompt.replace_queued").expect("a replacement");
    assert_eq!((params["admission_id"].clone(), params["text"].clone()), (json!("q1"), json!("satu")));
}

#[test]
fn cmd_shift_k_takes_the_next_queued_prompt() {
    let (mut rt, fake) = composing(scenes::queue);
    chord(&mut rt, Key::Command('k'), Mods { cmd: true, shift: true, ..Mods::default() });
    let params = call_of(&sent(&mut rt, &fake), "prompt.steer_queued").expect("a steer");
    assert_eq!(params["admission_id"], "adm-q");
    // Without Shift it is the palette's key, not this one's.
    chord(&mut rt, Key::Command('k'), Mods { cmd: true, ..Mods::default() });
    assert!(call_of(&sent(&mut rt, &fake), "prompt.steer_queued").is_none());
}

// ── pastes and the file dialog ──────────────────────────────────────────────

#[test]
fn a_large_text_pasted_is_an_attachment_and_a_short_one_stays_in_the_field() {
    let (mut rt, fake) = composing(idle_session);
    rt.paste_content(rune::ClipboardContent::new("x".repeat(3_500)));
    rt.frame(1.0 / 60.0);
    let out = sent(&mut rt, &fake);
    let params = call_of(&out, "file.attach").expect("staged as a file");
    assert!(params["name"].as_str().is_some_and(|n| n.starts_with("pasted_content_") && n.ends_with(".txt")));
    assert!(rt.state.drafts[scenes::SESSION].edit.text.is_empty(), "nothing went into the field");
    rt.frame(1.0 / 60.0);
    let chip = rt.state.model.composers[scenes::SESSION].attachments[0].clone();
    assert_eq!((chip.kind, chip.pasted), (AttachKind::File, Some(3_500)));
    assert!(rt.find(&format!("attachment-{}", chip.id)).is_some());

    // A short text is the field's own paste.
    rt.paste_content(rune::ClipboardContent::new("secukupnya"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "secukupnya");
}

#[test]
fn a_pasted_link_becomes_a_reference_and_code_keeps_its_links() {
    let (mut rt, _fake) = composing(idle_session);
    rt.paste_content(rune::ClipboardContent::new("lihat https://example.com/a dan `https://b.org`"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drafts[scenes::SESSION].edit.text, "lihat @url:`https://example.com/a` dan `https://b.org`");
    assert_eq!(
        rt.state.model.drafts.get(scenes::SESSION).map(String::as_str),
        Some("lihat @url:`https://example.com/a` dan `https://b.org`"),
        "the model's draft follows the field"
    );
}

#[test]
fn the_paperclip_opens_the_file_dialog_and_the_files_chosen_are_attached() {
    let (mut rt, fake) = composing(idle_session);
    press(&mut rt, "attach");
    assert!(rt.file_dialog().is_some(), "the system's dialog is asked for");
    rt.resolve_file_dialog_files(Some(vec!["/Users/me/catatan.txt".into(), "/Users/me/foto.png".into()]))
        .expect("a dialog");
    rt.frame(1.0 / 60.0);
    let out = sent(&mut rt, &fake);
    let reads: Vec<&Command> = out.iter().filter(|c| matches!(c, Command::ReadFile { .. })).collect();
    assert_eq!(reads.len(), 2, "both are read: {out:?}");
    assert_eq!(rt.state.model.composers[scenes::SESSION].attachments.len(), 2);

    // Cancelled: nothing is attached.
    let (mut rt, fake) = composing(idle_session);
    press(&mut rt, "attach");
    rt.resolve_file_dialog_files(None).expect("a dialog");
    rt.frame(1.0 / 60.0);
    assert!(sent(&mut rt, &fake).is_empty());
}

#[test]
fn files_chosen_go_to_the_session_the_dialog_was_opened_for() {
    let (mut rt, fake) = composing(|app| {
        scenes::connected(app, 6, false);
        scenes::open(app, scenes::messages(2), json!({}));
    });
    press(&mut rt, "attach");
    // The user switches sessions while the dialog is up.
    rt.update(|s, _| scenes::open_other(s, "s-3", scenes::messages(2)));
    rt.frame(1.0 / 60.0);
    sent(&mut rt, &fake);
    rt.resolve_file_dialog_files(Some(vec!["/Users/me/catatan.txt".into()])).expect("a dialog");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.model.composers[scenes::SESSION].attachments.len(), 1, "the one it was opened for");
    assert!(rt.state.model.composers.get("s-3").is_none_or(|c| c.attachments.is_empty()));
}
