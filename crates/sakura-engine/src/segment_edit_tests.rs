//! #514. Candidate ownership and physical-key boundaries during segment edits.
use super::*;
use sakura_proto::Modifiers;
use std::sync::OnceLock;

fn dictionary() -> Arc<ConversionService> {
    static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
    let image = IMAGE.get_or_init(|| {
        let source = concat!(
            "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n",
            "かな\t仮名\t0\t0\t100\t100\t\t\n",
            "かな\t加奈\t0\t0\t200\t200\t\t\n",
            "かん\t感\t0\t0\t100\t100\t\t\n",
            "じ\t字\t0\t0\t100\t100\t\t\n",
            "openai\tOpenAI\t0\t0\t100\t100\tit\t\n",
        );
        let entries = dictc_core::parse_entries("edit.tsv", source).unwrap();
        let matrix = dictc_core::parse_connection(
            "matrix.tsv",
            "# license: MIT\nclasses\t1\ndefault\t0\n",
            false,
        )
        .unwrap();
        dictc_core::compile(&entries, &matrix).unwrap()
    });
    Arc::new(ConversionService::from_static_bytes(image).unwrap())
}

struct Edit {
    dispatcher: Dispatcher,
    session: SessionId,
    out: OutputBuf,
}

fn both_presets(input_method: InputMethod, check: impl Fn(&mut Edit)) {
    for keymap_preset in [Preset::MsIme, Preset::Atok] {
        let mut dispatcher = Dispatcher::new_with_configuration(
            dictionary(),
            Arc::new(LearningService::memory()),
            Preferences {
                keymap_preset,
                input_method,
                ..Preferences::default()
            },
        )
        .unwrap();
        let mut out = OutputBuf::new();
        let create = Request::CreateSession {
            process_name: "segment-edit.exe".into(),
        };
        let Reply::Message(Response::SessionCreated { session, .. }) =
            dispatcher.dispatch(&create, &mut out)
        else {
            panic!("expected a new session");
        };
        let scope = Request::SetInputScope {
            session,
            scope: InputScope::Normal,
        };
        assert_eq!(
            dispatcher.dispatch(&scope, &mut out),
            Reply::Message(Response::Ok)
        );
        check(&mut Edit {
            dispatcher,
            session,
            out,
        });
    }
}

impl Edit {
    fn send(&mut self, code: KeyCode, ch: Option<char>, shift: bool) {
        let key = KeyInput {
            code,
            ch,
            modifiers: if shift {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            },
            repeat: false,
            test_only: false,
        };
        let request = Request::SendKey {
            session: self.session,
            key,
        };
        assert_eq!(
            self.dispatcher.dispatch(&request, &mut self.out),
            Reply::Output
        );
        assert!(self.out.consumed, "{key:?}");
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(KeyCode::Char, Some(ch), ch.is_ascii_uppercase());
        }
    }

    fn press(&mut self, code: KeyCode) {
        self.send(code, None, false);
    }

    fn split(&mut self) {
        self.send(KeyCode::Left, None, true);
        assert!(!self.out.beep);
        assert_eq!(self.out.to_output().preedit.unwrap().segments.len(), 2);
    }

    fn confirm(&mut self, expected: &str) {
        assert!(!expected.is_empty());
        assert_eq!(self.out.preedit_text(), expected);
        self.press(KeyCode::Enter);
        assert_eq!(self.out.commit_text(), Some(expected));
    }
}

#[test]
fn digit_after_katakana_transform_cannot_select_an_invisible_row() {
    both_presets(InputMethod::Romaji, |e| {
        e.type_text("kana");
        e.press(KeyCode::Space);
        e.press(KeyCode::Space);
        assert!(e.out.candidate_count() >= 2);
        e.press(KeyCode::F7);
        assert_eq!(e.out.preedit_text(), "カナ");
        assert_eq!(e.out.candidate_count(), 0);
        e.type_text("2");
        assert_eq!(e.out.commit_text(), Some("カナ"));
        e.confirm("2");
    });
}

#[test]
fn refused_resize_and_stationary_navigation_preserve_the_literal_row() {
    both_presets(InputMethod::Romaji, |e| {
        e.type_text("git");
        e.press(KeyCode::Space);
        assert_eq!(e.out.preedit_text(), "git");
        let count = e.out.candidate_count();
        e.send(KeyCode::Right, None, true);
        assert!(e.out.beep);
        assert_eq!(e.out.candidate_count(), count);
        for code in [KeyCode::Left, KeyCode::Right, KeyCode::Home, KeyCode::End] {
            e.press(code);
            assert_eq!(e.out.preedit_text(), "git");
            assert_eq!(e.out.candidate_count(), count);
        }
        e.confirm("git");
    });
}

#[test]
fn editing_resolved_n_and_sokuon_preserves_the_next_kana_keys() {
    for (word, reading, half, full) in [
        ("kanji", "かじ", "kaji", "ｋａｊｉ"),
        ("kannji", "かじ", "kaji", "ｋａｊｉ"),
        ("katta", "かた", "kata", "ｋａｔａ"),
    ] {
        for (code, expected) in [(KeyCode::F9, full), (KeyCode::F10, half)] {
            for forward in [false, true] {
                both_presets(InputMethod::Romaji, |e| {
                    e.type_text(word);
                    if forward {
                        e.press(KeyCode::Home);
                        e.press(KeyCode::Right);
                        e.press(KeyCode::Delete);
                    } else {
                        e.press(KeyCode::Left);
                        e.press(KeyCode::Backspace);
                    }
                    assert_eq!(e.out.preedit_text(), reading);
                    e.press(code);
                    e.confirm(expected);
                });
            }
        }
    }
}

