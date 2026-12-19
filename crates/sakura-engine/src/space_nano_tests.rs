use super::*;

fn fixture(
    scope: NeuralRerankerScope,
    field: Option<InputScope>,
) -> (Dispatcher, SessionId, Arc<LongConversionService>) {
    // The fixture's system costs must be above the user proper noun cost.
    let conversion = prediction_conversion_from_source("nano-space.tsv", concat!(
        "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n",
        "かな\t仮名\t0\t0\t2600\t-\t\tkana\n",
        "かな\t加奈\t0\t0\t2700\t-\t\tperson\n"
    ));
    let mut dispatcher = Dispatcher::new_with_configuration(
        conversion,
        Arc::new(LearningService::memory()),
        Preferences {
            neural_reranker_scope: scope,
            prediction_enabled: false,
            suggest_accept: SuggestAccept::Disabled,
            ..Preferences::default()
        },
    )
    .unwrap();
    let service = LongConversionService::test_nano_service();
    dispatcher.set_long_conversion(Some(service.clone()));
    let mut out = OutputBuf::new();
    let session = create_session(&mut dispatcher, &mut out, "editor.exe");
    if let Some(scope) = field {
        dispatcher.dispatch(&Request::SetInputScope { session, scope }, &mut out);
    }
    type_word(&mut dispatcher, session, "kana", &mut out);
    (dispatcher, session, service)
}

fn ready(surface: &str) -> (Dispatcher, SessionId) {
    let (dispatcher, id, service) = fixture(
        NeuralRerankerScope::AllNormalConversions,
        Some(InputScope::Normal),
    );
    assert!(service.test_finish_nano(surface));
    (dispatcher, id)
}

#[test]
fn space_preserves_default_and_pins_alternative_without_predictions() {
    let mut out = OutputBuf::new();
    for key in [
        None,
        Some(named_key(KeyCode::Enter)),
        Some(char_key('1')),
        Some(char_key('2')),
    ] {
        let (mut dispatcher, session) = ready("香奈");
        send_keys(
            &mut dispatcher,
            session,
            &[named_key(KeyCode::Space)],
            &mut out,
        );
        assert_eq!(out.candidate_kind(), Some(CandidateKind::Conversion));
        assert_eq!(out.preedit_text(), "仮名");
        assert_eq!(out.candidate(0).unwrap().0, "仮名");
        assert_eq!(out.candidate(1), Some(("香奈", "Mitsume nano")));
        assert_eq!(
            out.candidate_presentation(),
            Some(sakura_proto::types::CandidatePresentation::UnfocusedPage)
        );
        let expected = if key.as_ref().is_none_or(|k| k.ch == Some('2')) {
            "香奈"
        } else {
            "仮名"
        };
        if key.as_ref().is_some_and(|k| k.ch.is_some()) {
            send_keys(
                &mut dispatcher,
                session,
                &[named_key(KeyCode::Tab)],
                &mut out,
            );
        }
        let request = match key {
            Some(key) => Request::SendKey { session, key },
            None => Request::CommitCandidate {
                session,
                revision: 1,
                candidate_index: 1,
            },
        };
        assert_eq!(dispatcher.dispatch(&request, &mut out), Reply::Output);
        assert_eq!(out.commit_text(), Some(expected));
        assert!(!dispatcher
            .sessions
            .get(session)
            .unwrap()
            .has_retained_segments());
    }
}

#[test]
fn navigation_and_resize_do_not_reuse_the_wrong_row() {
    let (mut dispatcher, id) = ready("香奈");
    let mut out = OutputBuf::new();
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    let mut resized = dispatcher.sessions.get(id).unwrap().clone();
    assert!(resized.resize_focused_segment(false));
    assert!(!resized.has_retained_segments());
    assert!(resized.space_rows.is_none());
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Down)], &mut out);
    assert_eq!(out.preedit_text(), "香奈");
    send_keys(
        &mut dispatcher,
        id,
        &[named_key(KeyCode::Up), named_key(KeyCode::Enter)],
        &mut out,
    );
    assert_eq!(out.commit_text(), Some("仮名"));
}

#[test]
fn matching_spelling_keeps_dictionary_identity_and_one_visible_row() {
    let (mut dispatcher, id) = ready("加奈");
    let mut out = OutputBuf::new();
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    assert_eq!(out.preedit_text(), "仮名");
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Down)], &mut out);
    assert_eq!(out.preedit_text(), "加奈");
    assert_eq!(
        out.candidate(out.selected_candidate().unwrap() as usize),
        Some(("加奈", "person"))
    );
    assert_eq!(
        (0..out.candidate_count())
            .filter(|&i| out.candidate(i).unwrap().0 == "加奈")
            .count(),
        1
    );
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Enter)], &mut out);
    assert_eq!(out.commit_text(), Some("加奈"));
}

