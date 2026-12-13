//! #516. Undo publishes restored suggestions before the host confirms the deletion.
use super::*;

fn normal_session(d: &mut Dispatcher, out: &mut OutputBuf) -> SessionId {
    let session = create_session(d, out, "undo-prediction.exe");
    assert_eq!(
        d.dispatch(
            &Request::SetInputScope {
                session,
                scope: InputScope::Normal,
            },
            out
        ),
        Reply::Message(Response::Ok)
    );
    session
}

fn commit_and_undo(
    d: &mut Dispatcher,
    session: SessionId,
    out: &mut OutputBuf,
    surface: &str,
    reading: &str,
) {
    send_keys(d, session, &[named_key(KeyCode::Enter)], out);
    assert_eq!(out.commit_text(), Some(surface));
    send_keys(
        d,
        session,
        &[modified_named_key(KeyCode::Backspace, Modifiers::CTRL)],
        out,
    );
    assert_eq!(out.delete_before(), surface);
    assert_eq!(out.preedit_text(), reading);
    assert_eq!(out.candidate_kind(), Some(CandidateKind::Suggestion));
    assert_eq!(out.candidate(0).unwrap().0, surface);
    assert_eq!(
        d.dispatch(
            &Request::UndoCommit {
                session,
                outcome: UndoCommitOutcome::Applied,
            },
            out
        ),
        Reply::Message(Response::Ok)
    );
}

#[test]
fn applied_undo_keeps_the_published_first_suggestion_available_for_immediate_acceptance() {
    for selection in [KeyCode::Space, KeyCode::Tab] {
        for method in ["shift-enter", "click", "tab-enter"] {
            let (mut d, runtime) = prediction_dispatcher();
            let mut out = OutputBuf::new();
            let session = normal_session(&mut d, &mut out);
            type_word(&mut d, session, "kana", &mut out);
            send_keys(&mut d, session, &[named_key(selection)], &mut out);
            commit_and_undo(&mut d, session, &mut out, "仮名", "かな");
            match method {
                "shift-enter" => send_keys(
                    &mut d,
                    session,
                    &[modified_named_key(KeyCode::Enter, Modifiers::SHIFT)],
                    &mut out,
                ),
                "click" => assert_eq!(
                    d.dispatch(
                        &Request::CommitCandidate {
                            session,
                            revision: 1,
                            candidate_index: 0,
                        },
                        &mut out
                    ),
                    Reply::Output
                ),
                _ => send_keys(
                    &mut d,
                    session,
                    &[named_key(KeyCode::Tab), named_key(KeyCode::Enter)],
                    &mut out,
                ),
            }
            assert_eq!(out.commit_text(), Some("仮名"), "{selection:?} {method}");
            runtime.stop().unwrap();
        }
    }
}

#[test]
fn exact_prediction_and_conversion_restore_the_same_keys_when_edited_after_undo() {
    for selection in [KeyCode::Space, KeyCode::Tab] {
        for (code, expected) in [(KeyCode::F9, "ｋａｎａｋａ"), (KeyCode::F10, "kanaka")] {
            let (mut d, runtime) = prediction_dispatcher();
            let mut out = OutputBuf::new();
            let session = normal_session(&mut d, &mut out);
            type_word(&mut d, session, "kana", &mut out);
            send_keys(&mut d, session, &[named_key(selection)], &mut out);
            commit_and_undo(&mut d, session, &mut out, "仮名", "かな");
            type_word(&mut d, session, "ka", &mut out);
            assert_eq!(out.preedit_text(), "かなか");
            send_keys(&mut d, session, &[named_key(code)], &mut out);
            assert!(!out.beep);
            assert_eq!(out.preedit_text(), expected);
            send_keys(&mut d, session, &[named_key(KeyCode::Enter)], &mut out);
            assert_eq!(out.commit_text(), Some(expected));
            runtime.stop().unwrap();
        }
    }
}

#[test]
fn restored_readings_without_complete_keystrokes_cannot_be_replaced_by_the_suffix() {
    for source in ["completion", "reconvert-undo", "reconvert-escape"] {
        for code in [KeyCode::F9, KeyCode::F10] {
            let (mut d, runtime) = prediction_dispatcher();
            let mut out = OutputBuf::new();
            let session = normal_session(&mut d, &mut out);
            let expected = if source == "completion" {
                type_word(&mut d, session, "kana", &mut out);
                send_keys(&mut d, session, &[named_key(KeyCode::Tab); 2], &mut out);
                commit_and_undo(&mut d, session, &mut out, "彼方", "かなた");
                "かなたか"
            } else {
                assert_eq!(
                    d.dispatch(
                        &Request::Reconvert {
                            session,
                            text: "仮名".into(),
                            preview: false,
                        },
                        &mut out
                    ),
                    Reply::Output
                );
                if source == "reconvert-undo" {
                    commit_and_undo(&mut d, session, &mut out, "仮名", "かな");
                } else {
                    send_keys(&mut d, session, &[named_key(KeyCode::Escape)], &mut out);
                }
                "かなか"
            };
            type_word(&mut d, session, "ka", &mut out);
            assert_eq!(out.preedit_text(), expected);
            send_keys(&mut d, session, &[named_key(code)], &mut out);
            assert!(out.beep, "{source} {code:?}");
            assert_eq!(out.preedit_text(), expected);
            send_keys(&mut d, session, &[named_key(KeyCode::Enter)], &mut out);
            assert_eq!(out.commit_text(), Some(expected));
            runtime.stop().unwrap();
        }
    }
}
