//! #516. Settle the last commit without disturbing earlier ranking or spacing.
use super::*;
use crate::session::COMMIT_CACHE_CAPACITY;

#[test]
fn shared_learning_epoch_drops_recent_choices_only_on_explicit_clear() {
    let (learning, mut d, mut out, session) = staged_learning_dispatcher();
    let mut settings = Dispatcher::new_with_services(conversion_fixture(), learning).unwrap();
    commit_second_kana_candidate(&mut d, session, &mut out);
    type_word(&mut d, session, "kana", &mut out);
    let has_choice = |d: &Dispatcher| {
        d.sessions
            .get(session)
            .unwrap()
            .cached_surface_fingerprint("かな")
            .is_some()
    };
    assert!(has_choice(&d));
    assert_eq!(
        settings.dispatch(&Request::ClearLearning, &mut out),
        Reply::Message(Response::Ok)
    );
    let space = named_key(KeyCode::Space);
    assert_eq!(
        d.dispatch(
            &Request::ProbeKey {
                session,
                scope: InputScope::Normal,
                fresh_context: false,
                key: KeyInput {
                    test_only: true,
                    ..space
                },
            },
            &mut out
        ),
        Reply::Output
    );
    // Probe decides consumption without running dictionary conversion.
    assert!(out.consumed);
    assert_eq!(out.preedit_text(), "かな");
    assert!(has_choice(&d), "probe must not change the real session");
    send_keys(&mut d, session, &[space], &mut out);
    assert_eq!(out.preedit_text(), "仮名");
    assert!(!has_choice(&d));
}

#[test]
fn undo_of_literal_preserves_a_prior_homophone_choice() {
    let mut d = conversion_dispatcher();
    let mut out = OutputBuf::new();
    let session = create_session(&mut d, &mut out, "editor.exe");
    commit_second_kana_candidate(&mut d, session, &mut out);
    type_word(&mut d, session, "git", &mut out);
    send_keys(
        &mut d,
        session,
        &[named_key(KeyCode::Space), named_key(KeyCode::Enter)],
        &mut out,
    );
    assert_eq!(out.commit_text(), Some("git"));
    send_keys(
        &mut d,
        session,
        &[modified_named_key(KeyCode::Backspace, Modifiers::CTRL)],
        &mut out,
    );
    assert_eq!(out.delete_before(), "git");
    let applied = Request::UndoCommit {
        session,
        outcome: UndoCommitOutcome::Applied,
    };
    assert_eq!(d.dispatch(&applied, &mut out), Reply::Message(Response::Ok));
    send_keys(&mut d, session, &[named_key(KeyCode::Escape)], &mut out);
    type_word(&mut d, session, "kana", &mut out);
    send_keys(&mut d, session, &[named_key(KeyCode::Space)], &mut out);
    assert_eq!(out.preedit_text(), "加奈");
}

fn commit(session: &mut Session, text: &str) {
    session.preedit.push_str(text).unwrap();
    session.record_current_commit(text, 0, 0, 1);
    session.reset();
}

fn fill_then_overwrite(session: &mut Session) {
    commit(session, "最初");
    for _ in 1..COMMIT_CACHE_CAPACITY {
        commit(session, "中間");
    }
    assert!(session.cached_surface_fingerprint("最初").is_some());
    commit(session, "最後");
    assert!(session.cached_surface_fingerprint("最初").is_none());
}

#[test]
fn undo_only_removes_the_live_entry_and_reuses_its_slot_after_wraparound() {
    let mut session = Session::new("editor.exe");
    fill_then_overwrite(&mut session);
    assert!(session.undo_commit().is_some());
    assert!(session.reject_undo_commit());
    assert!(session.cached_surface_fingerprint("最後").is_some());
    assert!(session.cached_surface_fingerprint("最初").is_none());
    assert!(session.undo_commit().is_some());
    assert!(session.acknowledge_undo_commit());
    assert!(session.cached_surface_fingerprint("最後").is_none());
    assert!(session.cached_surface_fingerprint("最初").is_none());
    assert!(session.cached_surface_fingerprint("中間").is_some());
    session.reset();
    commit(&mut session, "次");
    assert!(session.cached_surface_fingerprint("次").is_some());
    assert!(session.cached_surface_fingerprint("最初").is_none());
}

#[test]
fn clearing_ranking_during_undo_preserves_the_transaction_without_reviving_entries() {
    let mut table = SessionTable::new();
    let id = table.create("editor.exe").unwrap();
    let session = table.get_mut(id).unwrap();
    fill_then_overwrite(session);
    assert!(session.undo_commit().is_some());
    table.clear_commit_caches();
    let session = table.get_mut(id).unwrap();
    assert!(session.acknowledge_undo_commit());
    assert_eq!(session.preedit.as_str(), "最後");
    for reading in ["最初", "中間", "最後"] {
        assert!(session.cached_surface_fingerprint(reading).is_none());
    }
}

#[test]
fn idle_space_width_follows_the_last_commit_remaining_in_the_document() {
    for (first, last, full) in [("あ", "Git", true), ("Git", "あ", false)] {
        let mut session = Session::new("editor.exe");
        commit(&mut session, first);
        commit(&mut session, last);
        assert!(session.undo_commit().is_some());
        assert!(session.reject_undo_commit());
        assert_eq!(session.idle_space_is_full(false), !full);
        assert!(session.undo_commit().is_some());
        assert!(session.acknowledge_undo_commit());
        session.reset();
        assert_eq!(session.idle_space_is_full(false), full);
    }
}

#[test]
fn idle_space_forgets_ascii_after_unknown_undo_or_document_reset() {
    let mut session = Session::new("editor.exe");
    commit(&mut session, "Git");
    assert!(session.undo_commit().is_some());
    assert!(session.abort_undo_commit());
    assert!(session.idle_space_is_full(false));
    commit(&mut session, "Git");
    session.reset_document_context();
    assert!(session.idle_space_is_full(false));
}
