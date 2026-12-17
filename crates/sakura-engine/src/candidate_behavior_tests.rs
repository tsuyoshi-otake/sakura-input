//! #515. Exercise display order, keyboard focus and commit through the same dispatcher.
use super::*;

fn session_in(dispatcher: &mut Dispatcher, out: &mut OutputBuf, mode: Mode) -> SessionId {
    let session = create_session(dispatcher, out, "candidate-behavior.exe");
    assert_eq!(
        dispatcher.dispatch(
            &Request::SetInputScope {
                session,
                scope: InputScope::Normal
            },
            out
        ),
        Reply::Message(Response::Ok)
    );
    assert_eq!(
        dispatcher.dispatch(&Request::SetMode { session, mode }, out),
        Reply::Message(Response::InputMode { mode })
    );
    session
}

#[test]
fn preview_and_first_tab_are_different_even_when_row_zero_does_not_move() {
    let (mut d, runtime) = prediction_dispatcher();
    let mut out = OutputBuf::new();
    let id = session_in(&mut d, &mut out, Mode::Hiragana);
    type_word(&mut d, id, "kana", &mut out);
    let preview = out.to_output().candidates.unwrap();
    assert!(preview.is_suggestion_preview());
    assert_eq!(preview.visible_range(), preview.current_page_range());
    assert_eq!(out.preedit_text(), "かな");
    send_keys(&mut d, id, &[named_key(KeyCode::Tab)], &mut out);
    let focused = out.to_output().candidates.unwrap();
    assert!(!focused.is_suggestion_preview());
    assert_eq!(preview.selected, focused.selected);
    assert_eq!(preview.items, focused.items);
    assert_eq!(out.preedit_text(), focused.items[0].text);
    send_keys(&mut d, id, &[named_key(KeyCode::Escape)], &mut out);
    assert_eq!(out.preedit_text(), "かな");
    assert_eq!(out.candidate_kind(), None);
    runtime.stop().unwrap();
}

#[test]
fn prediction_page_continues_into_conversion_without_changing_the_default_or_digit_policy() {
    // Synthetic homophones deliberately put the top prediction on page two.
    let mut source = String::from("# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n");
    for i in 0..14 {
        writeln!(
            source,
            "かな\t候補{i}\t0\t0\t{}\t1\t{}\trow{i}",
            10 + i,
            if i == 12 { "predict" } else { "" }
        )
        .unwrap();
    }
    source.push_str("かなた\t彼方\t0\t0\t1\t2\tpredict\tlonger\n");
    let conversion = prediction_conversion_from_source("page.tsv", &source);
    for preset in Preset::ALL {
        for method in ["plain", "literal", "number", "click", "navigate", "resize"] {
            let (mut d, runtime) = phase_one_prediction_dispatcher(
                conversion.clone(),
                Arc::new(LearningService::memory()),
            );
            d.apply_runtime_configuration(
                Preferences {
                    keymap_preset: preset,
                    ..Preferences::default()
                },
                Arc::from([]),
            )
            .unwrap();
            let mut out = OutputBuf::new();
            let id = session_in(&mut d, &mut out, Mode::Hiragana);
            type_word(&mut d, id, "kana", &mut out);
            let predictions = out.to_output().candidates.unwrap();
            assert!(
                predictions.items.iter().any(|c| c.annotation == "row12"),
                "{predictions:?}"
            );
            assert!(predictions.items.iter().any(|c| c.text == "彼方"));
            send_keys(&mut d, id, &[named_key(KeyCode::Space)], &mut out);
            let page = out.to_output().candidates.unwrap();
            assert_eq!(page.kind, CandidateKind::Conversion);
            assert_eq!(page.visible_range(), 0..CANDIDATE_PAGE_SIZE);
            assert_eq!(out.preedit_text(), "候補0");
            assert!(!page.items.iter().any(|c| c.text == "彼方"));
            let slot = page
                .items
                .iter()
                .position(|c| c.annotation == "row12")
                .unwrap();
            assert!(page.visible_range().contains(&slot), "{page:?}");
            assert!(slot >= 3);
            let target = &page.items[slot].text;
            match method {
                "plain" => send_keys(&mut d, id, &[named_key(KeyCode::Enter)], &mut out),
                "literal" => send_keys(&mut d, id, &[char_key('2')], &mut out),
                "number" => send_keys(
                    &mut d,
                    id,
                    &[
                        named_key(KeyCode::Down),
                        char_key(char::from(b'1' + slot as u8)),
                    ],
                    &mut out,
                ),
                "click" => assert_eq!(
                    d.dispatch(
                        &Request::CommitCandidate {
                            session: id,
                            revision: 1,
                            candidate_index: slot as u16,
                        },
                        &mut out
                    ),
                    Reply::Output
                ),
                "navigate" => {
                    send_keys(&mut d, id, &vec![named_key(KeyCode::Down); slot], &mut out);
                    assert_eq!(out.preedit_text(), target);
                    send_keys(&mut d, id, &[named_key(KeyCode::Enter)], &mut out);
                }
                "resize" => {
                    send_keys(
                        &mut d,
                        id,
                        &[modified_named_key(KeyCode::Left, Modifiers::SHIFT)],
                        &mut out,
                    );
                    assert_eq!(
                        d.sessions.get(id).unwrap().prediction_order,
                        PredictionOrder::default()
                    );
                    runtime.stop().unwrap();
                    continue;
                }
                _ => unreachable!(),
            }
            let expected = if matches!(method, "plain" | "literal") {
                "候補0"
            } else {
                target
            };
            assert_eq!(out.commit_text(), Some(expected), "{preset:?} {method}");
            if method == "literal" {
                assert_eq!(out.preedit_text(), "2");
            }
            assert_eq!(
                d.sessions.get(id).unwrap().prediction_order,
                PredictionOrder::default()
            );
            runtime.stop().unwrap();
        }
    }
}

