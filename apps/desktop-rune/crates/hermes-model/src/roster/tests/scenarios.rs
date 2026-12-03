//! Scenario tests: ordered section intents, the model-local clocks, per-source seeding, delete
//! expiry, the legacy revision contract, passive rows and transport fencing.

use super::*;

// ---- ordered section intents ----

fn rost(state: &mut State, event: RosterEvent) -> Vec<Command> {
    step(state, Event::Roster(event))
}

fn hide_ev(state: &mut State, hidden: bool) -> Vec<Command> {
    rost(state, RosterEvent::Hide { connection: "local".into(), profile: "default".into(), hidden })
}

fn move_ev(state: &mut State, section: Option<&str>) -> Vec<Command> {
    rost(
        state,
        RosterEvent::MoveToSection {
            connection: "local".into(),
            profile: "default".into(),
            section: section.map(str::to_owned),
        },
    )
}

/// `default` starts in section `s` ("Clients"); `s` and `t` ("Team") exist locally.
fn sectioned_state() -> State {
    let bots = json!({"hermes-bots": {"sectionId": "s", "sectionName": "Clients"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    rost(&mut state, RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    rost(&mut state, RosterEvent::CreateSection { id: "t".into(), name: "Team".into() });
    state
}

fn sectioned_listing(meta: Value, revision: i64) -> Value {
    json!({
        "install_id": "install",
        "profiles": [{"name": "default", "path": "/p/default", "ui_meta": {"hermes-bots": meta}, "ui_meta_revisions": {"hermes-bots": revision}}]
    })
}

fn kind_token(roster: &Roster, pick: impl Fn(&TimerKind) -> bool) -> u64 {
    roster
        .timers
        .iter()
        .find(|(_, kind)| pick(kind))
        .map(|(token, _)| *token)
        .unwrap_or_else(|| panic!("no matching timer in {:?}", roster.timers))
}

#[test]
fn a_move_then_a_rename_of_the_old_section_keeps_the_new_membership() {
    let mut state = sectioned_state();
    let first = hide_ev(&mut state, true);
    let (_, read_serial, _, _) = roster_call(&first);
    move_ev(&mut state, Some("t"));
    rost(&mut state, RosterEvent::RenameSection { id: "s".into(), name: "Clients 2".into() });
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], true, "hide survived: {meta}");
    assert_eq!(meta["sectionId"], "t", "the move survived: {meta}");
    assert_eq!(meta["sectionName"], "Team", "the renamed old section was not stamped on: {meta}");
}

#[test]
fn a_move_then_deleting_the_old_section_keeps_the_move() {
    let mut state = sectioned_state();
    let first = move_ev(&mut state, Some("t"));
    let (_, read_serial, _, _) = roster_call(&first);
    rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    assert!(state.roster.pending_deletes.contains_key("s"), "the old section is still deleted");
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["sectionId"], "t", "the bot stays in its new section: {meta}");
    assert_eq!(meta["sectionName"], "Team");
}

#[test]
fn a_move_then_deleting_the_target_section_clears_the_membership() {
    let mut state = sectioned_state();
    let first = move_ev(&mut state, Some("t"));
    let (_, read_serial, _, _) = roster_call(&first);
    rost(&mut state, RosterEvent::DeleteSection { id: "t".into() });
    assert!(state.roster.pending_deletes.contains_key("t"));
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert!(
        meta["sectionId"].is_null() && meta["sectionName"].is_null(),
        "move into a deleted section clears it: {meta}"
    );
}

#[test]
fn a_move_then_delete_with_no_prior_section_is_a_noop() {
    let mut state = ready_state(vec![row("default", None)]);
    rost(&mut state, RosterEvent::CreateSection { id: "t".into(), name: "Team".into() });
    let first = move_ev(&mut state, Some("t"));
    let (_, read_serial, _, _) = roster_call(&first);
    rost(&mut state, RosterEvent::DeleteSection { id: "t".into() });
    let out = answer(&mut state, read_serial, sectioned_listing(json!({}), 1));
    assert!(
        roster_calls(&out, "profiles.configure").is_empty(),
        "move+clear of an unsectioned row changes nothing: {out:?}"
    );
    assert!(state.roster.writes.is_empty());
    assert!(state.roster.pending_deletes.contains_key("t"), "the delete itself still stands");
}

#[test]
fn a_move_into_a_deleted_section_is_refused_as_unavailable() {
    // A late UI selection can name a section that was deleted while it was in flight; the model
    // must refuse locally instead of fabricating an empty-name section on the backend.
    let mut state = sectioned_state();
    rost(&mut state, RosterEvent::DeleteSection { id: "t".into() });
    assert!(state.roster.sections.iter().all(|s| s.id != "t"));
    let out = move_ev(&mut state, Some("t"));
    assert!(
        roster_calls(&out, "profiles.list").is_empty() && roster_calls(&out, "profiles.configure").is_empty(),
        "a move to a gone section starts no write chain: {out:?}"
    );
    assert!(state.roster.writes.is_empty());
    assert_eq!(
        state.roster.write_error.as_ref().map(|(k, _)| k.clone()),
        Some(("local".into(), "default".into())),
        "the refusal names the row it could not move"
    );
    assert_eq!(state.roster.write_error.as_ref().and_then(|(_, why)| why.name()), Some("roster.section_unavailable"));
}

#[test]
fn the_last_hide_or_unhide_intent_wins_and_an_unchanged_result_sends_nothing() {
    // Unhide then re-hide during one read on an unhidden row: the last intent is `false`,
    // which equals the backend, so nothing is configured.
    let mut state = ready_state(vec![row("default", None)]);
    let first = hide_ev(&mut state, true);
    let (_, read_serial, _, _) = roster_call(&first);
    hide_ev(&mut state, false);
    let out = answer(&mut state, read_serial, sectioned_listing(json!({}), 1));
    assert!(roster_calls(&out, "profiles.configure").is_empty(), "{out:?}");
    assert!(state.roster.writes.is_empty());

    // The mirror on a hidden row: hide then unhide leaves `true`, again the backend's value.
    let bots = json!({"hermes-bots": {"hidden": true}});
    let mut state = ready_state(vec![row("default", Some(bots))]);
    let first = hide_ev(&mut state, false);
    let (_, read_serial, _, _) = roster_call(&first);
    hide_ev(&mut state, true);
    let out = answer(&mut state, read_serial, sectioned_listing(json!({"hidden": true}), 1));
    assert!(roster_calls(&out, "profiles.configure").is_empty(), "{out:?}");
    assert!(state.roster.writes.is_empty());
}

#[test]
fn queued_intents_rebase_through_a_cas_conflict_in_order() {
    let mut state = sectioned_state();
    let first = hide_ev(&mut state, true);
    let (_, read_serial, _, _) = roster_call(&first);
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let (_, configure_serial, _, _) = roster_call(&out);
    // While the hide configures, the user moves the bot and unhides it.
    move_ev(&mut state, Some("t"));
    hide_ev(&mut state, false);
    let out = answer(&mut state, configure_serial, conflict());
    let (_, reread, method, _) = roster_call(&out);
    assert_eq!(method, "profiles.list", "conflict re-reads: {out:?}");
    let out = answer(
        &mut state,
        reread,
        sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients", "title": "Theirs"}), 2),
    );
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let params = &configs[0].2;
    assert_eq!(params["ui_meta_expected_revisions"]["hermes-bots"], 2);
    let meta = &params["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], false, "the later unhide won: {meta}");
    assert_eq!(meta["sectionId"], "t");
    assert_eq!(meta["sectionName"], "Team");
    assert_eq!(meta["title"], "Theirs", "the other writer's field is kept: {meta}");
}

// ---- the model-local clocks, driven only through Command::After ----

#[test]
fn poll_retry_call_and_tick_timers_drive_one_progressing_sequence() {
    let mut state = State::default();
    let armed = step(&mut state, Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
    state.roster.sources.insert("local".into(), source(vec![], Some("i")));
    let tick = timer_id(&armed, POLL_MS);

    // The clock fires: one poll goes out and the chain re-arms.
    let out = elapsed_page(&mut state, tick);
    let (_, serial, _, _) = roster_call(&out);
    let tick2 = timer_id(&out, POLL_MS);

    // A duplicate fire of the consumed timer mutates nothing.
    let pending_before = state.roster.pending.len();
    assert!(roster_calls(&elapsed_page(&mut state, tick), "profiles.list").is_empty());
    assert_eq!(state.roster.pending.len(), pending_before);

    // The normal clock cannot jump a poll that is still in flight.
    assert!(roster_calls(&elapsed_page(&mut state, tick2), "profiles.list").is_empty());

    // The poll fails: exactly one retry is owed and the poll clock waits it out.
    let failed = answer_from(&mut state, "local", serial, Err(Failure::new("boom")));
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 5_000, .. })));
    let retry = kind_token(&state.roster, |k| matches!(k, TimerKind::Retry { .. }));
    let tick3 = kind_token(&state.roster, |k| matches!(k, TimerKind::PollClock));
    let early = elapsed_page(&mut state, TIMER | tick3);
    assert!(roster_calls(&early, "profiles.list").is_empty(), "the 5 s clock is not the 5 s retry");
    assert!(matches!(state.roster.sources["local"].poll, PollState::RetryAt { .. }));

    // The retry timer itself polls; a call timeout then settles it and arms the next step.
    let retried = elapsed_page(&mut state, TIMER | retry);
    let (_, serial2, _, _) = roster_call(&retried);
    assert_ne!(serial2, serial);
    let timed_out = elapsed_page(&mut state, TIMER | serial2);
    assert!(state.roster.pending.is_empty(), "{timed_out:?}");
    assert!(matches!(state.roster.sources["local"].poll, PollState::RetryAt { .. }));
    let retry2 = kind_token(&state.roster, |k| matches!(k, TimerKind::Retry { .. }));
    let retried = elapsed_page(&mut state, TIMER | retry2);
    assert_eq!(roster_calls(&retried, "profiles.list").len(), 1, "the source keeps making progress");

    // A timer id that was never armed mutates nothing.
    let pending_before = state.roster.pending.len();
    let _ = elapsed_page(&mut state, TIMER | 999_999);
    assert_eq!(state.roster.pending.len(), pending_before);
}

