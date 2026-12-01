//! The catalog's contract: a message says what it says, with its values; a count picks its plural
//! form; text that is not ours prints as it came; a log gets names and lengths, never the values.

use super::*;

#[test]
fn a_message_fills_its_placeholders_and_a_count_picks_its_form() {
    let t = translator();
    assert_eq!(msg!("connection.connecting_to", label = "Rumah").render(&t), "Connecting to Rumah…");
    assert_eq!(msg!("edit.model_refused", model = "m1", reason = "no key").render(&t), "m1 was not applied: no key");
    assert_eq!(count!("connection.sessions", 1, n = 1).render(&t), "1 session");
    assert_eq!(count!("connection.sessions", 3, n = 3).render(&t), "3 sessions");
    assert_eq!(count!("composer.queued", 0, n = 0).render(&t), "0 queued", "zero is plural in English");
}

#[test]
fn text_that_is_not_ours_is_shown_as_it_came_and_ours_is_said_in_the_language() {
    let t = translator();
    assert_eq!(Text::raw("HTTP 503: draining").render(&t), "HTTP 503: draining");
    assert_eq!(Text::from(msg!("edit.busy")).render(&t), "The session is busy right now. Try again when it is idle.");
    assert_eq!(Text::from(msg!("edit.busy")).english(), Text::from(msg!("edit.busy")).render(&t));
}

#[test]
fn a_log_never_gets_the_values_of_a_message() {
    let shown = format!("{:?}", msg!("edit.no_answer", message = "sk-secret-123 refused"));
    assert!(shown.contains("edit.no_answer") && !shown.contains("sk-secret"), "{shown}");
    let raw = format!("{:?}", Text::raw("a private title"));
    assert!(!raw.contains("private"), "{raw}");
}

#[test]
fn every_message_of_the_source_locale_is_a_whole_sentence_with_matching_braces() {
    let t = translator();
    for (index, name) in KEYS.iter().enumerate() {
        let text = t.text_in(0, rune_i18n::Key::named(KEYS, name));
        assert!(!text.is_empty(), "{name} (key {index}) is empty");
        assert_eq!(text.matches("{{").count(), text.matches("}}").count(), "{name}: {text}");
    }
}

#[test]
fn an_unknown_locale_changes_nothing_and_a_missing_message_falls_back_to_the_source() {
    let t = translator();
    assert_eq!(t.find_locale("zz"), None);
    assert_eq!(t.negotiate(["zz-ZZ"]), 0, "nothing matches: the source locale");
    assert_eq!(t.negotiate(["en-GB", "fr"]), t.find_locale("en").expect("en"));
}

#[cfg(feature = "pseudo")]
#[test]
fn the_pseudo_locale_is_longer_marked_and_keeps_its_placeholders() {
    let t = translator();
    let pseudo = t.find_locale("pseudo").expect("the pseudo locale");
    t.set_locale(pseudo);
    let shown = msg!("connection.connecting_to", label = "Rumah").render(&t);
    let source = msg!("connection.connecting_to", label = "Rumah").render(&translator());
    assert!(shown.starts_with('[') && shown.ends_with(']'), "{shown}");
    assert!(shown.contains("Rumah"), "the placeholder was filled: {shown}");
    // 40% more text around the same value.
    let pad = |text: &str| text.chars().count() - "Rumah".chars().count();
    assert!(pad(&shown) * 10 >= pad(&source) * 14, "{shown} vs {source}");
    assert_ne!(shown, source);
    // Plurals still pick their forms.
    assert!(
        count!("connection.sessions", 1, n = 1).render(&t).contains("1"),
        "{}",
        count!("connection.sessions", 1, n = 1).render(&t)
    );
}