#[test]
fn normalized_prediction_rows_keep_the_first_representative_across_selection_methods() {
    let conversion = prediction_conversion_from_source("duplicate.tsv", concat!(
        "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n",
        "かな\tカナ\t0\t0\t10\t10\tpredict\tfirst\n",
        "かな\tかな\t0\t0\t20\t20\tpredict\tduplicate\n",
        "かな\t仮名\t0\t0\t30\t30\tpredict\tdistinct\n",
        "かなた\t彼方\t0\t0\t40\t40\tpredict\tlast\n",
    ));
    let learning = Arc::new(LearningService::memory());
    let (mut d, runtime) = phase_one_prediction_dispatcher(conversion, learning.clone());
    for (mode, first) in [(Mode::Katakana, "カナ"), (Mode::HalfKatakana, "ｶﾅ")] {
        for method in ["enter", "digit", "click", "reverse"] {
            learning.clear().unwrap();
            let mut out = OutputBuf::new();
            let session = session_in(&mut d, &mut out, mode);
            type_word(&mut d, session, "kana", &mut out);
            assert_eq!(out.preedit_text(), first);
            assert_eq!(out.candidate_count(), 3);
            assert_eq!(out.candidate(0), Some((first, "first")));
            assert_eq!(out.candidate(1), Some(("仮名", "distinct")));
            assert_eq!(out.candidate(2).unwrap().0, "彼方");
            send_keys(&mut d, session, &[named_key(KeyCode::Tab)], &mut out);
            assert_eq!(out.selected_candidate(), Some(1));
            assert_eq!(out.preedit_text(), "仮名");
            match method {
                "click" => assert_eq!(
                    d.dispatch(
                        &Request::CommitCandidate {
                            session,
                            revision: 1,
                            candidate_index: 1,
                        },
                        &mut out
                    ),
                    Reply::Output
                ),
                "digit" => send_keys(&mut d, session, &[char_key('2')], &mut out),
                "reverse" => send_keys(
                    &mut d,
                    session,
                    &[named_key(KeyCode::Up), named_key(KeyCode::Enter)],
                    &mut out,
                ),
                _ => send_keys(&mut d, session, &[named_key(KeyCode::Enter)], &mut out),
            }
            assert_eq!(
                out.commit_text(),
                Some(if method == "reverse" { first } else { "仮名" })
            );
            assert_eq!(
                d.dispatch(&Request::DeleteSession { session }, &mut out),
                Reply::Message(Response::Ok)
            );
        }
    }
    runtime.stop().unwrap();
}