/// Deterministic playback over a small LCG: transport flips, the clocks the model emitted, fresh
/// and stale answers, and user hides interleave.
struct Playback {
    state: State,
    rng: u32,
    /// Clocks the model asked for with `Command::After`, not yet delivered.
    undelivered: Vec<u64>,
    /// Clocks already delivered: delivering one again must change nothing.
    delivered: Vec<u64>,
    serials: Vec<u64>,
    revision: i64,
}

/// The one way forward a source shows after a step.
#[derive(Debug, PartialEq)]
enum Progress {
    InFlight,
    Retry,
    Clock,
    Down,
}

impl Playback {
    fn new(seed: u32) -> Playback {
        let mut state = ready_state(vec![row("default", None)]);
        let boot = step(&mut state, Event::Roster(RosterEvent::Tab(SidebarTab::Bots)));
        let mut playback = Playback {
            state,
            rng: seed,
            undelivered: Vec::new(),
            delivered: Vec::new(),
            serials: Vec::new(),
            revision: 1,
        };
        playback.record(&boot);
        playback
    }

    fn next(&mut self) -> u32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        self.rng
    }

    fn pick(&mut self, len: usize) -> usize {
        (self.next() as usize) % len
    }

    fn record(&mut self, out: &[Command]) {
        for command in out {
            match command {
                Command::After { id, .. } => self.undelivered.push(*id),
                Command::Call { tag: Tag::Roster { serial, .. }, .. } => self.serials.push(*serial),
                _ => {}
            }
        }
    }

    /// Mostly fire a clock the model asked for; sometimes re-fire one already delivered.
    fn fire(&mut self) -> Vec<Command> {
        if self.next() % 10 < 7 {
            if self.undelivered.is_empty() {
                return Vec::new();
            }
            let at = self.pick(self.undelivered.len());
            let id = self.undelivered.remove(at);
            self.delivered.push(id);
            elapsed_page(&mut self.state, id)
        } else if self.delivered.is_empty() {
            Vec::new()
        } else {
            let at = self.pick(self.delivered.len());
            let id = self.delivered[at];
            elapsed_page(&mut self.state, id)
        }
    }

    /// Answer a live call of this connection, shaped by what it is waiting for.
    fn answer_live(&mut self) -> Vec<Command> {
        let live: Vec<(u64, Pending)> = self
            .state
            .roster
            .pending
            .iter()
            .filter(|(_, (c, _))| c == "local")
            .map(|(s, (_, p))| (*s, p.clone()))
            .collect();
        if live.is_empty() {
            return Vec::new();
        }
        let (serial, pending) = live[self.pick(live.len())].clone();
        let result = match pending {
            Pending::Poll => match self.next() % 10 {
                0 => Err(Failure { code: Some(-32601), ..Failure::new("unsupported") }),
                1..=2 => Err(Failure::new("boom")),
                _ => Ok(json!({"install_id": "install",
                    "profiles": [{"name": "default", "path": "/p", "canonical_session": canonical_json(0.0)}]})),
            },
            Pending::WriteRead { .. } => {
                self.revision += 1;
                Ok(list_answer(json!({}), self.revision))
            }
            Pending::Write { .. } if self.next().is_multiple_of(10) => Ok(conflict()),
            Pending::Write { .. } => Ok(applied(true)),
        };
        answer_from(&mut self.state, "local", serial, result)
    }

    /// Answer a serial that already settled: it must be ignored.
    fn answer_dead(&mut self) -> Vec<Command> {
        let dead: Vec<u64> =
            self.serials.iter().copied().filter(|s| !self.state.roster.pending.contains_key(s)).collect();
        if dead.is_empty() {
            return Vec::new();
        }
        let serial = dead[self.pick(dead.len())];
        answer_from(&mut self.state, "local", serial, Ok(json!({"install_id": "install", "profiles": []})))
    }

    fn act(&mut self) {
        let mut out = Vec::new();
        match self.next() % 16 {
            0..=2 => out = self.fire(),
            3 => transport_status(&mut self.state, &Status::Ready, &mut out),
            4 => transport_status(&mut self.state, &Status::Discovering, &mut out),
            5..=9 | 14..=15 => out = self.answer_live(),
            10 => out = self.answer_dead(),
            11 => {
                let hidden = self.next().is_multiple_of(2);
                out = hide_ev(&mut self.state, hidden);
            }
            12 => out = step(&mut self.state, Event::Roster(RosterEvent::Tab(SidebarTab::Bots))),
            _ => {}
        }
        self.record(&out);
    }

    /// Exactly one way forward: an in-flight poll with its timeout, an armed retry, or the poll
    /// clock; and never a poll while the source is down.
    fn progress(&self) -> Result<Progress, String> {
        let roster = &self.state.roster;
        let source = roster.sources.get("local").ok_or("the local source is gone")?;
        let polls = roster.pending.values().filter(|(c, p)| c == "local" && matches!(p, Pending::Poll)).count();
        let ready = source.availability == Availability::Ready && !source.unsupported;
        let (progress, owned, armed) = match source.poll {
            _ if !ready => (Progress::Down, polls == 0, true),
            PollState::InFlight { serial } => (
                Progress::InFlight,
                polls == 1,
                matches!(roster.timers.get(&serial), Some(TimerKind::Call { serial: s }) if *s == serial),
            ),
            PollState::RetryAt { token } => (
                Progress::Retry,
                polls == 0,
                matches!(roster.timers.get(&token), Some(TimerKind::Retry { connection }) if connection == "local"),
            ),
            PollState::Idle => (
                Progress::Clock,
                polls == 0,
                roster.tick_token.is_some_and(|t| matches!(roster.timers.get(&t), Some(TimerKind::PollClock))),
            ),
        };
        match (owned, armed) {
            (true, true) => Ok(progress),
            _ => Err(format!("{progress:?} with {polls} polls in flight, its clock armed: {armed}")),
        }
    }
}