#[test]
fn explicit_learning_precedes_a_ready_nano_answer() {
    let (mut dispatcher, id) = ready("香奈");
    let mut out = OutputBuf::new();
    dispatcher
        .learning
        .as_ref()
        .unwrap()
        .learn("かな", "加奈", 0, 0);
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    assert_eq!(out.preedit_text(), "加奈");
}

#[test]
fn user_dictionary_and_late_or_stale_answers_do_not_replace_the_local_choice() {
    let mut out = OutputBuf::new();
    let (mut dispatcher, id) = ready("香奈");
    dispatcher
        .conversion
        .as_ref()
        .unwrap()
        .replace_user_dictionary(
            UserDictionary::parse_tsv(
                "reading\tsurface\tpos\tcomment\nかな\t佳奈\tproper-noun\tuser\n",
            )
            .unwrap(),
        );
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    assert_eq!(out.preedit_text(), "佳奈");

    let (mut dispatcher, id, service) = fixture(
        NeuralRerankerScope::AllNormalConversions,
        Some(InputScope::Normal),
    );
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    assert_eq!(out.preedit_text(), "仮名");
    assert!(service.test_finish_nano("香奈"));
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Enter)], &mut out);
    assert_eq!(out.commit_text(), Some("仮名"));

    let (mut dispatcher, id) = ready("香奈");
    type_word(&mut dispatcher, id, "i", &mut out);
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
    assert_ne!(out.preedit_text(), "香奈");
    assert!(!dispatcher.sessions.get(id).unwrap().has_retained_segments());
}

#[test]
fn passive_page_refresh_is_owned_and_a_queued_click_wins() {
    for click in [false, true] {
        let (base, _, service) = fixture(
            NeuralRerankerScope::AllNormalConversions,
            Some(InputScope::Normal),
        );
        let conv = base.conversion.unwrap();
        let (mut dispatcher, _runtime) =
            phase_one_prediction_dispatcher(conv, Arc::new(LearningService::memory()));
        dispatcher.neural_reranker_scope = NeuralRerankerScope::AllNormalConversions;
        dispatcher.set_long_conversion(Some(service.clone()));
        let mut out = OutputBuf::new();
        let id = create_session(&mut dispatcher, &mut out, "editor.exe");
        dispatcher.dispatch(
            &Request::SetInputScope {
                session: id,
                scope: InputScope::Normal,
            },
            &mut out,
        );
        type_word(&mut dispatcher, id, "kana", &mut out);
        let board = crate::ui::UiBoard::new();
        let owner = dispatcher.ui_owner();
        let preferences = Preferences {
            neural_reranker_scope: NeuralRerankerScope::AllNormalConversions,
            ..Preferences::default()
        };
        let profiles = dispatcher.app_profiles.clone();
        assert!(dispatcher.pending_preview(id));
        assert_eq!(out.candidate(0).unwrap().0, "仮名");
        let keep = if dispatcher.prediction_cache.local_preview {
            0
        } else {
            out.candidate_count()
        };
        board.publish_output_from(owner, id, &out, 0);
        let anchor = sakura_proto::ScreenRect {
            left: 5,
            top: 5,
            right: 15,
            bottom: 15,
        };
        assert!(board.publish_placement_from(owner, id, Some(anchor), None, true));
        let revision = board.wait_past(0).0.revision;
        if click {
            assert!(board.queue_candidate_commit(revision, 0));
        }
        assert!(service.test_finish_nano("香奈"));
        dispatcher.refresh_preview(id, &board, &preferences, &profiles, &mut out);
        let state = board.wait_past(0).0;
        let expected = if click { "仮名" } else { "香奈" };
        let items = state.candidates.unwrap().items;
        let target = if click { 0 } else { keep };
        assert_eq!(items[target].text, expected, "{items:?}");
        if click {
            assert!(items.iter().all(|i| i.text != "香奈"));
        }
        if keep > 0 {
            assert_eq!(items[0].text, "仮名");
        }
        assert_eq!(state.revision == revision, click);
        assert!(!dispatcher.pending_preview(id));
        dispatcher.dispatch(
            &Request::CommitCandidate {
                session: id,
                revision: state.revision,
                candidate_index: target as u16,
            },
            &mut out,
        );
        assert_eq!(out.commit_text(), Some(expected));
    }
}

#[test]
fn disabled_sensitive_and_unclassified_fields_do_not_request_generation() {
    for field in [
        None,
        Some(InputScope::Password),
        Some(InputScope::Url),
        Some(InputScope::Digits),
        Some(InputScope::Email),
    ] {
        let (_, _, service) = fixture(NeuralRerankerScope::AllNormalConversions, field);
        assert!(!service.test_finish_nano("香奈"));
    }
    for scope in [NeuralRerankerScope::Off, NeuralRerankerScope::LongTextOnly] {
        let (mut dispatcher, id, service) = fixture(scope, Some(InputScope::Normal));
        assert!(!service.test_finish_nano("香奈"));
        let mut out = OutputBuf::new();
        send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
        assert_eq!(out.preedit_text(), "仮名");
    }
}
