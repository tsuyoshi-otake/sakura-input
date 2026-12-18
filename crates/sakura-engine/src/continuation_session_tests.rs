use super::*;
use sakura_rerank_proto::continuation::Left;

fn commit(host: &str, scope: InputScope, active: bool) -> Session {
    let mut session = Session::new(host);
    session.apply_input_scope(scope);
    session.set_continuation_active(active);
    session.preedit.push_str("まえ").unwrap();
    session.record_current_commit("前", 1, 0, 1);
    session.reset();
    session
}

#[test]
fn only_classified_ordinary_commits_survive_the_composition() {
    for scope in [
        InputScope::Password,
        InputScope::Unclassified,
        InputScope::Url,
        InputScope::Email,
        InputScope::Digits,
    ] {
        let mut session = commit("editor.exe", scope, true);
        session.apply_input_scope(InputScope::Normal);
        assert_eq!(session.continuation_left(), Left::EMPTY);
    }
    assert_eq!(
        commit("editor.exe", InputScope::Normal, false).continuation_left(),
        Left::EMPTY
    );
    assert_eq!(
        commit(SAKURA_RENDERER_PROCESS_NAME, InputScope::Normal, true).continuation_left(),
        Left::EMPTY
    );
    let mut session = commit("editor.exe", InputScope::Normal, true);
    assert_eq!(session.continuation_left(), Left::from_commit("前"));
    session.preedit.push_str("あと").unwrap();
    session.record_current_commit("後", 2, 0, 1);
    assert_eq!(session.continuation_left(), Left::from_commit("後"));
    session.record_current_commit_without_cache("後", 2, 0, 1);
    assert_eq!(session.continuation_left(), Left::EMPTY);
}

#[test]
fn only_the_latest_commit_is_available_until_a_sentence_ends() {
    let mut session = Session::new("editor.exe");
    session.apply_input_scope(InputScope::Normal);
    session.set_continuation_active(true);
    for (text, expected) in [
        ("昨日は", "昨日は"),
        ("新宿に", "新宿に"),
        ("遊びに", "遊びに"),
        ("行きました", ""),
        ("今日も", "今日も"),
        ("晴れ。", ""),
    ] {
        session.preedit.push_str("よみ").unwrap();
        session.record_current_commit(text, 1, 0, 1);
        session.reset();
        assert_eq!(session.continuation_left(), Left::from_commit(expected));
    }
}

#[test]
fn boundaries_do_not_reactivate_previous_text() {
    for boundary in 0..8 {
        let mut session = commit("editor.exe", InputScope::Normal, true);
        assert_ne!(session.continuation_left(), Left::EMPTY);
        match boundary {
            0 => session.reset_document_context(),
            1 => session.reset_carryover(),
            2 => {
                session.apply_input_scope(InputScope::Unclassified);
            }
            3 => {
                session.apply_input_scope(InputScope::Password);
            }
            4 => session.set_continuation_active(false),
            5 => {
                session.undo_commit().unwrap();
                assert!(session.acknowledge_undo_commit());
            }
            6 => session.clear_commit_cache(),
            _ => {
                session.stage_reconversion_mode(Mode::Hiragana);
                session.reset();
            }
        }
        session.apply_input_scope(InputScope::Normal);
        session.set_continuation_active(true);
        assert_eq!(session.continuation_left, Left::EMPTY);
    }
}