#[test]
fn a_seeded_playback_keeps_every_ready_source_making_progress() {
    let mut seen = Vec::new();
    for seed in 0..16u32 {
        let mut playback = Playback::new(seed);
        for i in 0..64u32 {
            playback.act();
            let progress = playback.progress().unwrap_or_else(|e| panic!("seed {seed} step {i}: {e}"));
            seen.push(progress);
        }
    }
    assert!(seen.contains(&Progress::InFlight), "the playback polled at least once");
    assert!(seen.contains(&Progress::Retry), "the playback armed at least one retry");
}

// ---- activity seeding across sources ----

fn canonical_json(at: f64) -> Value {
    json!({"id": "c", "resolved_id": "c", "last_active": at})
}

#[test]
fn each_connections_first_poll_seeds_its_own_unread_watermark() {
    let mut state = State::default();
    state.connected = true;
    state.active_connection = Some("vps".into());
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    // `local` was polled before and already carries an unread mark and a watermark.
    state.roster.sources.insert("local".into(), source(vec![row("default", None)], Some("i1")));
    state.roster.watermarks.insert("local".into(), 10.0);
    state.roster.seen.insert(("local".into(), "default".into()), 10.0);
    state.roster.unread.insert(("local".into(), "default".into()), true);
    state.roster.sources.insert(
        "vps".into(),
        Source { availability: Availability::Ready, up: true, ever_ready: true, ..Source::default() },
    );

    let mut out = Vec::new();
    transport_status(&mut state, &Status::Ready, &mut out);
    let (_, first, _, _) = roster_call(&out);
    let history = json!({
        "install_id": "i2",
        "profiles": [{"name": "default", "path": "/p", "canonical_session": canonical_json(10.0)}]
    });
    answer_from(&mut state, "vps", first, Ok(history));
    assert_ne!(
        state.roster.unread.get(&("vps".into(), "default".into())),
        Some(&true),
        "vps's first snapshot seeds instead of badging history"
    );
    assert_eq!(
        state.roster.unread.get(&("local".into(), "default".into())),
        Some(&true),
        "the other source's mark is untouched"
    );

    // Newer activity on the same source is real mail.
    state.roster.sources.get_mut("vps").unwrap().rows = vec![{
        let mut w = row("default", None);
        w.canonical_session = serde_json::from_value(canonical_json(11.0)).ok();
        w
    }];
    let mut out = Vec::new();
    poll(&mut state, "vps", &mut out);
    let (_, second, _, _) = roster_call(&out);
    answer_from(
        &mut state,
        "vps",
        second,
        Ok(json!({
            "install_id": "i2",
            "profiles": [{"name": "default", "path": "/p", "canonical_session": canonical_json(11.0)}]
        })),
    );
    assert_eq!(state.roster.unread.get(&("vps".into(), "default".into())), Some(&true));
}

