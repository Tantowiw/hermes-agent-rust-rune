//! A preference write is always answered, even when the writer thread cannot take it.

use super::*;

fn answered(queue: &Queue<Event>, serial: u64) -> Option<Result<(), hermes_text::Text>> {
    queue.drain().into_iter().find_map(|event| match event {
        Event::Roster(RosterEvent::PrefSaved { serial: s, result, .. }) if s == serial => Some(result),
        _ => None,
    })
}

#[test]
fn a_write_the_writer_cannot_take_is_answered_as_failed_with_its_serial() {
    let queue = Arc::new(Queue::new(|| {}));
    // The writer thread could not be started.
    let unstarted = PrefWriter { tx: None, thread: None, queue: queue.clone() };
    unstarted.send("hermes.desktop.rune.k".into(), Some("v".into()), 3);
    let result = answered(&queue, 3).expect("an answer");
    assert_eq!(result.err().and_then(|why| why.name().map(str::to_owned)).as_deref(), Some("roster.pref_failed"));

    // The writer thread is gone: its channel refuses the write.
    let (tx, rx) = std::sync::mpsc::channel();
    drop(rx);
    let gone = PrefWriter { tx: Some(tx), thread: None, queue: queue.clone() };
    gone.send("hermes.desktop.rune.k".into(), None, 4);
    assert!(answered(&queue, 4).is_some_and(|r| r.is_err()), "the refused write was answered");
}

#[test]
fn a_write_the_store_refuses_is_answered_as_failed_and_a_good_one_as_saved() {
    let dir = std::env::temp_dir().join(format!("hermes-native-prefs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let queue = Arc::new(Queue::new(|| {}));
    let writer = PrefWriter::start(Stores::at(&dir), queue.clone());
    // The store takes only its own key prefixes: it refuses this one itself.
    writer.send("not.a.hermes.key".into(), Some("v".into()), 11);
    writer.send("hermes.desktop.rune.bot_sections.v1".into(), Some("{}".into()), 12);
    let mut answers = std::collections::BTreeMap::new();
    for _ in 0..500 {
        for event in queue.drain() {
            if let Event::Roster(RosterEvent::PrefSaved { serial, result, .. }) = event {
                answers.insert(serial, result.is_ok());
            }
        }
        if answers.len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(writer);
    let saved = Stores::at(&dir).read_prefs().expect("prefs");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(answers, [(11, false), (12, true)].into(), "the refused write is not reported as saved");
    assert_eq!(saved.values.get("hermes.desktop.rune.bot_sections.v1"), Some(&serde_json::json!("{}")));
}
