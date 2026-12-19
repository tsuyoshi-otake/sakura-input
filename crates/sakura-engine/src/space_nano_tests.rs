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
fn new_surface_is_pinned_without_predictions_until_enter_click_or_number() {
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
        assert_eq!(out.preedit_text(), "香奈");
        assert_eq!(out.candidate(0), Some(("香奈", "Mitsume nano")));
        assert_eq!(out.candidate(1).unwrap().0, "仮名");
        assert!(out.candidate_detail().is_none());
        let expected = if key.as_ref().is_some_and(|k| k.ch == Some('2')) {
            "仮名"
        } else {
            "香奈"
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
                candidate_index: 0,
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
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Down)], &mut out);
    assert_eq!(out.preedit_text(), "仮名");
    send_keys(
        &mut dispatcher,
        id,
        &[named_key(KeyCode::Up), named_key(KeyCode::Enter)],
        &mut out,
    );
    assert_eq!(out.commit_text(), Some("香奈"));
}

#[test]
fn matching_spelling_keeps_dictionary_identity_and_one_visible_row() {
    let (mut dispatcher, id) = ready("加奈");
    let mut out = OutputBuf::new();
    send_keys(&mut dispatcher, id, &[named_key(KeyCode::Space)], &mut out);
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