// ---- delete expiry on terminal paths ----

#[test]
fn an_expired_delete_releases_on_terminal_failure_and_its_tombstone_holds_while_a_member_carries_it() {
    let mut state = sectioned_state();
    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let (_, read_serial, _, _) = roster_call(&out);
    // The member clear's read fails: the write settles with an error, no configure is sent.
    answer_from(&mut state, "local", read_serial, Err(Failure::new("boom")));
    assert!(state.roster.write_error.is_some());
    assert!(state.roster.writes.is_empty());
    assert!(state.roster.pending_deletes.contains_key("s"), "the shield holds inside the window");

    // The undo window expires: the grave leaves without any successful poll.
    let token = state.roster.pending_deletes["s"].expiry_token;
    let expired = elapsed_page(&mut state, TIMER | token);
    assert!(!state.roster.pending_deletes.contains_key("s"), "terminal failure + expiry releases the grave");

    // The member still carries the section (its clear failed, and the user was told): the
    // tombstone keeps the user's delete. The expiry itself asked for one fresh read.
    let (_, serial, _, _) = roster_call(&expired);
    answer(&mut state, serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert!(!effective_sections(&state.roster, &rows).iter().any(|s| s.id == "s"), "the deleted section came back");

    // Once no member carries it, the tombstone leaves and later membership adopts it again.
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let saved = answer(&mut state, serial, sectioned_listing(json!({}), 2));
    assert!(saved.iter().any(|c| matches!(c, Command::SavePref { .. })), "the pruned tombstone is saved");
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer(&mut state, serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 3));
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert!(effective_sections(&state.roster, &rows).iter().any(|s| s.id == "s"), "a new filing is adopted");
}