#[test]
fn duplicate_history_row_preserves_its_original_deletion_key() {
    let path = phase_one_learning_path("normalized-history");
    let learning = Arc::new(LearningService::open(&path).unwrap());
    learning.learn("かな", "カナ", 0, 1);
    learning.maintain().unwrap();
    let (mut d, runtime) =
        phase_one_prediction_dispatcher(equal_reading_prediction_conversion(), learning.clone());
    let mut out = OutputBuf::new();
    let session = session_in(&mut d, &mut out, Mode::HalfKatakana);
    type_word(&mut d, session, "kana", &mut out);
    assert_eq!(out.candidate_count(), 2);
    assert_eq!(out.candidate(0).unwrap().0, "ｶﾅ");
    assert_eq!(out.candidate_history_identity(0), Some(("かな", "カナ")));
    send_keys(
        &mut d,
        session,
        &[named_key(KeyCode::Tab), named_key(KeyCode::Up)],
        &mut out,
    );
    assert_eq!(out.selected_candidate(), Some(0));
    let generation = learning.generation();
    send_keys(
        &mut d,
        session,
        &[modified_named_key(KeyCode::Delete, Modifiers::CTRL)],
        &mut out,
    );
    assert!(out.consumed && !out.beep);
    assert!(learning.generation() > generation);
    assert_eq!(out.candidate(0).unwrap().0, "ｶﾅ");
    assert_eq!(out.candidate_history_identity(0), None);
    runtime.stop().unwrap();
    drop(d);
    drop(learning);
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn selected_prediction_survives_commit_and_ime_toggle_but_not_escape() {
    let (mut d, runtime) = prediction_dispatcher();
    for method in ["commit", "toggle", "escape"] {
        let mut out = OutputBuf::new();
        let session = session_in(&mut d, &mut out, Mode::Hiragana);
        type_word(&mut d, session, "kana", &mut out);
        send_keys(
            &mut d,
            session,
            &[named_key(KeyCode::Tab), named_key(KeyCode::Tab)],
            &mut out,
        );
        assert_eq!(out.preedit_text(), "彼方");
        if method == "commit" {
            assert_eq!(
                d.dispatch(&Request::Commit { session }, &mut out),
                Reply::Output
            );
        } else {
            if method == "escape" {
                send_keys(&mut d, session, &[named_key(KeyCode::Escape)], &mut out);
            }
            send_keys(
                &mut d,
                session,
                &[named_key(KeyCode::HankakuZenkaku)],
                &mut out,
            );
            assert_eq!(out.mode, Some(Mode::Direct));
        }
        assert_eq!(
            out.commit_text(),
            Some(if method == "escape" {
                "かな"
            } else {
                "彼方"
            })
        );
    }
    runtime.stop().unwrap();
}

#[test]
fn page_down_reaches_a_short_final_page_from_the_last_slot() {
    let mut d = conversion_dispatcher();
    let mut out = OutputBuf::new();
    let session = session_in(&mut d, &mut out, Mode::Hiragana);
    type_word(&mut d, session, "kana", &mut out);
    send_keys(&mut d, session, &[named_key(KeyCode::Space)], &mut out);
    let n = out.candidate_count();
    assert!(n > CANDIDATE_PAGE_SIZE && n < 2 * CANDIDATE_PAGE_SIZE);
    send_keys(
        &mut d,
        session,
        &[named_key(KeyCode::Down); CANDIDATE_PAGE_SIZE - 1],
        &mut out,
    );
    assert_eq!(out.selected_candidate(), Some(8));
    send_keys(&mut d, session, &[named_key(KeyCode::PageDown)], &mut out);
    assert_eq!(out.selected_candidate().map(usize::from), Some(n - 1));
    let last = out.preedit_text().to_owned();
    send_keys(&mut d, session, &[named_key(KeyCode::PageUp)], &mut out);
    assert_eq!(
        out.selected_candidate().map(usize::from),
        Some(n - 1 - CANDIDATE_PAGE_SIZE)
    );
    send_keys(
        &mut d,
        session,
        &[named_key(KeyCode::PageDown), named_key(KeyCode::Enter)],
        &mut out,
    );
    assert_eq!(out.commit_text(), Some(last.as_str()));
}

#[test]
fn one_page_does_not_cycle_and_cancel_keeps_the_unedited_literal() {
    for cancel in [KeyCode::Escape, KeyCode::Backspace] {
        let mut d = conversion_dispatcher();
        let mut out = OutputBuf::new();
        let session = session_in(&mut d, &mut out, Mode::Hiragana);
        type_word(&mut d, session, "git", &mut out);
        send_keys(&mut d, session, &[named_key(KeyCode::Space)], &mut out);
        assert_eq!(out.preedit_text(), "git");
        assert_eq!(out.candidate_count(), 2);
        for key in [KeyCode::PageDown, KeyCode::PageUp] {
            send_keys(&mut d, session, &[named_key(key)], &mut out);
            assert_eq!(out.preedit_text(), "git");
        }
        send_keys(
            &mut d,
            session,
            &[named_key(cancel), named_key(KeyCode::Space)],
            &mut out,
        );
        assert_eq!(out.preedit_text(), "git");
        send_keys(
            &mut d,
            session,
            &[named_key(cancel), char_key('a')],
            &mut out,
        );
        assert_eq!(out.preedit_text(), "ぎた");
    }
}
