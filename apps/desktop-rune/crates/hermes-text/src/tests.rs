//! The catalog's contract: a message says what it says, with its values; a count picks its plural
//! form; text that is not ours prints as it came; a log gets names and lengths, never the values.

use super::*;

fn counted(t: &Translator, key: PluralMessageKey, n: u64) -> String {
    plural_format(t, key, n, &[("n", &t.integer(n as i64))])
}

#[test]
fn a_message_fills_its_placeholders_and_a_count_picks_its_form() {
    let t = translator();
    assert_eq!(msg!("connection.connecting_to", label = "Rumah").render(&t), "Connecting to Rumah…");
    assert_eq!(msg!("edit.model_refused", model = "m1", reason = "no key").render(&t), "m1 was not applied: no key");
    assert_eq!(counted(&t, plural!("connection.sessions"), 1), "1 session");
    assert_eq!(counted(&t, plural!("connection.sessions"), 3), "3 sessions");
    assert_eq!(counted(&t, plural!("composer.queued"), 0), "0 queued", "zero is plural in English");
    // A number is shown in the language's digits, a sentence inside a sentence in its language.
    assert_eq!(msg!("call.timed_out", seconds = 1500u64).render(&t), "no answer after 1,500 s");
    let nested = msg!("edit.no_answer", message = msg!("call.dropped"));
    assert_eq!(
        nested.render(&t),
        "No answer from the gateway (the connection dropped before the answer). Try again; nothing is applied twice."
    );
}

#[test]
#[should_panic(expected = "nothing fills {{model}}")]
fn a_placeholder_nothing_fills_fails_a_test_build() {
    let _ = msg!("edit.deferred").render(&translator());
}

#[test]
#[should_panic(expected = "the value `modle` has no place")]
fn a_value_the_message_has_no_place_for_fails_a_test_build() {
    let _ = msg!("edit.busy", modle = "m1").render(&translator());
}

#[test]
fn every_locale_has_the_placeholders_of_the_source() {
    // A translation that drops or renames a `{{name}}` would render as nothing there.
    let t = translator();
    for locale in 1..t.locales().len() {
        for name in KEYS {
            let key = rune_i18n::Key::named(KEYS, name);
            let mut source = placeholders(t.text_in(0, key));
            let mut there = placeholders(t.text_in(locale, key));
            source.sort_unstable();
            there.sort_unstable();
            assert_eq!(source, there, "{name} in {}", t.locales()[locale].id());
        }
    }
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
    let nested = format!("{:?}", msg!("edit.no_answer", message = Text::raw("sk-secret-123")));
    assert!(nested.contains("edit.no_answer") && !nested.contains("sk-secret"), "{nested}");
    let raw = format!("{:?}", Text::raw("a private title"));
    assert!(!raw.contains("private"), "{raw}");
}

#[test]
fn no_message_of_the_source_locale_is_empty_or_has_a_brace_left_open() {
    let t = translator();
    for (index, name) in KEYS.iter().enumerate() {
        let text = t.text_in(0, rune_i18n::Key::named(KEYS, name));
        assert!(!text.is_empty(), "{name} (key {index}) is empty");
        assert_eq!(text.matches("{{").count(), text.matches("}}").count(), "{name}: {text}");
    }
}

#[test]
fn an_unknown_locale_changes_nothing_and_negotiation_falls_back_to_the_source() {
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
    let one = counted(&t, plural!("connection.sessions"), 1);
    assert!(one.contains('1') && one.starts_with('['), "{one}");
}