#[test]
fn a_transport_down_settles_member_clears_and_expiry_releases_the_grave() {
    let mut state = sectioned_state();
    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let (_, read_serial, _, _) = roster_call(&out);
    assert!(read_serial > 0);
    let mut down = Vec::new();
    transport_status(&mut state, &Status::Discovering, &mut down);
    assert!(state.roster.writes.is_empty(), "leaving Ready fails the owed clear");
    assert!(state.roster.write_error.is_some());
    let token = state.roster.pending_deletes["s"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    assert!(!state.roster.pending_deletes.contains_key("s"), "offline expiry still releases the grave");
}

#[test]
fn a_delete_with_only_passive_members_reports_the_skipped_clear() {
    let bots = json!({"hermes-bots": {"sectionId": "s", "sectionName": "Clients"}});
    let mut state = State::default();
    state.connected = true;
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("local".into(), source(vec![], Some("i1")));
    state.roster.sources.insert(
        "vps".into(),
        Source {
            rows: vec![row("default", Some(bots))],
            install_id: Some("i2".into()),
            ever_ready: true,
            up: false,
            availability: Availability::Passive,
            ..Source::default()
        },
    );
    state.roster.sections.push(Section { id: "s".into(), name: "Clients".into() });

    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    assert_eq!(
        state.roster.write_error.as_ref().map(|(k, _)| k.clone()),
        Some(("vps".into(), "default".into())),
        "the skipped passive clear is reported, not silent"
    );
    assert!(roster_calls(&out, "profiles.list").is_empty() && roster_calls(&out, "profiles.configure").is_empty());
    assert!(state.roster.pending_deletes.contains_key("s"), "the shield holds until expiry");

    let token = state.roster.pending_deletes["s"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    assert!(!state.roster.pending_deletes.contains_key("s"), "expiry releases it with no writes owed");
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert!(
        !effective_sections(&state.roster, &rows).iter().any(|s| s.id == "s"),
        "the passive member still carries it: the tombstone keeps the user's delete"
    );
}

#[test]
fn a_repeated_undo_inside_the_window_is_a_noop() {
    let mut state = ready_state(vec![]);
    rost(&mut state, RosterEvent::CreateSection { id: "s".into(), name: "Clients".into() });
    rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let first = rost(&mut state, RosterEvent::UndoSectionDelete { id: "s".into() });
    assert!(first.iter().any(|c| matches!(c, Command::SavePref { .. })));
    let second = rost(&mut state, RosterEvent::UndoSectionDelete { id: "s".into() });
    assert!(second.is_empty(), "undoing twice writes nothing twice: {second:?}");
    assert!(state.roster.sections.iter().any(|s| s.id == "s"));
}

// ---- unsupported / legacy revision contract ----

#[test]
fn an_unsupported_gateway_is_not_retried_and_a_new_ready_transport_asks_again() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (_, serial, _, _) = roster_call(&out);
    let mut unsupported = Failure::new("Method not found");
    unsupported.code = Some(-32601);
    answer_from(&mut state, "local", serial, Err(unsupported));
    let source = &state.roster.sources["local"];
    assert!(source.unsupported);
    assert!(!matches!(source.poll, PollState::RetryAt { .. }), "-32601 arms no retry");
    assert!(state.roster.timers.values().all(|k| !matches!(k, TimerKind::Retry { .. })));

    // A fresh Ready generation clears the flag and polls at once.
    let mut ready = Vec::new();
    transport_status(&mut state, &Status::Ready, &mut ready);
    assert!(!state.roster.sources["local"].unsupported);
    let (_, serial2, _, _) = roster_call(&ready);
    // The next ordinary failure restarts the backoff at the first step, not a grown one.
    let failed = answer_from(&mut state, "local", serial2, Err(Failure::new("boom")));
    assert!(failed.iter().any(|c| matches!(c, Command::After { millis: 5_000, .. })), "{failed:?}");
}

#[test]
fn a_legacy_gateway_can_hide_then_unhide_without_a_cas_revision() {
    // No revision contract at all: writes are still allowed, they just carry no expected-revision
    // guard, and metadata the gateway already holds is preserved through both directions.
    let legacy_listing = |hidden: bool| {
        json!({
            "install_id": "i",
            "profiles": [{"name": "default", "path": "/p",
                "ui_meta": {"hermes-bots": {"hidden": hidden, "title": "Theirs", "custom": "keep"}}}]
        })
    };
    let mut state = ready_state(vec![row("default", None)]);
    let first = hide_ev(&mut state, true);
    let (_, read_serial, _, _) = roster_call(&first);
    let out = answer(&mut state, read_serial, legacy_listing(false));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let params = &configs[0].2;
    assert_eq!(params["name"], "default");
    let meta = &params["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], true);
    assert_eq!(meta["title"], "Theirs", "foreign fields survive the write: {meta}");
    assert_eq!(meta["custom"], "keep");
    assert!(params.get("ui_meta_expected_revisions").is_none(), "no guard is invented: {params}");

    // The gateway applied the hide; the unhide reads the new state and writes again unguarded.
    answer(&mut state, configs[0].1, applied(true));
    let second = hide_ev(&mut state, false);
    let (_, read_serial, _, _) = roster_call(&second);
    let out = answer(&mut state, read_serial, legacy_listing(true));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let params = &configs[0].2;
    assert_eq!(params["name"], "default");
    let meta = &params["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], false);
    assert_eq!(meta["custom"], "keep");
    assert!(params.get("ui_meta_expected_revisions").is_none(), "{params}");
    answer(&mut state, configs[0].1, applied(true));
    assert!(state.roster.writes.is_empty());
}

#[test]
fn sequential_writes_preserve_the_fields_the_gateway_already_holds() {
    let bots = json!({"hermes-bots": {"hidden": true, "title": "Keep", "pinned": true, "custom": "x"}});
    let mut state = ready_state(vec![row("default", Some(bots))]);

    let first = hide_ev(&mut state, false);
    let (_, read1, _, _) = roster_call(&first);
    let held = json!({"hidden": true, "title": "Keep", "pinned": true, "custom": "x"});
    let out = answer(&mut state, read1, sectioned_listing(held.clone(), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], false);
    assert_eq!(meta["title"], "Keep");
    assert_eq!(meta["pinned"], true);
    assert_eq!(meta["custom"], "x");
    let (_, write1, _, _) = roster_call(&out);
    answer(&mut state, write1, applied(true));

    // The second write reads what the gateway now holds and keeps the same foreign fields.
    let second = hide_ev(&mut state, true);
    let (_, read2, _, _) = roster_call(&second);
    let out = answer(
        &mut state,
        read2,
        sectioned_listing(json!({"hidden": false, "title": "Keep", "pinned": true, "custom": "x"}), 2),
    );
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1);
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["hidden"], true);
    assert_eq!(meta["title"], "Keep");
    assert_eq!(meta["pinned"], true);
    assert_eq!(meta["custom"], "x");
}

// ---- open acknowledgement and passive rows ----

#[test]
fn a_passive_open_is_feedback_only_and_preserves_the_unread_mark() {
    let mut state = State::default();
    state.connected = true;
    state.roster.sources.insert("local".into(), source(vec![], Some("i1")));
    let mut wire = row("default", None);
    wire.canonical_session = serde_json::from_value(canonical_json(10.0)).ok();
    state.roster.sources.insert(
        "vps".into(),
        Source {
            rows: vec![wire],
            install_id: Some("i2".into()),
            ever_ready: true,
            up: false,
            availability: Availability::Passive,
            ..Source::default()
        },
    );
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.unread.insert(("vps".into(), "default".into()), true);

    let out = rost(&mut state, RosterEvent::Open { connection: "vps".into(), profile: "default".into() });
    assert!(out.is_empty(), "a passive open emits no command: {out:?}");
    assert_eq!(state.roster.open_feedback, Some(OpenFeedback::Passive(("vps".into(), "default".into()))));
    assert_eq!(state.roster.unread.get(&("vps".into(), "default".into())), Some(&true), "the unread mark is preserved");
}

#[test]
fn an_active_open_without_a_usable_transport_or_canonical_chat_does_not_ack() {
    let mut canonical = row("default", None);
    canonical.canonical_session = serde_json::from_value(canonical_json(10.0)).ok();
    let mut state = ready_state(vec![canonical]);
    state.roster.unread.insert(("local".into(), "default".into()), true);

    // No canonical chat on the row: nothing opens, so the badge stays.
    let mut no_canonical = ready_state(vec![row("other", None)]);
    no_canonical.roster.unread.insert(("local".into(), "other".into()), true);
    let out = rost(&mut no_canonical, RosterEvent::Open { connection: "local".into(), profile: "other".into() });
    assert!(out.is_empty());
    assert_eq!(no_canonical.roster.unread.get(&("local".into(), "other".into())), Some(&true));

    // Transport down: the row exists but the gateway is not usable.
    state.roster.sources.get_mut("local").unwrap().availability = Availability::Down;
    let out = rost(&mut state, RosterEvent::Open { connection: "local".into(), profile: "default".into() });
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(state.roster.unread.get(&("local".into(), "default".into())), Some(&true));
}

#[test]
fn the_active_connection_dropped_from_the_registry_keeps_its_cached_source() {
    let mut state = State::default();
    state.connected = true;
    state.active_connection = Some("vps".into());
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i2")));
    let mut out = Vec::new();
    connections_changed(&mut state, &mut out);
    assert!(state.roster.metas.contains_key("vps"));

    // The registry forgets the connection the app is still dialed into.
    state.connections.retain(|c| c.id != "vps");
    state.connections_registry = Some(json!({
        "primary": "local",
        "connections": [{"id": "local", "kind": "local", "label": "This device"}]
    }));
    connections_changed(&mut state, &mut out);
    assert!(state.roster.sources.contains_key("vps"), "the live source is not dropped");
    assert!(merge(&state).iter().any(|r| r.connection == "vps" && r.profile == "default"));
}

#[test]
fn editing_a_passive_connections_dial_forgets_its_cached_rows() {
    let mut state = State::default();
    state.connected = true;
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i2")));
    let mut out = Vec::new();
    connections_changed(&mut state, &mut out);
    assert!(merge(&state).iter().any(|r| r.connection == "vps"));

    let out = step(&mut state, Event::ConnectionDialChanged { id: "vps".into() });
    assert!(!out.iter().any(|c| matches!(c, Command::Connect { .. })), "a passive edit dials nothing");
    assert!(state.roster.sources["vps"].rows.is_empty(), "the old endpoint's rows are forgotten");
    let seed = merge(&state).into_iter().find(|r| r.connection == "vps" && r.profile == "default");
    assert!(seed.is_some_and(|r| r.unreachable), "only the never-reached placeholder remains, not cached data");
}

#[test]
fn a_replaced_passive_endpoint_seeds_again_instead_of_badging_its_history() {
    // The endpoint is edited while passive: its cached facts — including the "already seeded"
    // mark — belong to the old endpoint and must be forgotten with them.
    let mut state = State::default();
    state.connected = true;
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("vps".into(), source(vec![row("default", None)], Some("i1")));
    state.roster.watermarks.insert("vps".into(), 0.0);
    state.roster.seen.insert(("vps".into(), "default".into()), 10.0);
    state.roster.unread.insert(("vps".into(), "default".into()), true);
    let mut out = Vec::new();
    connections_changed(&mut state, &mut out);
    assert!(state.roster.sources["vps"].availability == Availability::Passive);

    step(&mut state, Event::ConnectionDialChanged { id: "vps".into() });
    assert!(state.roster.sources["vps"].rows.is_empty());

    // The replacement endpoint's first authoritative snapshot seeds like any first poll: the
    // old endpoint's history must not badge it.
    state.active_connection = Some("vps".into());
    let mut out = Vec::new();
    transport_status(&mut state, &Status::Ready, &mut out);
    let (_, serial, _, _) = roster_call(&out);
    answer_from(
        &mut state,
        "vps",
        serial,
        Ok(json!({
            "install_id": "i2",
            "profiles": [{"name": "default", "path": "/p", "canonical_session": canonical_json(5.0)}]
        })),
    );
    assert_ne!(
        state.roster.unread.get(&("vps".into(), "default".into())),
        Some(&true),
        "the replacement's first snapshot seeds instead of badging its history"
    );
}

// ---- merge edge coverage ----

#[test]
fn the_primary_connection_owns_a_shared_install() {
    let roster = roster_with(vec![
        ("a", source(vec![row("default", None)], Some("same"))),
        ("b", source(vec![row("default", None)], Some("same"))),
    ]);
    let mut first = meta("a", "ssh", "A");
    first.primary = true;
    let rows = merge_with(&roster, &[first, meta("b", "ssh", "B")]);
    assert_eq!(rows[0].connection, "a", "primary wins over enumeration order");
    let mut second = meta("b", "ssh", "B");
    second.primary = true;
    let rows = merge_with(&roster, &[meta("a", "ssh", "A"), second]);
    assert_eq!(rows[0].connection, "b", "primary wins from either position");
}

#[test]
fn the_recent_window_is_strict() {
    let mut wire = row("default", None);
    wire.canonical_session = serde_json::from_value(canonical_json(100.0)).ok();
    let roster = roster_with(vec![("local", source(vec![wire], Some("i")))]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    let edge = 100.0 + RECENT_WINDOW_S;
    assert!(!matches_filter(&rows[0], RosterFilter::Recent, edge, false), "the boundary itself is not recent");
    assert!(matches_filter(&rows[0], RosterFilter::Recent, edge - 0.1, false));
}

#[test]
fn a_roster_answer_from_a_replaced_epoch_is_dropped() {
    let mut state = ready_state(vec![]);
    let mut out = Vec::new();
    poll(&mut state, "local", &mut out);
    let (connection, serial, _, _) = roster_call(&out);
    let stale_epoch = state.epoch();
    state.epoch += 1;
    let tag = Tag::Roster { epoch: stale_epoch, connection, serial };
    step(&mut state, Event::Answered { tag, result: Ok(json!({"install_id": "i", "profiles": []})) });
    assert!(state.roster.pending.contains_key(&serial), "the old epoch's answer did not settle the call");
    assert!(matches!(state.roster.sources["local"].poll, PollState::InFlight { .. }));
}

#[test]
fn the_active_window_is_strict() {
    let mut wire = row("default", None);
    wire.canonical_session = serde_json::from_value(canonical_json(100.0)).ok();
    let roster = roster_with(vec![("local", source(vec![wire], Some("i")))]);
    let rows = merge_with(&roster, &[meta("local", "local", "This device")]);
    let edge = 100.0 + ACTIVE_WINDOW_S;
    assert!(!rows[0].active_now(edge), "the 90 s boundary itself is not active");
    assert!(rows[0].active_now(edge - 0.1));
}

#[test]
fn an_expiring_delete_keeps_its_shield_while_a_member_write_is_pending() {
    let mut state = sectioned_state();
    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let (_, read_serial, _, _) = roster_call(&out);
    // The member clear is still owed a configure when the undo window expires.
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let (_, configure_serial, _, _) = roster_call(&out);
    assert!(!state.roster.writes.is_empty(), "the clear is still in flight");

    let token = state.roster.pending_deletes["s"].expiry_token;
    let _ = elapsed_page(&mut state, TIMER | token);
    assert!(state.roster.pending_deletes.contains_key("s"), "a pending member write keeps the grave");
    assert!(state.roster.pending_deletes["s"].undo_expired);

    // Once the configure settles, the next prune pass releases the grave without a poll.
    answer(&mut state, configure_serial, applied(true));
    assert!(!state.roster.pending_deletes.contains_key("s"), "settled chain + expiry releases the grave");
}

// ---- ordered undo: the restore is an intent like any other ----

#[test]
fn an_undo_during_the_pending_clear_coalesces_into_no_write() {
    // Delete then undo while the member clear is still owed its read: clear+restore of the same
    // membership is a no-op, so nothing is configured at all.
    let mut state = sectioned_state();
    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let (_, read_serial, _, _) = roster_call(&out);
    rost(&mut state, RosterEvent::UndoSectionDelete { id: "s".into() });
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    assert!(
        roster_calls(&out, "profiles.configure").is_empty(),
        "clear then restore of the same section changes nothing: {out:?}"
    );
    assert!(state.roster.writes.is_empty());
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert_eq!(row_section(&state.roster, &rows[0]).as_deref(), Some("s"), "the row never left its section");
}

#[test]
fn a_later_move_after_undo_beats_the_restored_section() {
    // Delete, undo, then an explicit move while the clear is still in flight: the restore is an
    // ordered intent, so the later move is the final word — the row ends unsectioned.
    let mut state = sectioned_state();
    let out = rost(&mut state, RosterEvent::DeleteSection { id: "s".into() });
    let (_, read_serial, _, _) = roster_call(&out);
    rost(&mut state, RosterEvent::UndoSectionDelete { id: "s".into() });
    move_ev(&mut state, None);
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert!(
        meta["sectionId"].is_null() && meta["sectionName"].is_null(),
        "clear, restore and the later move replay in order — the move wins: {meta}"
    );
    answer(&mut state, configs[0].1, applied(true));
    assert!(state.roster.writes.is_empty(), "no restore write trails the settled chain");
    let rows = merge_with(&state.roster, &conn_metas(&state));
    assert!(row_section(&state.roster, &rows[0]).is_none(), "the row stays where the user's last intent put it");
}

#[test]
fn an_undone_delete_returns_to_its_old_position() {
    let mut state = ready_state(vec![]);
    for (id, name) in [("a", "A"), ("b", "B"), ("c", "C")] {
        rost(&mut state, RosterEvent::CreateSection { id: id.into(), name: name.into() });
    }
    rost(&mut state, RosterEvent::DeleteSection { id: "b".into() });
    rost(&mut state, RosterEvent::UndoSectionDelete { id: "b".into() });
    let ids: Vec<&str> = state.roster.sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"], "the restored section keeps its slot: {ids:?}");
}

#[test]
fn undo_targets_the_requested_delete_not_the_newest() {
    let mut state = ready_state(vec![]);
    for (id, name) in [("a", "A"), ("b", "B")] {
        rost(&mut state, RosterEvent::CreateSection { id: id.into(), name: name.into() });
    }
    rost(&mut state, RosterEvent::DeleteSection { id: "a".into() });
    rost(&mut state, RosterEvent::DeleteSection { id: "b".into() });
    rost(&mut state, RosterEvent::UndoSectionDelete { id: "a".into() });
    assert!(state.roster.sections.iter().any(|s| s.id == "a"), "the requested delete is undone");
    assert!(!state.roster.sections.iter().any(|s| s.id == "b"), "the newer delete stays deleted");
}

// ---- effective membership reaches queued renames ----

#[test]
fn a_rename_reaches_a_member_whose_move_is_still_owed() {
    let mut state = sectioned_state();
    let first = move_ev(&mut state, Some("t"));
    let (_, read_serial, _, _) = roster_call(&first);
    rost(&mut state, RosterEvent::RenameSection { id: "t".into(), name: "Team!".into() });
    let out =
        answer(&mut state, read_serial, sectioned_listing(json!({"sectionId": "s", "sectionName": "Clients"}), 1));
    let configs = roster_calls(&out, "profiles.configure");
    assert_eq!(configs.len(), 1, "{out:?}");
    let meta = &configs[0].2["ui_meta"]["hermes-bots"];
    assert_eq!(meta["sectionId"], "t");
    assert_eq!(meta["sectionName"], "Team!", "the rename applies to the effective member: {meta}");
}

// ---- write gating: only a usable active transport is writable ----

#[test]
fn a_write_is_refused_when_its_connection_cannot_take_it() {
    // A non-active source that merely looks Ready is still not writable: roster writes only ever
    // go to the transport the user is on, and the refusal is reported.
    let mut state = State::default();
    state.connected = true;
    state.active_connection = Some("local".into());
    state.connections = vec![
        crate::Connection { id: "local".into(), kind: "local".into(), label: Text::raw("This device"), unusable: None },
        crate::Connection { id: "vps".into(), kind: "ssh".into(), label: Text::raw("VPS"), unusable: None },
    ];
    state.roster.sources.insert("local".into(), source(vec![], Some("i1")));
    state.roster.sources.insert(
        "vps".into(),
        Source {
            rows: vec![row("default", None)],
            install_id: Some("i2".into()),
            ever_ready: true,
            up: true,
            availability: Availability::Ready,
            ..Source::default()
        },
    );
    let out = rost(&mut state, RosterEvent::Hide { connection: "vps".into(), profile: "default".into(), hidden: true });
    assert_eq!(
        state.roster.write_error.as_ref().map(|(k, _)| k.clone()),
        Some(("vps".into(), "default".into())),
        "the refusal names the row it could not write"
    );
    assert!(roster_calls(&out, "profiles.list").is_empty() && roster_calls(&out, "profiles.configure").is_empty());
    assert!(state.roster.writes.is_empty());

    // The active transport itself while it is down refuses the same way.
    let mut state = ready_state(vec![row("default", None)]);
    state.roster.sources.get_mut("local").unwrap().availability = Availability::Down;
    let out = hide_ev(&mut state, true);
    assert!(state.roster.write_error.is_some());
    assert!(roster_calls(&out, "profiles.list").is_empty() && roster_calls(&out, "profiles.configure").is_empty());
    assert!(state.roster.writes.is_empty());
}

// ---- leaving Ready disarms an armed retry, whatever the reason ----

#[test]
fn leaving_ready_for_a_down_or_auth_status_disarms_the_armed_retry() {
    for status in [
        Status::Discovering,
        Status::SignInRequired { reason: "sign in again".into() },
        Status::Failed { reason: "gone".into() },
    ] {
        let mut state = ready_state(vec![]);
        let mut out = Vec::new();
        poll(&mut state, "local", &mut out);
        let (_, serial, _, _) = roster_call(&out);
        answer_from(&mut state, "local", serial, Err(Failure::new("boom")));
        assert!(matches!(state.roster.sources["local"].poll, PollState::RetryAt { .. }), "{status:?}");
        let retry_token = kind_token(&state.roster, |k| matches!(k, TimerKind::Retry { .. }));

        let mut down = Vec::new();
        transport_status(&mut state, &status, &mut down);
        assert!(
            matches!(state.roster.sources["local"].poll, PollState::Idle),
            "{status:?} must not keep the old retry armed"
        );
        assert!(state.roster.timers.values().all(|k| !matches!(k, TimerKind::Retry { .. })), "{status:?}");

        // The consumed ticket cannot fire a poll into the new generation.
        let stale = elapsed_page(&mut state, TIMER | retry_token);
        assert!(roster_calls(&stale, "profiles.list").is_empty(), "{status:?}: {stale:?}");

        // A fresh Ready asks again from scratch.
        let mut ready = Vec::new();
        transport_status(&mut state, &Status::Ready, &mut ready);
        assert!(roster_call(&ready).1 > 0, "{status:?}: Ready schedules the initial poll");
    }
}
