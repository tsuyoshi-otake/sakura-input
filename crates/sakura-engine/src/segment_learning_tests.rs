//! #514: resizing a segment rejects repair for later conversions of this
//! reading. Only an applied edit in a learning-enabled field can do that.
use super::*;

const READING: &str = "おはよ";
const REPAIRED: &str = "おはよう";

fn converting(
    learning: &Arc<LearningService>,
    scope: InputScope,
    out: &mut OutputBuf,
) -> (Dispatcher, SessionId) {
    let conversion = prediction_conversion_from_source(
        "segment-learning.tsv",
        concat!(
            "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n",
            "おはよ\tおはよう\t0\t0\t10\t10\tcorrection\t\n",
            "おはよ\tおはよ\t0\t0\t100\t100\t\t\n",
        ),
    );
    let mut dispatcher = Dispatcher::new_with_services(conversion, Arc::clone(learning)).unwrap();
    let session = create_session(&mut dispatcher, out, "segment-learning.exe");
    assert_eq!(
        dispatcher.dispatch(&Request::SetInputScope { session, scope }, out),
        Reply::Message(Response::Ok)
    );
    type_word(&mut dispatcher, session, "ohayo", out);
    send_keys(&mut dispatcher, session, &[named_key(KeyCode::Space)], out);
    assert_eq!(out.to_output().preedit.unwrap().segments.len(), 1);
    (dispatcher, session)
}

fn shrink() -> KeyInput {
    modified_named_key(KeyCode::Left, Modifiers::SHIFT)
}

#[test]
fn segment_probes_cannot_suppress_repairs_or_change_the_live_commit() {
    let learning = Arc::new(LearningService::memory());
    let mut out = OutputBuf::new();
    let (mut dispatcher, session) = converting(&learning, InputScope::Normal, &mut out);
    assert_eq!(out.preedit_text(), REPAIRED);
    let generation = learning.generation();
    for request in [
        Request::ProbeKey {
            session,
            scope: InputScope::Normal,
            fresh_context: false,
            key: shrink(),
        },
        Request::SendKey {
            session,
            key: KeyInput {
                test_only: true,
                ..shrink()
            },
        },
    ] {
        assert_eq!(dispatcher.dispatch(&request, &mut out), Reply::Output);
        assert!(out.consumed);
        assert!(!learning.is_repair_suppressed(READING));
        assert_eq!(learning.generation(), generation);
    }
    send_keys(
        &mut dispatcher,
        session,
        &[named_key(KeyCode::Enter)],
        &mut out,
    );
    assert_eq!(out.commit_text(), Some(REPAIRED));
}

#[test]
fn only_classified_segment_edits_persist_repair_suppression() {
    for (scope, expected) in [
        (InputScope::Unclassified, false),
        (InputScope::Normal, true),
    ] {
        let path = phase_one_learning_path("segment-resize");
        let live = {
            let learning = Arc::new(LearningService::open(&path).unwrap());
            let mut out = OutputBuf::new();
            let (mut dispatcher, session) = converting(&learning, scope, &mut out);
            send_keys(&mut dispatcher, session, &[shrink()], &mut out);
            assert!(!out.beep);
            assert_eq!(out.to_output().preedit.unwrap().segments.len(), 2);
            learning.is_repair_suppressed(READING)
        };
        let reopened = LearningService::open(&path)
            .unwrap()
            .is_repair_suppressed(READING);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!((live, reopened), (expected, expected), "{scope:?}");
    }
}

#[test]
fn another_sessions_resize_only_changes_future_conversions() {
    let learning = Arc::new(LearningService::memory());
    let mut out = OutputBuf::new();
    let (mut first, a) = converting(&learning, InputScope::Normal, &mut out);
    assert_eq!(out.preedit_text(), REPAIRED);
    let (mut second, b) = converting(&learning, InputScope::Normal, &mut out);
    send_keys(&mut second, b, &[shrink()], &mut out);
    assert!(learning.is_repair_suppressed(READING));

    send_keys(&mut first, a, &[named_key(KeyCode::Enter)], &mut out);
    assert_eq!(out.commit_text(), Some(REPAIRED));

    type_word(&mut first, a, "ohayo", &mut out);
    send_keys(&mut first, a, &[named_key(KeyCode::Space)], &mut out);
    assert!(out.candidate_count() > 0);
    assert!(!(0..out.candidate_count()).any(|i| out.candidate(i).unwrap().0 == REPAIRED));
}