#[test]
fn deleting_the_last_kana_removes_its_lookahead_consonant_too() {
    for (word, reading, expected) in [
        ("kanji", "かん", "kan"),
        ("kannji", "かん", "kann"),
        ("katta", "かっ", "kat"),
    ] {
        for forward in [false, true] {
            both_presets(InputMethod::Romaji, |e| {
                e.type_text(word);
                if forward {
                    e.press(KeyCode::Left);
                    e.press(KeyCode::Delete);
                } else {
                    e.press(KeyCode::Backspace);
                }
                assert_eq!(e.out.preedit_text(), reading);
                e.press(KeyCode::F10);
                e.confirm(expected);
            });
        }
    }
}

#[test]
fn inserting_after_resolved_n_and_sokuon_keeps_the_suffix_intact() {
    for (word, inserted, reading, expected) in [
        ("kanji", "na", "かんなじ", "kannaji"),
        ("kannji", "na", "かんなじ", "kannnaji"),
        ("katta", "ka", "かっかた", "katkata"),
        ("katta", "sa", "かっさた", "katsata"),
    ] {
        both_presets(InputMethod::Romaji, |e| {
            e.type_text(word);
            e.press(KeyCode::Left);
            e.type_text(inserted);
            assert_eq!(e.out.preedit_text(), reading);
            e.press(KeyCode::F10);
            e.confirm(expected);
        });
    }
}

#[test]
fn split_after_syllabic_n_leaves_the_following_consonant_with_ji() {
    for (code, suffix) in [(KeyCode::F9, "ｊｉ"), (KeyCode::F10, "ji")] {
        for word in ["kanji", "kannji"] {
            both_presets(InputMethod::Romaji, |e| {
                e.type_text(word);
                e.press(KeyCode::F6);
                assert_eq!(e.out.preedit_text(), "かんじ");
                e.split();
                e.press(KeyCode::Right);
                let before = e.out.to_output().preedit.unwrap();
                e.press(code);
                e.confirm(&format!("{}{suffix}", before.segments[0].text));
            });
        }
    }
}

#[test]
fn alphanumeric_segments_partition_the_original_keys_including_carry_and_final_n() {
    for (word, left, right) in [
        ("kanji", "kan", "ji"),
        ("kannji", "kann", "ji"),
        ("katta", "kat", "ta"),
        ("kan", "ka", "n"),
    ] {
        both_presets(InputMethod::Romaji, |e| {
            e.type_text(word);
            e.press(KeyCode::F6);
            e.split();
            e.press(KeyCode::F10);
            assert!(!e.out.beep);
            e.press(KeyCode::Right);
            e.press(KeyCode::F10);
            assert!(!e.out.beep);
            let segments = e.out.to_output().preedit.unwrap().segments;
            assert_eq!(segments[0].text, left);
            assert_eq!(segments[1].text, right);
            e.confirm(word);
        });
    }
}

#[test]
fn indivisible_kyo_does_not_lose_the_second_kana() {
    for code in [KeyCode::F9, KeyCode::F10] {
        both_presets(InputMethod::Romaji, |e| {
            e.type_text("kyo");
            e.press(KeyCode::F6);
            e.split();
            let left = e.out.preedit_text().to_owned();
            e.press(code);
            assert!(e.out.beep);
            assert_eq!(e.out.preedit_text(), left);
            e.press(KeyCode::Right);
            let before = e.out.preedit_text().to_owned();
            assert!(!e.out.to_output().preedit.unwrap().segments[1]
                .text
                .is_empty());
            e.press(code);
            assert!(e.out.beep);
            e.confirm(&before);
        });
    }
}

#[test]
fn split_english_lookup_preserves_the_physical_letters_of_each_segment() {
    both_presets(InputMethod::Romaji, |e| {
        e.type_text("Openai");
        e.press(KeyCode::Henkan);
        assert_eq!(e.out.preedit_text(), "OpenAI");
        e.split();
        e.press(KeyCode::F10);
        assert_eq!(e.out.preedit_text(), "openai");
        e.press(KeyCode::Right);
        e.press(KeyCode::F10);
        e.confirm("openai");
    });
}

#[test]
fn direct_kana_without_physical_romaji_survives_alphanumeric_transforms() {
    for code in [KeyCode::F9, KeyCode::F10] {
        both_presets(InputMethod::Kana, |e| {
            e.type_text("かな");
            e.press(code);
            assert!(e.out.beep);
            e.confirm("かな");
        });
    }
}

#[test]
fn reconversion_without_physical_romaji_preserves_the_selected_surface() {
    for code in [KeyCode::F9, KeyCode::F10] {
        both_presets(InputMethod::Romaji, |e| {
            let request = Request::Reconvert {
                session: e.session,
                text: "仮名".into(),
                preview: false,
            };
            assert_eq!(e.dispatcher.dispatch(&request, &mut e.out), Reply::Output);
            assert_eq!(e.out.preedit_text(), "仮名");
            e.press(code);
            assert!(e.out.beep);
            e.confirm("仮名");
        });
    }
}
