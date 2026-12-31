use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

fn temporary_log(name: &str) -> PathBuf {
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let directory = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("tmp")
        .join(format!(
            "sakura-learning-{}-{name}-{id}",
            std::process::id()
        ));
    fs::create_dir_all(&directory).expect("temporary directory");
    directory.join("log.bin")
}

struct TemporaryLearningLog(PathBuf);

impl TemporaryLearningLog {
    fn new(name: &str) -> Self {
        Self(temporary_log(name))
    }
}

impl Drop for TemporaryLearningLog {
    fn drop(&mut self) {
        let directory = self.0.parent().expect("temporary log parent");
        if let Err(error) = fs::remove_dir_all(directory) {
            if std::thread::panicking() {
                eprintln!("temporary learning cleanup failed: {error}");
            } else {
                panic!("temporary learning cleanup failed: {error}");
            }
        }
    }
}

fn history_contains(service: &LearningService, reading: &str, surface: &str) -> bool {
    let mut found = false;
    service.visit_prediction_history(reading, |candidate_reading, candidate_surface, _, _| {
        found = candidate_reading == reading && candidate_surface == surface;
        !found
    });
    found
}

fn snapshot_contains(path: &Path, reading: &str, surface: &str) -> bool {
    read_snapshot(path)
        .expect("verified snapshot")
        .records
        .iter()
        .any(|record| record.reading == reading && record.surface == surface)
}

fn append_test_frame(path: &Path, payload: &[u8], checksum: u32, payload_bytes: usize) {
    assert!(payload_bytes <= payload.len(), "test frame payload prefix");
    let mut file = open_append(path).expect("open test frame writer");
    file.write_all(
        &u32::try_from(payload.len())
            .expect("bounded test frame")
            .to_le_bytes(),
    )
    .expect("write test frame length");
    file.write_all(&checksum.to_le_bytes())
        .expect("write test frame checksum");
    file.write_all(&payload[..payload_bytes])
        .expect("write test frame payload");
    file.sync_data().expect("sync test frame");
}

#[test]
fn exact_context_wins_and_general_frequency_decays() {
    let mut index = Index::new();
    index.learn(7, 11, "かえる", "帰る", 100, 1);
    index.learn(8, 12, "かえる", "変える", 100, 2);
    index.learn(8, 12, "かえる", "変える", 100, 3);
    let surfaces = [("蛙", 10), ("帰る", 11), ("変える", 12)];

    let context_seven = index.preference("かえる", 7, surfaces, 100, None);
    assert_eq!(context_seven.exact, Some(1));
    assert_eq!(context_seven.general, Some(2));

    let context_eight = index.preference("かえる", 8, surfaces, 100, None);
    assert_eq!(context_eight.exact, Some(2));

    let wrong_right_context = index.preference(
        "かえる",
        7,
        [("蛙", 10), ("帰る", 12), ("変える", 12)],
        100,
        None,
    );
    assert_eq!(wrong_right_context.exact, None);
    assert_eq!(wrong_right_context.general, Some(2));

    index.learn(u16::MAX, u16::MAX, "しるし", "印", 100, 4);
    assert_eq!(
        index
            .preference("しるし", u16::MAX, [("標", 0), ("印", u16::MAX)], 100, None)
            .exact,
        Some(1),
        "the maximum class id must not collide with general learning"
    );
}

#[test]
fn identity_history_does_not_prefer_the_unconverted_reading() {
    let mut index = Index::new();
    index.learn(0, 0, "にほんご", "にほんご", 100, 1);
    index.learn(0, 0, "にほんご", "にほんご", 100, 2);
    index.learn(0, 0, "にほんご", "にほんご", 100, 3);
    let candidates = [("日本語", 0), ("にほんご", 0)];
    let preference = index.preference("にほんご", 0, candidates, 100, None);
    assert_eq!(preference.exact, None);
    assert_eq!(preference.general, None);
}

#[test]
fn ordinary_history_does_not_trigger_reverse_repair_lookup() {
    let service = LearningService::memory();
    service.learn("にほんご", "日本語", 0, 0);
    let hints =
        service.collect_commit_repair_readings("にほんご", sakura_core::InputSupport::default());
    assert!(
        hints.is_empty(),
        "ordinary history unexpectedly produced hints={hints:?}"
    );
}

#[test]
fn known_repair_variant_from_history_is_still_admitted() {
    let service = LearningService::memory();
    service.learn("こんにちは", "今日は", 0, 0);
    let hints = service
        .collect_commit_repair_readings("こんんにちは", sakura_core::InputSupport::default());
    assert!(
        hints.iter().any(|hint| hint.as_str() == "こんにちは"),
        "known repair variant must remain available: {hints:?}"
    );
}

#[test]
fn advanced_short_readings_do_not_gain_commit_history_authority() {
    let support = sakura_core::InputSupport::default();
    for (typed, repaired) in [
        ("う", "い"),
        ("いて", "って"),
        ("い", "お"),
        ("なに", "ない"),
    ] {
        let variants =
            sakura_core::collect_repair_variants(typed, support, sakura_core::MAX_REPAIR_VARIANTS);
        assert!(
            variants.iter().any(|variant| {
                variant.repaired.as_str() == repaired
                    && variant.kind == sakura_core::RepairKind::Advanced
            }),
            "fixture must exercise an actual Advanced variant: {typed} -> {repaired}"
        );
        let service = LearningService::memory();
        assert!(service
            .collect_commit_repair_readings(typed, support)
            .is_empty());
        service.learn(repaired, repaired, 0, 0);
        let hints = service.collect_commit_repair_readings(typed, support);
        assert!(hints.is_empty(),
                "unrelated prior commits must not promote Advanced variants: {typed} -> {repaired}, hints={hints:?}");
    }
}

#[test]
fn first_space_recalls_recent_exact_japanese_spellings_only_within_the_page() {
    let mut index = Index::new();
    let mut rows = [("仮", 9); CANDIDATE_PAGE_SIZE + 1];
    rows[0] = ("期間", 9);
    rows[CANDIDATE_PAGE_SIZE - 1] = ("帰還", 9);
    index.learn(0, 9, "きかん", "帰還", 100, 1);
    let choice = |rows, left, day| {
        index.select("きかん", left, rows, day, None, PreferenceScope::FirstSpace)
    };
    assert_eq!(choice(rows, 0, 100).exact, Some(CANDIDATE_PAGE_SIZE - 1));
    assert_eq!(choice(rows, 1, 100).exact, None);
    assert_eq!(choice(rows, 1, 100).general, None);
    assert_eq!(choice(rows, 0, 130).exact, None);
    assert_eq!(index.preference("きかん", 0, rows, 100, None).exact, None);
    rows[CANDIDATE_PAGE_SIZE - 1].1 = 10;
    assert_eq!(choice(rows, 0, 100).exact, None);
    rows[CANDIDATE_PAGE_SIZE] = ("帰還", 9);
    assert_eq!(choice(rows, 0, 100).exact, None);

    for (reading, spelling) in [
        ("はし", "端"),
        ("かんじ", "字"),
        ("かなに", "カナに"),
        ("aかな", "亜仮名"),
        ("えるに", "L二"),
    ] {
        assert!(!reusable_spelling(reading, spelling));
    }
}

#[test]
fn first_space_kana_override_requires_a_converted_confirmation_with_matching_context() {
    let mut index = Index::new();
    let rows = [("いいですね", 423), ("良いですね", 423)];
    let query = |index: &Index, scope| index.select("いいですね", 0, rows, 100, None, scope).exact;
    index.learn(0, 423, "いいですね", "良いですね", 100, 1);
    index.learn(0, 0, "いいですね", "いいですね", 100, 2);
    index.learn(7, 423, "いいですね", "いいですね", 100, 3);
    assert_eq!(query(&index, PreferenceScope::PromotedKana), Some(1));
    index.learn(0, 423, "いいですね", "いいですね", 100, 4);
    assert_eq!(query(&index, PreferenceScope::PromotedKana), Some(0));
    assert_eq!(query(&index, PreferenceScope::FirstSpace), Some(1));
    assert_eq!(query(&index, PreferenceScope::Ordinary), Some(1));
    index.learn(0, 423, "いいですね", "良いですね", 100, 5);
    assert_eq!(query(&index, PreferenceScope::PromotedKana), Some(1));
}

#[test]
fn learning_strength_rejects_one_off_far_choices_and_decays_stale_context() {
    let mut index = Index::new();
    let candidates = [
        ("top", 9),
        ("near", 9),
        ("third", 9),
        ("fourth", 9),
        ("fifth", 9),
        ("sixth", 9),
        ("far", 9),
    ];

    // A single far-down selection remains recorded, but weak evidence must
    // not displace the converter's base ranking in the next conversion.
    index.learn(7, 9, "reading", "far", 100, 1);
    let one_confirmation = index.preference("reading", 7, candidates, 100, None);
    assert_eq!(one_confirmation.exact, None);
    assert_eq!(one_confirmation.general, None);

    // Two confirmations are medium evidence, still bounded to the first
    // four exact-context candidates.  Three recent confirmations are a
    // deliberate user preference and may select the exact-context choice.
    index.learn(7, 9, "reading", "far", 100, 2);
    assert_eq!(
        index.preference("reading", 7, candidates, 100, None).exact,
        None
    );
    index.learn(7, 9, "reading", "far", 100, 3);
    assert_eq!(
        index.preference("reading", 7, candidates, 100, None).exact,
        Some(6)
    );

    // Context-free history is never allowed to carry this far-down choice
    // into a different grammatical context, even after repetition.
    let different_context = index.preference("reading", 8, candidates, 100, None);
    assert_eq!(different_context.exact, None);
    assert_eq!(different_context.general, None);

    // Three 30-day half-lives reduce three confirmations to zero evidence.
    assert_eq!(
        index.preference("reading", 7, candidates, 190, None).exact,
        None
    );
}

// #305: a later conflicting exact choice overrides frequency and the weak index gate;
// an older general preference must not restore the superseded spelling.
#[test]
fn issue_305_latest_conflicting_exact_choice_overrides_frequency() {
    let mut index = Index::new();
    let candidates = [("変身", 11), ("変心", 12), ("変針", 13), ("返信", 14)];
    for sequence in 1..=15 {
        index.learn(0, 11, "へんしん", "変身", 100, sequence);
    }
    index.learn(0, 14, "へんしん", "返信", 100, 16);

    let preference = index.preference("へんしん", 0, candidates, 100, None);
    assert_eq!(preference.exact, Some(3));
    assert_eq!(
        preference.general, None,
        "old general evidence is neutralized"
    );
    for reordered in [
        [("変心", 12), ("変身", 11), ("変針", 13), ("返信", 14)],
        [("返信", 14), ("変心", 12), ("変身", 11), ("変針", 13)],
    ] {
        let selected = index
            .preference("へんしん", 0, reordered, 100, None)
            .exact
            .map(|position| reordered[position].0);
        assert_eq!(selected, Some("返信"), "candidate order is not recency");
    }

    let mut same_surface = Index::new();
    for sequence in 1..=15 {
        same_surface.learn(0, 11, "へんしん", "変身", 100, sequence);
    }
    same_surface.learn(0, 14, "へんしん", "変身", 100, 16);
    assert_eq!(
        same_surface
            .preference(
                "へんしん",
                0,
                [("変身", 11), ("変心", 12), ("変針", 13), ("変身", 14)],
                100,
                None,
            )
            .exact,
        Some(0),
        "different right IDs for one spelling are not a correction"
    );
}

// #305: later choices in another left context cannot replace this context's choice;
// one subsequent correction in this context can.
#[test]
fn issue_305_other_context_choices_do_not_replace_exact_preference() {
    let mut index = Index::new();
    let candidates = [("変身", 11), ("変心", 12), ("変針", 13), ("返信", 14)];
    for sequence in 1..=4 {
        index.learn(0, 14, "へんしん", "返信", 100, sequence);
    }
    for sequence in 5..=19 {
        index.learn(0, 11, "へんしん", "変身", 100, sequence);
    }
    for sequence in 20..=27 {
        index.learn(1841, 14, "へんしん", "返信", 100, sequence);
    }
    assert_eq!(
        index.preference("へんしん", 0, candidates, 100, None).exact,
        Some(0)
    );
    assert_eq!(
        index
            .preference("へんしん", 1841, candidates, 100, None)
            .exact,
        Some(3)
    );

    index.learn(0, 14, "へんしん", "返信", 100, 28);
    assert_eq!(
        index.preference("へんしん", 0, candidates, 100, None).exact,
        Some(3)
    );
    assert_eq!(
        index
            .preference("へんしん", 1841, candidates, 100, None)
            .exact,
        Some(3),
        "correcting context 0 must not rewrite context 1841"
    );
}

// #305: the conflict exception does not relax lone-choice/general bounds or use
// expired, identity, or absent spellings as evidence of a competing choice.
#[test]
fn issue_305_correction_exception_keeps_unrelated_learning_bounds() {
    let candidates = [
        ("top", 9),
        ("near", 9),
        ("third", 9),
        ("fourth", 9),
        ("fifth", 9),
        ("sixth", 9),
        ("far", 9),
    ];
    for (frequency, exact_limit, general_limit) in [(1, 1, 0), (2, 3, 2), (3, 6, 5)] {
        for (position, &(surface, right_id)) in candidates.iter().enumerate() {
            let mut index = Index::new();
            for sequence in 1..=frequency {
                index.learn(7, right_id, "reading", surface, 100, sequence);
            }
            let same_context = index.preference("reading", 7, candidates, 100, None);
            assert_eq!(
                same_context.exact,
                (position <= exact_limit).then_some(position)
            );
            assert_eq!(
                same_context.general,
                (position <= general_limit).then_some(position)
            );
            let other_context = index.preference("reading", 8, candidates, 100, None);
            assert_eq!(other_context.exact, None);
            assert_eq!(other_context.general, same_context.general);
        }
    }

    let mut expired = Index::new();
    for sequence in 1..=15 {
        expired.learn(7, 9, "reading", "top", 1, sequence);
    }
    expired.learn(7, 9, "reading", "far", 200, 16);
    assert_eq!(
        expired
            .preference("reading", 7, candidates, 200, None)
            .exact,
        None
    );

    let mut expired_correction = Index::new();
    for sequence in 1..=15 {
        expired_correction.learn(7, 9, "reading", "top", 100, sequence);
    }
    expired_correction.learn(7, 9, "reading", "far", 100, 16);
    assert_eq!(
        expired_correction
            .preference("reading", 7, candidates, 190, None)
            .exact,
        Some(0)
    );

    let mut identity = Index::new();
    identity.learn(7, 9, "reading", "reading", 100, 1);
    identity.learn(7, 9, "reading", "far", 100, 2);
    let identity_candidates = [
        ("reading", 9),
        ("near", 9),
        ("third", 9),
        ("fourth", 9),
        ("fifth", 9),
        ("sixth", 9),
        ("far", 9),
    ];
    assert_eq!(
        identity
            .preference("reading", 7, identity_candidates, 100, None)
            .exact,
        None
    );

    let mut absent = Index::new();
    for sequence in 1..=15 {
        absent.learn(7, 9, "reading", "top", 100, sequence);
    }
    absent.learn(7, 9, "reading", "far", 100, 16);
    assert_eq!(
        absent
            .preference("reading", 7, [("top", 9), ("near", 9)], 100, None)
            .exact,
        Some(0),
        "an absent correction cannot fabricate a candidate index"
    );
}

// #305: recency is a reversible preference, not a permanent blacklist;
// choosing the older spelling again makes that spelling current.
#[test]
fn issue_305_newest_conflicting_spelling_can_change_again() {
    let mut index = Index::new();
    let candidates = [("仮名", 4), ("加奈", 5)];
    for sequence in 1..=15 {
        index.learn(3, 4, "かな", "仮名", 100, sequence);
    }
    index.learn(3, 5, "かな", "加奈", 100, 16);
    let corrected = index.preference("かな", 3, candidates, 100, None).exact;
    index.learn(3, 4, "かな", "仮名", 100, 17);
    let changed_back = index.preference("かな", 3, candidates, 100, None).exact;
    assert_eq!((corrected, changed_back), (Some(1), Some(0)));
}

// #305: existing format-3 record order must reproduce the corrected preference
// through reopen/compaction, while forget and clear retain their public effects.
#[test]
fn issue_305_format_three_replay_and_compaction_preserve_correction_order() {
    let temporary = TemporaryLearningLog::new("issue-305-replay");
    let path = &temporary.0;
    let candidates = [("仮名", 4), ("別名", 6), ("仮字", 7), ("加奈", 5)];
    let mut observed = Vec::new();
    let service = LearningService::open(path).expect("open isolated learning");
    for _ in 0..15 {
        service.learn("かな", "仮名", 3, 4);
    }
    service.learn("かな", "加奈", 3, 5);
    service.maintain().expect("flush initial learning");
    observed.push(service.preference("かな", 3, candidates).exact);
    let original = read_snapshot(path).expect("format-3 snapshot");
    assert_eq!(original.format_version, 3);
    assert_eq!(original.records.len(), 16);
    assert!(original.records[..15].iter().all(|record| {
        record.reading == "かな"
            && record.surface == "仮名"
            && record.left_context == 3
            && record.right_context == 4
    }));
    let correction = original.records.last().expect("correction record");
    assert_eq!(
        (correction.reading.as_str(), correction.surface.as_str()),
        ("かな", "加奈")
    );
    assert_eq!((correction.left_context, correction.right_context), (3, 5));
    assert!(original
        .records
        .windows(2)
        .all(|pair| pair[0].sequence < pair[1].sequence));
    drop(service);

    let reopened = LearningService::open(path).expect("reopen isolated learning");
    observed.push(reopened.preference("かな", 3, candidates).exact);
    {
        let mut state = reopened
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compact_state(&mut state, 1_024, 10).expect("compact isolated learning");
        assert!(state.log.test_records() <= 10);
        assert!(state.log.test_bytes() <= 1_024 + HEADER_LEN as u64);
    }
    observed.push(reopened.preference("かな", 3, candidates).exact);
    drop(reopened);

    let compacted = LearningService::open(path).expect("reopen compacted learning");
    observed.push(compacted.preference("かな", 3, candidates).exact);
    let retained = read_snapshot(path).expect("compacted format-3 snapshot");
    assert_eq!(retained.format_version, 3);
    assert_eq!(retained.records.len(), 10);
    for (before, after) in original.records[6..].iter().zip(&retained.records) {
        assert_eq!(
            (
                &before.reading,
                &before.surface,
                before.left_context,
                before.right_context,
                before.day
            ),
            (
                &after.reading,
                &after.surface,
                after.left_context,
                after.right_context,
                after.day
            )
        );
    }
    assert_eq!(
        compacted
            .forget_prediction_exact("かな", "加奈")
            .expect("forget correction"),
        ForgetPredictionOutcome::Removed
    );
    assert_eq!(compacted.preference("かな", 3, candidates).exact, Some(0));
    compacted.clear().expect("clear isolated learning");
    assert_eq!(
        compacted.preference("かな", 3, candidates),
        LearningPreference {
            exact: None,
            general: None
        }
    );
    assert!(read_snapshot(path)
        .expect("cleared snapshot")
        .records
        .is_empty());
    drop(compacted);
    assert_eq!(
        observed,
        vec![Some(3); 4],
        "live, reopened, compacted, reopened again"
    );
}

#[test]
fn packed_index_and_public_entry_cap_stay_inside_the_memory_budget() {
    assert_eq!(MAX_LEARNING_ENTRIES, 98_304);
    assert!(
        core::mem::size_of::<Slot>() * SLOT_COUNT <= 8 * 1024 * 1024,
        "packed learning index exceeds its 8 MiB budget"
    );
}

#[test]
fn prediction_history_is_frequency_ranked_and_replayed_after_restart() {
    let path = temporary_log("prediction-history");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("かながわ", "神奈川", 1, 11);
        service.learn("かなざわ", "金沢", 2, 12);
        service.learn("かなざわ", "金沢", 2, 13);
    }

    let reopened = LearningService::open(&path).expect("reopen");
    let mut matches = Vec::new();
    reopened.visit_prediction_history("かな", |reading, surface, right_context, score| {
        matches.push((reading.to_owned(), surface.to_owned(), right_context, score));
        true
    });

    assert_eq!(matches.len(), 2);
    assert_eq!(&matches[0].0, "かなざわ");
    assert_eq!(&matches[0].1, "金沢");
    assert_eq!(matches[0].2, 13);
    assert_eq!(&matches[1].0, "かながわ");
    assert_eq!(&matches[1].1, "神奈川");
    assert_eq!(matches[1].2, 11);
    assert!(matches[0].3 < matches[1].3);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn prediction_history_retains_128_entries_and_evicts_the_oldest() {
    let mut history = PredictionHistory::new();
    for sequence in 1..=MAX_PREDICTION_HISTORY_ENTRIES as u64 {
        history.learn(
            &format!("reading-{sequence:03}"),
            &format!("surface-{sequence:03}"),
            0,
            0,
            sequence,
        );
    }

    assert_eq!(history.entries.len(), MAX_PREDICTION_HISTORY_ENTRIES);
    assert!(
        history.entries.iter().all(|entry| entry.occupied),
        "the fixed window is full"
    );

    history.learn(
        "reading-overflow",
        "surface-overflow",
        0,
        0,
        MAX_PREDICTION_HISTORY_ENTRIES as u64 + 1,
    );

    assert_eq!(
        history.entries.len(),
        MAX_PREDICTION_HISTORY_ENTRIES,
        "retention remains bounded independently of prediction display limits"
    );
    assert!(!history.entries.iter().any(|entry| {
        entry.occupied
            && entry.reading.as_str() == "reading-001"
            && entry.surface.as_str() == "surface-001"
    }));
    assert!(history.entries.iter().any(|entry| {
        entry.occupied
            && entry.reading.as_str() == "reading-overflow"
            && entry.surface.as_str() == "surface-overflow"
    }));
}

#[test]
fn torn_tail_is_truncated_and_verified_records_survive_restart() {
    let path = temporary_log("torn");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("かな", "加奈", 3, 4);
    }
    let good_len = fs::metadata(&path).expect("metadata").len();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append")
        .write_all(&[9, 0, 0])
        .expect("torn tail");

    let recovered = LearningService::open(&path).expect("recover");
    assert_eq!(recovered.recovered_tail_bytes(), 3);
    assert_eq!(fs::metadata(&path).expect("metadata").len(), good_len);
    let preference = recovered.preference("かな", 3, [("仮名", 4), ("加奈", 4)]);
    assert_eq!(preference.exact, Some(1));
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

/// The read that runs at every engine start used to be unbounded, so a
/// log grown past its ceiling by corruption or tampering was loaded
/// whole into memory. The excess is discarded now — and counted, since
/// a recovery total that omits it would describe an oversized log as
/// clean.
#[test]
fn an_oversized_log_is_read_within_its_bound_and_the_excess_is_counted() {
    let path = temporary_log("oversized");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("かな", "加奈", 3, 4);
    }
    let good_len = fs::metadata(&path).expect("metadata").len();
    let excess = MAX_LEARNING_LOG_BYTES + 4_096 - good_len;
    OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append")
        .write_all(&vec![0xAA; excess as usize])
        .expect("oversized tail");

    let recovered = LearningService::open(&path).expect("recover");
    assert_eq!(
        fs::metadata(&path).expect("metadata").len(),
        good_len,
        "the log kept bytes past its ceiling"
    );
    assert_eq!(
        recovered.recovered_tail_bytes(),
        excess,
        "the discarded excess was left out of the recovery total"
    );
    let preference = recovered.preference("かな", 3, [("仮名", 4), ("加奈", 4)]);
    assert_eq!(
        preference.exact,
        Some(1),
        "recovery lost a record that was inside the bound"
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

/// Compaction and exact prediction deletion rewrite the file from what
/// they read, so for them an oversized log is a refusal, not a
/// recovery: writing back a truncated prefix would destroy records
/// nobody was told about.
#[test]
fn a_rewrite_refuses_a_log_past_its_ceiling() {
    let path = temporary_log("rewrite-bound");
    fs::write(&path, vec![0u8; (MAX_LEARNING_LOG_BYTES + 1) as usize]).expect("oversized log");
    let error = read_within_bound(&path).expect_err("an oversized log was accepted");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

/// The snapshot reader used to size the file with `metadata` and then
/// read it with no bound at all, which is the race the bounded read
/// exists to answer: a log that grows between the two calls was read
/// whole. It goes through the same bound now.
#[test]
fn a_snapshot_refuses_a_log_past_its_ceiling() {
    let path = temporary_log("snapshot-bound");
    fs::write(&path, vec![0u8; (MAX_LEARNING_LOG_BYTES + 1) as usize]).expect("oversized log");
    let error = read_snapshot(&path).expect_err("an oversized log was accepted");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

/// The upgrade adds context fields to every record, so an old log near
/// the ceiling lands over it once upgraded. Publishing it whole left a
/// file the startup compaction then refused to read, which failed `open`
/// and cost the whole session its durable learning — a session's worth of
/// learning lost to a repair that was supposed to be invisible.
#[test]
fn an_upgrade_that_would_land_over_the_ceiling_is_published_within_it() {
    let path = temporary_log("upgrade-over-cap");
    let reading = "かな";
    let surface = "加奈";
    let mut payload = Vec::new();
    payload.push(RECORD_COMMIT);
    payload.extend_from_slice(&unix_day().to_le_bytes());
    payload.extend_from_slice(&3u16.to_le_bytes());
    payload.extend_from_slice(&(reading.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(surface.len() as u16).to_le_bytes());
    payload.extend_from_slice(reading.as_bytes());
    payload.extend_from_slice(surface.as_bytes());
    let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&crc32(&payload).to_le_bytes());
    frame.extend_from_slice(&payload);

    // Over the ceiling to begin with, so the capped read keeps a whole
    // ceiling's worth of records and the upgrade — four bytes of context
    // per record — is guaranteed to grow that past the ceiling again.
    let mut old = header(FORMAT_VERSION_2).to_vec();
    while (old.len() as u64) < MAX_LEARNING_LOG_BYTES + 4_096 {
        old.extend_from_slice(&frame);
    }
    fs::write(&path, &old).expect("old log");

    let upgraded = LearningService::open(&path).expect("an upgraded log must still open");

    assert!(
        fs::metadata(&path).expect("metadata").len() <= MAX_LEARNING_LOG_BYTES,
        "the upgrade published a log no rewrite could read again"
    );
    assert_eq!(
        read_header(&fs::read(&path).expect("read")).unwrap(),
        LEARNING_FORMAT_VERSION
    );
    assert_eq!(
        upgraded
            .preference(reading, 3, [("仮名", 0), (surface, 0)])
            .exact,
        Some(1),
        "the records that fit were lost with the ones that did not"
    );
    assert!(
        upgraded.recovered_tail_bytes() > 0,
        "an open that discarded a tail reported none"
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn previous_format_upgrades_with_unknown_context_defaulted() {
    let path = temporary_log("upgrade");
    let reading = "かな";
    let surface = "加奈";
    let mut payload = Vec::new();
    payload.extend_from_slice(&unix_day().to_le_bytes());
    payload.extend_from_slice(&(reading.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(surface.len() as u16).to_le_bytes());
    payload.extend_from_slice(reading.as_bytes());
    payload.extend_from_slice(surface.as_bytes());
    let mut old = header(FORMAT_VERSION_1).to_vec();
    old.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    old.extend_from_slice(&crc32(&payload).to_le_bytes());
    old.extend_from_slice(&payload);
    fs::write(&path, &old).expect("old log");

    let upgraded = LearningService::open(&path).expect("upgrade");
    assert_eq!(
        read_header(&fs::read(&path).expect("read")).unwrap(),
        LEARNING_FORMAT_VERSION
    );
    assert_eq!(
        upgraded
            .preference(reading, 0, [("仮名", 0), (surface, 0)])
            .exact,
        Some(1)
    );
    assert!(path.with_extension("v1.bak").exists());
    assert_eq!(
        fs::read(path.with_extension("v1.bak")).expect("backup"),
        old
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn second_previous_format_preserves_left_context_and_existing_backup() {
    let path = temporary_log("upgrade-v2");
    let reading = "いった";
    let surface = "行った";
    let mut payload = Vec::new();
    payload.push(RECORD_COMMIT);
    payload.extend_from_slice(&unix_day().to_le_bytes());
    payload.extend_from_slice(&7u16.to_le_bytes());
    payload.extend_from_slice(&(reading.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(surface.len() as u16).to_le_bytes());
    payload.extend_from_slice(reading.as_bytes());
    payload.extend_from_slice(surface.as_bytes());
    let mut old = header(FORMAT_VERSION_2).to_vec();
    old.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    old.extend_from_slice(&crc32(&payload).to_le_bytes());
    old.extend_from_slice(&payload);
    fs::write(&path, &old).expect("old log");
    fs::write(path.with_extension("v2.bak"), b"retain me").expect("prior backup");

    let upgraded = LearningService::open(&path).expect("upgrade");

    assert_eq!(
        upgraded
            .preference(reading, 7, [("言った", 0), (surface, 0)])
            .exact,
        Some(1)
    );
    assert_eq!(
        fs::read(path.with_extension("v2.bak")).expect("prior backup"),
        b"retain me"
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn compaction_keeps_a_bounded_recent_source_of_truth_across_restart() {
    let temporary = TemporaryLearningLog::new("compact");
    let path = &temporary.0;
    let service = LearningService::open(path).expect("open");
    for sequence in 0..100 {
        let surface = if sequence == 99 { "加奈" } else { "仮名" };
        service.learn("かな", surface, 3, 4);
    }
    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compact_state(&mut state, 1_024, 10).expect("compaction");
        assert!(state.log.test_records() <= 10);
        assert!(state.log.test_bytes() <= 1_024 + HEADER_LEN as u64);
    }
    drop(service);

    let reopened = LearningService::open(path).expect("restart");
    // #305 intentionally changes the ranking spec: the latest conflicting
    // exact spelling (加奈) wins even against nine retained 仮名 records.
    assert_eq!(
        reopened
            .preference("かな", 3, [("仮名", 4), ("加奈", 4)])
            .exact,
        Some(1)
    );
}

#[test]
fn hard_log_ceiling_skips_a_write_without_extending_the_file() {
    let path = temporary_log("ceiling");
    let service = LearningService::open(&path).expect("open");
    let before = fs::metadata(&path).expect("metadata").len();
    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.log.test_set_bytes(MAX_LEARNING_LOG_BYTES);
    }

    service.learn("かな", "加奈", 3, 4);

    assert_eq!(service.skipped_writes(), 1);
    assert_eq!(fs::metadata(&path).expect("metadata").len(), before);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn maintenance_thread_flushes_and_reaches_an_explicit_join() {
    let path = temporary_log("maintenance");
    let service = Arc::new(LearningService::open(&path).expect("open"));
    service.learn("かな", "加奈", 3, 4);
    let maintenance =
        LearningMaintenance::start_with_interval(Arc::clone(&service), Duration::from_millis(10))
            .expect("maintenance");
    for _ in 0..200 {
        let dirty = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .log
            .test_dirty_records();
        if dirty == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .log
            .test_dirty_records(),
        0
    );
    maintenance.stop().expect("maintenance thread joined");
    assert_eq!(service.maintenance_failures(), 0);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn settings_snapshot_exports_verified_records_and_reports_a_torn_tail() {
    let path = temporary_log("settings-snapshot");
    let service = LearningService::open(&path).expect("open");
    service.learn("さくら", "Sakura\tInput", 7, 9);
    service.maintain().expect("flush");
    drop(service);
    OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("append tail")
        .write_all(b"torn")
        .expect("torn tail");

    let snapshot = read_snapshot(&path).expect("snapshot");

    assert_eq!(snapshot.format_version, LEARNING_FORMAT_VERSION);
    assert_eq!(snapshot.records.len(), 1);
    assert_eq!(snapshot.records[0].reading, "さくら");
    assert_eq!(snapshot.records[0].surface, "Sakura\tInput");
    assert_eq!(snapshot.ignored_tail_bytes, 4);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn clear_replaces_live_and_durable_learning_as_one_terminal_operation() {
    let path = temporary_log("settings-clear");
    let service = LearningService::open(&path).expect("open");
    service.learn("かな", "仮名", 3, 4);

    assert_eq!(service.clear().expect("clear"), 1);
    assert!(read_snapshot(&path)
        .expect("empty snapshot")
        .records
        .is_empty());
    assert_eq!(
        service.preference("かな", 3, [("加奈", 4), ("仮名", 4)]),
        LearningPreference {
            exact: None,
            general: None,
        }
    );

    service.learn("かな", "加奈", 3, 4);
    drop(service);
    let reopened = LearningService::open(&path).expect("reopen");
    assert_eq!(
        reopened
            .preference("かな", 3, [("仮名", 4), ("加奈", 4)])
            .exact,
        Some(1)
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn generation_advances_after_learning_and_after_successful_clear() {
    let service = LearningService::memory();
    let initial = service.generation();
    service.learn("かな", "仮名", 3, 4);
    let learned = service.generation();
    assert_ne!(learned, initial);
    service.clear().expect("clear");
    assert_ne!(service.generation(), learned);
}

#[test]
fn exact_prediction_forget_rewrites_history_and_allows_future_relearning() {
    let path = temporary_log("forget-prediction");
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.learn("reading", "surface", 5, 6);
    service.learn("reading", "other", 7, 8);
    let before_generation = service.generation();

    assert_eq!(
        service
            .forget_prediction_exact("reading", "surface")
            .expect("durable forget"),
        ForgetPredictionOutcome::Removed
    );
    assert_eq!(service.generation(), before_generation + 1);
    let snapshot = read_snapshot(&path).expect("snapshot after forget");
    assert!(snapshot
        .records
        .iter()
        .all(|record| !(record.reading == "reading" && record.surface == "surface")));
    assert!(snapshot
        .records
        .iter()
        .any(|record| record.reading == "reading" && record.surface == "other"));
    let mut remembered = Vec::new();
    service.visit_prediction_history("reading", |reading, surface, _, _| {
        remembered.push((reading.to_owned(), surface.to_owned()));
        true
    });
    assert_eq!(remembered, vec![("reading".to_owned(), "other".to_owned())]);
    drop(service);

    let reopened = LearningService::open(&path).expect("reopen after forget");
    let mut after_restart = Vec::new();
    reopened.visit_prediction_history("reading", |reading, surface, _, _| {
        after_restart.push((reading.to_owned(), surface.to_owned()));
        true
    });
    assert_eq!(
        after_restart,
        vec![("reading".to_owned(), "other".to_owned())]
    );

    reopened.learn("reading", "surface", 9, 10);
    reopened.maintain().expect("flush relearn");
    drop(reopened);
    let relearned = LearningService::open(&path).expect("reopen after relearn");
    assert!(read_snapshot(&path)
        .expect("snapshot after relearn")
        .records
        .iter()
        .any(|record| record.reading == "reading" && record.surface == "surface"));
    drop(relearned);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_second_publish_failure_restores_old_state_and_append_owner() {
    let path = temporary_log("forget-second-publish-failure");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.learn("reading", "other", 5, 6);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::PublishMovesOldToRecovery]);
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("second publish failure");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    assert_eq!(fs::read(&path).expect("restored canonical"), before_bytes);
    assert!(!temporary.exists(), "failed replacement temp is removed");
    assert!(
        !recovery.exists(),
        "old log was restored instead of stranded"
    );
    assert_eq!(service.generation(), before_generation);
    assert!(history_contains(&service, "reading", "surface"));
    assert!(history_contains(&service, "reading", "other"));

    service.learn("continued", "append-owner", 7, 8);
    service.maintain().expect("flush old append owner");
    drop(service);

    let reopened = LearningService::open(&path).expect("restart from old authority");
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "continued", "append-owner"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_replacement_owner_failure_never_publishes_filtered_bytes() {
    let path = temporary_log("forget-replacement-owner-failure");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::ReplacementOwnerOpen]);
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("replacement owner preparation failure");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    assert_eq!(fs::read(&path).expect("old canonical"), before_bytes);
    assert!(!temporary.exists(), "unpublished replacement is cleaned");
    assert!(
        !recovery.exists(),
        "no recovery is needed before publication"
    );
    assert_eq!(service.generation(), before_generation);
    assert!(history_contains(&service, "reading", "surface"));

    service.learn("continued", "append-owner", 5, 6);
    service.maintain().expect("flush original append owner");
    drop(service);
    let reopened = LearningService::open(&path).expect("restart");
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "continued", "append-owner"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_publish_cleanup_failure_keeps_old_canonical_authoritative() {
    let path = temporary_log("forget-publish-cleanup-failure");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[
            ForgetFaultPoint::Publish,
            ForgetFaultPoint::TemporaryCleanup,
        ]);
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("publish and temporary cleanup failure");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("follow-up failed"));
    }

    assert_eq!(fs::read(&path).expect("old canonical"), before_bytes);
    assert!(temporary.exists(), "failed cleanup remains explicit state");
    assert!(!recovery.exists());
    assert_eq!(service.generation(), before_generation);
    assert_eq!(service.maintenance_failures(), 1);
    assert!(history_contains(&service, "reading", "surface"));

    service.learn("continued", "append-owner", 5, 6);
    drop(service);
    let reopened = LearningService::open(&path).expect("restart keeps canonical authority");
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "continued", "append-owner"));
    reopened.maintain().expect("retry temporary cleanup");
    assert!(!temporary.exists());
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_observation_failure_before_first_rename_keeps_old_authority() {
    let path = temporary_log("forget-observe-before-first-rename");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.learn("reading", "other", 5, 6);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[
            ForgetFaultPoint::Publish,
            ForgetFaultPoint::PublishObservation,
        ]);
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("publication and observation fail before the first rename");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("PublishObservation"));
    }

    assert_eq!(fs::read(&path).expect("old canonical"), before_bytes);
    assert!(!temporary.exists(), "unpublished replacement is cleaned");
    assert!(!recovery.exists(), "the first rename never ran");
    assert_eq!(service.generation(), before_generation);
    assert_eq!(service.maintenance_failures(), 1);
    assert!(history_contains(&service, "reading", "surface"));
    assert!(history_contains(&service, "reading", "other"));

    service.learn("continued", "append-owner", 7, 8);
    service.maintain().expect("flush original append owner");
    drop(service);

    let reopened = LearningService::open(&path).expect("restart from old authority");
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "reading", "other"));
    assert!(history_contains(&reopened, "continued", "append-owner"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_commits_when_old_backup_cleanup_is_deferred() {
    let path = temporary_log("forget-backup-cleanup-failure");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.learn("reading", "other", 5, 6);
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::BackupCleanup]);
        assert_eq!(
            service
                .forget_prediction_exact("reading", "surface")
                .expect("durable filtered replacement is committed"),
            ForgetPredictionOutcome::Removed
        );
    }

    assert_eq!(service.generation(), before_generation + 1);
    assert!(!history_contains(&service, "reading", "surface"));
    assert!(history_contains(&service, "reading", "other"));
    assert!(!snapshot_contains(&path, "reading", "surface"));
    assert!(snapshot_contains(&path, "reading", "other"));
    assert!(
        !temporary.exists(),
        "successful rename consumes replacement temp"
    );
    assert!(
        recovery.exists(),
        "unremoved old bytes remain an explicit artifact"
    );
    assert_eq!(service.maintenance_failures(), 1);

    service.learn("newer", "canonical", 7, 8);
    drop(service);

    // A stale old backup is cleanup-only once canonical exists. It must
    // not roll back a newer canonical log on restart.
    let reopened = LearningService::open(&path).expect("restart prefers canonical");
    assert!(!history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "reading", "other"));
    assert!(history_contains(&reopened, "newer", "canonical"));
    reopened.maintain().expect("retry deferred backup cleanup");
    assert!(!recovery.exists(), "deferred backup cleanup completed");
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_returns_removed_when_publish_reports_after_filtered_commit() {
    let path = temporary_log("forget-publish-after-commit-error");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.learn("reading", "other", 5, 6);
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::PublishCommitsThenErrors]);
        assert_eq!(
            service
                .forget_prediction_exact("reading", "surface")
                .expect("physical filtered canonical is a committed delete"),
            ForgetPredictionOutcome::Removed
        );
    }

    assert_eq!(service.generation(), before_generation + 1);
    assert!(!history_contains(&service, "reading", "surface"));
    assert!(history_contains(&service, "reading", "other"));
    assert!(!snapshot_contains(&path, "reading", "surface"));
    assert!(!temporary.exists());
    assert!(!recovery.exists());
    assert_eq!(service.maintenance_failures(), 1);

    service.learn("reading", "surface", 7, 8);
    service.maintain().expect("flush relearning");
    drop(service);
    let reopened = LearningService::open(&path).expect("restart after relearning");
    assert!(history_contains(&reopened, "reading", "surface"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_recovery_repairs_a_torn_tail_after_failed_restore() {
    let path = temporary_log("forget-recovery-torn-tail");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetPredictionDeepRecoveryFault::install();
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("old canonical reaches recovery and immediate restore fails");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    assert!(!path.exists(), "failed restore leaves canonical absent");
    assert_eq!(fs::read(&recovery).expect("old recovery"), before_bytes);
    assert!(
        temporary.exists(),
        "unpublished filtered replacement is retained"
    );
    assert_eq!(service.generation(), before_generation);
    assert!(history_contains(&service, "reading", "surface"));

    // The live service still owns the old inode after the first rename.
    // Its valid append must survive startup recovery along with the old
    // target history that failed to delete.
    service.learn("continued", "backup-owner", 5, 6);
    {
        let state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .log
            .test_sync_append_owner()
            .expect("sync preserved old append owner");
    }
    let verified_recovery_len = fs::metadata(&recovery)
        .expect("verified recovery metadata")
        .len();

    // Simulate a crash after the next frame's envelope and all but one
    // payload byte reached the recovery inode.
    let torn_payload = encode_record("discarded", "torn", 7, 8, 9).expect("torn payload");
    append_test_frame(
        &recovery,
        &torn_payload,
        crc32(&torn_payload),
        torn_payload.len() - 1,
    );
    assert!(
        fs::metadata(&recovery)
            .expect("torn recovery metadata")
            .len()
            > verified_recovery_len,
        "test injected a durable incomplete final frame"
    );
    drop(service);

    let reopened = LearningService::open(&path).expect("restart repairs and restores recovery");
    assert_eq!(
        fs::metadata(&path)
            .expect("repaired canonical metadata")
            .len(),
        verified_recovery_len,
        "startup retained exactly the verified recovery prefix"
    );
    assert!(
        !recovery.exists(),
        "recovery inode was restored to canonical"
    );
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "continued", "backup-owner"));
    assert!(snapshot_contains(&path, "reading", "surface"));
    assert!(snapshot_contains(&path, "continued", "backup-owner"));
    assert!(!snapshot_contains(&path, "discarded", "torn"));

    reopened
        .maintain()
        .expect("settle stale filtered temporary after recovery");
    assert!(!temporary.exists(), "stale filtered temporary was settled");

    reopened.learn("after", "restart", 9, 10);
    assert_eq!(
        reopened.maintain().expect("flush post-recovery learning"),
        MaintenanceOutcome::Flushed
    );
    drop(reopened);

    let restarted = LearningService::open(&path).expect("restart after recovery learning");
    assert!(history_contains(&restarted, "reading", "surface"));
    assert!(history_contains(&restarted, "continued", "backup-owner"));
    assert!(history_contains(&restarted, "after", "restart"));
    drop(restarted);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_recovery_rejects_complete_semantic_corruption() {
    let path = temporary_log("forget-recovery-semantic-corruption");
    let recovery = forget_recovery_path(&path);
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("reading", "surface", 3, 4);
        service.maintain().expect("flush canonical");
    }
    fs::rename(&path, &recovery).expect("move old authority to recovery");
    let malformed_payload = [0xff];
    append_test_frame(
        &recovery,
        &malformed_payload,
        crc32(&malformed_payload),
        malformed_payload.len(),
    );
    let before = fs::read(&recovery).expect("complete malformed recovery");

    let error = LearningService::open(&path)
        .expect_err("a complete semantic error must not be repaired as a torn tail");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("invalid complete record"));
    assert!(
        !path.exists(),
        "canonical was not published from corrupt recovery"
    );
    assert_eq!(
        fs::read(&recovery).expect("recovery remains intact"),
        before
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_recovery_rejects_complete_checksum_corruption() {
    let path = temporary_log("forget-recovery-checksum-corruption");
    let recovery = forget_recovery_path(&path);
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("reading", "surface", 3, 4);
        service.maintain().expect("flush canonical");
    }
    fs::rename(&path, &recovery).expect("move old authority to recovery");
    let payload = encode_record("complete", "checksum", 5, 6, 7).expect("complete payload");
    append_test_frame(&recovery, &payload, crc32(&payload) ^ 1, payload.len());
    let before = fs::read(&recovery).expect("complete checksum-corrupt recovery");

    let error = LearningService::open(&path)
        .expect_err("a complete checksum error must not be repaired as a torn tail");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error
        .to_string()
        .contains("invalid complete record checksum"));
    assert!(
        !path.exists(),
        "canonical was not published from corrupt recovery"
    );
    assert_eq!(
        fs::read(&recovery).expect("recovery remains intact"),
        before
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_recovery_rejects_invalid_header_or_version() {
    for (name, recovery_bytes) in [
        ("invalid-header", b"not a learning log".to_vec()),
        (
            "unsupported-version",
            header(LEARNING_FORMAT_VERSION + 1).to_vec(),
        ),
    ] {
        let path = temporary_log(name);
        let recovery = forget_recovery_path(&path);
        fs::write(&recovery, &recovery_bytes).expect("write invalid recovery");

        let error = LearningService::open(&path)
            .expect_err("invalid recovery header or version must fail closed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            !path.exists(),
            "canonical was not created after recovery failure"
        );
        assert_eq!(
            fs::read(&recovery).expect("recovery remains intact"),
            recovery_bytes
        );
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }
}

#[test]
fn exact_prediction_forget_restore_failure_keeps_a_restart_recovery_log_and_append_owner() {
    let path = temporary_log("forget-restore-failure");
    let temporary = forget_temporary_path(&path);
    let recovery = forget_recovery_path(&path);
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    let before_bytes = fs::read(&path).expect("old canonical");
    let before_generation = service.generation();

    {
        let _fault = ForgetFaultScope::new(&[
            ForgetFaultPoint::PublishMovesOldToRecovery,
            ForgetFaultPoint::RecoveryRestore,
        ]);
        let error = service
            .forget_prediction_exact("reading", "surface")
            .expect_err("restore failure is surfaced");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    assert!(
        !path.exists(),
        "canonical is never recreated during failed recovery"
    );
    assert_eq!(fs::read(&recovery).expect("recovery bytes"), before_bytes);
    assert!(
        temporary.exists(),
        "filtered temp is retained only for tracked cleanup"
    );
    assert_eq!(service.generation(), before_generation);
    assert!(history_contains(&service, "reading", "surface"));

    // The original shared writer now owns the backup inode, so durable
    // relearning can continue until restart performs the deterministic
    // restore. Sync it directly without invoking maintenance recovery.
    service.learn("continued", "backup-owner", 5, 6);
    {
        let state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .log
            .test_sync_append_owner()
            .expect("sync backup append owner");
    }
    assert!(snapshot_contains(&recovery, "reading", "surface"));
    assert!(snapshot_contains(&recovery, "continued", "backup-owner"));
    drop(service);

    // Startup restores the verified old recovery before create_if_missing
    // can run. The filtered temp is cleanup-only and cannot override it.
    let reopened = LearningService::open(&path).expect("restart restores old authority");
    assert!(path.exists());
    assert!(!recovery.exists(), "recovery was renamed back to canonical");
    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(history_contains(&reopened, "continued", "backup-owner"));
    reopened.maintain().expect("clean stale filtered temp");
    assert!(
        !temporary.exists(),
        "stale filtered temp was never published"
    );
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn exact_prediction_forget_durable_failure_keeps_authoritative_state() {
    let path = temporary_log("forget-failure");
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    let before_file = fs::read(&path).expect("read old log");
    let before_generation = service.generation();
    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.log.test_disable_writer();
    }

    let error = service
        .forget_prediction_exact("reading", "surface")
        .expect_err("missing writer is a durable failure");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(fs::read(&path).expect("old log survives"), before_file);
    assert_eq!(service.generation(), before_generation);
    let mut remembered = false;
    service.visit_prediction_history("reading", |reading, surface, _, _| {
        remembered = reading == "reading" && surface == "surface";
        false
    });
    assert!(
        remembered,
        "the old in-memory history remains authoritative"
    );
    assert_eq!(
        LearningService::memory()
            .forget_prediction_exact("reading", "surface")
            .expect("memory outcome"),
        ForgetPredictionOutcome::Unavailable
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[test]
fn crc32_matches_the_standard_check_value() {
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

#[test]
fn repair_suppress_is_durable_and_hidden_from_snapshots() {
    let path = temporary_log("repair-suppress");
    let service = LearningService::open(&path).expect("open learning");
    service.suppress_repair_reading("こにちは");
    assert!(service.is_repair_suppressed("こにちは"));
    drop(service);

    let reopened = LearningService::open(&path).expect("reopen learning");
    assert!(reopened.is_repair_suppressed("こにちは"));
    assert!(
        !snapshot_contains(&path, "こにちは", REPAIR_SUPPRESS_SURFACE),
        "suppress markers must not appear in the settings export"
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

fn staged_preference(service: &LearningService) -> Option<usize> {
    service
        .preference("かな", 0, [("仮名", 0), ("加奈", 0)])
        .exact
}

#[test]
fn a_staged_commit_is_invisible_until_confirmed_and_dropped_when_discarded() {
    let service = LearningService::memory();
    let generation = service.generation();

    service.stage(1, "かな", "加奈", 0, 0, None);
    assert_eq!(staged_preference(&service), None, "staged is not learned");
    assert!(!history_contains(&service, "かな", "加奈"));
    assert_eq!(service.generation(), generation);

    service.confirm_staged(1);
    assert_eq!(staged_preference(&service), Some(1));
    assert!(history_contains(&service, "かな", "加奈"));
    assert_eq!(service.generation(), generation + 1);
    service.confirm_staged(1);
    assert_eq!(
        service.generation(),
        generation + 1,
        "a record confirms once"
    );

    service.stage(1, "かな", "仮名", 0, 0, None);
    service.discard_staged(1);
    service.confirm_all_staged();
    assert_eq!(
        staged_preference(&service),
        Some(1),
        "a discarded commit never reaches the store"
    );
    assert_eq!(service.generation(), generation + 1);
}

#[test]
fn a_newer_commit_confirms_only_its_own_owners_previous_record() {
    let service = LearningService::memory();
    service.stage(1, "かな", "加奈", 0, 0, None);
    service.stage(2, "かな", "仮名", 0, 0, None);
    let generation = service.generation();

    service.stage(1, "かえる", "帰る", 0, 0, None);
    assert_eq!(service.generation(), generation + 1);
    assert_eq!(staged_preference(&service), Some(1), "owner 1's commit");

    service.discard_staged(2);
    service.confirm_all_staged();
    assert_eq!(
        staged_preference(&service),
        Some(1),
        "owner 2's discarded record never counted"
    );
    assert_eq!(
        service
            .preference("かえる", 0, [("蛙", 0), ("帰る", 0)])
            .exact,
        Some(1),
        "confirm_all learns every remaining record"
    );
}

#[test]
fn staging_beyond_the_bound_learns_the_oldest_record() {
    let service = LearningService::memory();
    let generation = service.generation();
    for owner in 0..MAX_STAGED_COMMITS as u64 {
        service.stage(owner + 1, "かえる", "帰る", 0, 0, None);
    }
    assert_eq!(
        service.generation(),
        generation,
        "a full bound of live sessions learns nothing early (#277)"
    );
    service.stage(u64::MAX, "かな", "加奈", 0, 0, None);

    assert_eq!(service.generation(), generation + 1);
    assert_eq!(
        service.staged_commits.load(Ordering::Acquire),
        MAX_STAGED_COMMITS
    );
    let state = service.lock_state();
    assert_eq!(state.staged.len(), MAX_STAGED_COMMITS);
    assert!(state.staged.iter().all(|staged| staged.owner != 1));
    assert_eq!(
        state.staged.last().map(|staged| staged.owner),
        Some(u64::MAX)
    );
}

#[test]
fn the_staging_bound_covers_every_session_the_process_can_hold() {
    assert!(MAX_STAGED_COMMITS >= MAX_INSTANCES as usize * crate::session::MAX_SESSIONS);
}

#[test]
fn a_held_record_waits_for_its_owner_through_bulk_confirmation() {
    let service = LearningService::memory();
    service.stage(1, "かな", "加奈", 0, 0, None);
    service.stage(2, "かえる", "帰る", 0, 0, None);
    service.hold_staged(1);

    service.confirm_all_staged();
    assert_eq!(staged_preference(&service), None, "the held record waits");
    assert_eq!(
        service
            .preference("かえる", 0, [("蛙", 0), ("帰る", 0)])
            .exact,
        Some(1),
        "every other record is learned"
    );
    assert_eq!(service.staged_commits.load(Ordering::Acquire), 1);

    // An applied or unknown undo drops it.
    service.discard_staged(1);
    service.confirm_all_staged();
    assert_eq!(staged_preference(&service), None);
    assert_eq!(service.staged_commits.load(Ordering::Acquire), 0);

    // A rejected undo returns it to an ordinary staged record.
    service.stage(1, "かな", "加奈", 0, 0, None);
    service.hold_staged(1);
    service.confirm_all_staged();
    assert_eq!(staged_preference(&service), None);
    service.release_staged(1);
    service.confirm_all_staged();
    assert_eq!(staged_preference(&service), Some(1));
}

#[test]
fn eviction_beyond_the_bound_skips_a_record_awaiting_its_undo_outcome() {
    let service = LearningService::memory();
    service.stage(1, "かな", "加奈", 0, 0, None);
    service.hold_staged(1);
    for owner in 2..=MAX_STAGED_COMMITS as u64 {
        service.stage(owner, "かえる", "帰る", 0, 0, None);
    }
    service.stage(u64::MAX, "かえる", "帰る", 0, 0, None);

    {
        let state = service.lock_state();
        assert_eq!(state.staged.len(), MAX_STAGED_COMMITS);
        assert_eq!(state.staged.first().map(|staged| staged.owner), Some(1));
        assert!(state.staged.iter().all(|staged| staged.owner != 2));
    }
    service.discard_staged(1);
    service.confirm_all_staged();
    assert_eq!(
        staged_preference(&service),
        None,
        "the held record never counted"
    );
}

#[test]
fn clearing_or_forgetting_drops_matching_staged_commits() {
    let service = LearningService::memory();
    service.stage(1, "かな", "加奈", 0, 0, None);
    service.clear().expect("clear");
    service.confirm_all_staged();
    assert_eq!(staged_preference(&service), None, "clear drops staged");

    service.stage(1, "かな", "加奈", 0, 0, None);
    service.stage(2, "かな", "仮名", 0, 0, None);
    // A memory service has no log to forget from, but still drops the staged copy.
    assert_eq!(
        service
            .forget_prediction_exact("かな", "加奈")
            .expect("forget"),
        ForgetPredictionOutcome::Unavailable
    );
    service.confirm_all_staged();
    assert_eq!(
        staged_preference(&service),
        Some(0),
        "only the forgotten pair's staged copy is dropped"
    );
}

// #360 A4 helpers: sibling listing, a v1-frame fixture writer, and a held
// handle that shares read/write but not delete so a replace-rename fails.

fn sibling_names(path: &Path) -> Vec<String> {
    let mut names = fs::read_dir(path.parent().expect("sibling directory"))
        .expect("list siblings")
        .map(|entry| {
            entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn write_version_one_log(path: &Path, reading: &str, surface: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&unix_day().to_le_bytes());
    payload.extend_from_slice(&(reading.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(surface.len() as u16).to_le_bytes());
    payload.extend_from_slice(reading.as_bytes());
    payload.extend_from_slice(surface.as_bytes());
    let mut old = header(FORMAT_VERSION_1).to_vec();
    old.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    old.extend_from_slice(&crc32(&payload).to_le_bytes());
    old.extend_from_slice(&payload);
    fs::write(path, &old).expect("write version-1 log");
    old
}

#[cfg(windows)]
fn hold_without_delete_share(path: &Path) -> File {
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .expect("held handle without delete share")
}

// E1/E4: a crash between the old clear renames left `clear.bak` and possibly
// `clear.tmp` with no canonical file. Open must delete both (cleared data is
// never restored) and start from an empty log.
#[test]
fn startup_recovery_deletes_clear_backup_and_temporary_without_canonical() {
    let path = temporary_log("recover-clear-crash");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("reading", "surface", 3, 4);
        service.maintain().expect("flush");
    }
    fs::rename(&path, path.with_extension("clear.bak")).expect("stage clear crash");
    fs::write(path.with_extension("clear.tmp"), b"partial").expect("stage clear tmp");

    let reopened = LearningService::open(&path).expect("reopen after clear crash");

    assert!(read_snapshot(&path).expect("snapshot").records.is_empty());
    assert!(!path.with_extension("clear.bak").exists());
    assert!(!path.with_extension("clear.tmp").exists());
    assert!(!history_contains(&reopened, "reading", "surface"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E1/E4/E5: a crash between the old compaction renames left only
// `compact.bak`. Open must restore it and replay its records.
#[test]
fn startup_recovery_restores_a_single_compact_backup_without_canonical() {
    let path = temporary_log("recover-compact-crash");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("reading", "surface", 3, 4);
        service.maintain().expect("flush");
    }
    fs::rename(&path, path.with_extension("compact.bak")).expect("stage compact crash");

    let reopened = LearningService::open(&path).expect("reopen after compact crash");

    assert!(history_contains(&reopened, "reading", "surface"));
    assert!(snapshot_contains(&path, "reading", "surface"));
    assert!(!path.with_extension("compact.bak").exists());
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E3/E4: a crash before the old upgrade replacement rename left only
// `v1.bak` plus `upgrade.tmp`. Open must restore the backup and rerun the
// upgrade so the v1 records survive.
#[test]
fn startup_recovery_restores_version_backup_and_reruns_upgrade() {
    let path = temporary_log("recover-upgrade-crash");
    let old = write_version_one_log(&path.with_extension("v1.bak"), "かな", "加奈");
    fs::write(path.with_extension("upgrade.tmp"), b"partial").expect("stage upgrade tmp");

    let reopened = LearningService::open(&path).expect("reopen after upgrade crash");

    assert!(history_contains(&reopened, "かな", "加奈"));
    assert!(snapshot_contains(&path, "かな", "加奈"));
    assert_eq!(
        read_header(&fs::read(&path).expect("canonical")).expect("header"),
        LEARNING_FORMAT_VERSION
    );
    // The restored backup ran through the upgrade again, retaining a fresh
    // copy of the original v1 bytes.
    assert_eq!(
        fs::read(path.with_extension("v1.bak")).expect("retained v1 backup"),
        old
    );
    assert!(!path.with_extension("upgrade.tmp").exists());
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E4/E5: with the canonical file present, every rollback leftover is deleted
// while a retained `v{N}.bak` and another base name's files are kept.
#[test]
fn startup_recovery_sweeps_leftovers_only_when_canonical_exists() {
    let path = temporary_log("recover-present-canonical");
    {
        let service = LearningService::open(&path).expect("open");
        service.learn("reading", "surface", 3, 4);
        service.maintain().expect("flush");
    }
    for extension in [
        "compact.bak",
        "compact.bak.123.45",
        "clear.bak",
        "compact.tmp",
        "clear.tmp",
        "upgrade.tmp",
    ] {
        fs::write(path.with_extension(extension), b"leftover").expect(extension);
    }
    fs::write(path.with_extension("v1.bak"), b"retained backup").expect("v1.bak");
    let other = path.with_file_name("other.compact.bak");
    fs::write(&other, b"different base").expect("other base");

    let reopened = LearningService::open(&path).expect("reopen");

    assert!(history_contains(&reopened, "reading", "surface"));
    assert_eq!(
        sibling_names(&path),
        vec![
            "log.bin".to_owned(),
            "log.v1.bak".to_owned(),
            "other.compact.bak".to_owned(),
        ]
    );
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E4/E5: two compaction backups with no canonical file are ambiguous and fail
// closed — nothing is renamed and only `*.tmp*` siblings are removed.
#[test]
fn startup_recovery_rejects_ambiguous_compact_backups() {
    let path = temporary_log("recover-ambiguous");
    for extension in ["compact.bak", "compact.bak.42.7", "clear.bak"] {
        fs::write(path.with_extension(extension), b"candidate").expect(extension);
    }
    fs::write(path.with_extension("clear.tmp"), b"temporary").expect("tmp");

    let error = LearningService::open(&path).expect_err("ambiguous backups fail closed");

    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!path.exists(), "nothing was restored");
    assert!(path.with_extension("compact.bak").exists());
    assert!(path.with_extension("compact.bak.42.7").exists());
    assert!(path.with_extension("clear.bak").exists());
    assert!(
        !path.with_extension("clear.tmp").exists(),
        "temporaries are still swept"
    );
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E4/E5: two upgrade backups with no canonical file are ambiguous and fail
// closed like the compaction case — nothing is renamed, `clear.bak` keeps
// its evidence, and only `*.tmp*` siblings are removed.
#[test]
fn startup_recovery_rejects_ambiguous_version_backups() {
    for (name, second_extension) in [
        ("recover-ambiguous-versions", "v2.bak"),
        ("recover-ambiguous-version-copies", "v1.bak.42.7"),
    ] {
        let path = temporary_log(name);
        let first = write_version_one_log(&path.with_extension("v1.bak"), "かな", "加奈");
        let second = b"other version backup".to_vec();
        fs::write(path.with_extension(second_extension), &second).expect("second backup");
        fs::write(path.with_extension("clear.bak"), b"cleared").expect("clear.bak");
        fs::write(path.with_extension("upgrade.tmp"), b"partial").expect("upgrade.tmp");

        let error =
            LearningService::open(&path).expect_err("ambiguous version backups fail closed");

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!path.exists(), "nothing was restored");
        assert_eq!(
            fs::read(path.with_extension("v1.bak")).expect("first backup"),
            first
        );
        assert_eq!(
            fs::read(path.with_extension(second_extension)).expect("second backup"),
            second
        );
        assert!(path.with_extension("clear.bak").exists());
        assert!(
            !path.with_extension("upgrade.tmp").exists(),
            "temporaries are still swept"
        );
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }
}

// E4/E5: recovery matches this log's own stem and the `.{pid}.{id}` tail
// exactly, so another base name's files and foreign suffixes or tails are
// left untouched while an empty canonical log is created.
#[test]
fn startup_recovery_without_canonical_ignores_other_base_names() {
    let path = temporary_log("recover-other-base-names");
    let fixtures: [(&str, &[u8]); 6] = [
        ("other.compact.bak", b"other compact"),
        ("other.v1.bak", b"other v1"),
        ("logx.compact.bak", b"logx compact"),
        ("log.compact.bakx", b"wrong suffix"),
        ("log.compact.bak.x.7", b"non-numeric tail"),
        ("log.compact.bak.1.2.3", b"three-part tail"),
    ];
    for (name, bytes) in fixtures {
        fs::write(path.with_file_name(name), bytes).expect(name);
    }

    let reopened = LearningService::open(&path).expect("open with unrelated siblings");

    assert!(read_snapshot(&path)
        .expect("empty snapshot")
        .records
        .is_empty());
    assert_eq!(
        sibling_names(&path),
        vec![
            "log.bin".to_owned(),
            "log.compact.bak.1.2.3".to_owned(),
            "log.compact.bak.x.7".to_owned(),
            "log.compact.bakx".to_owned(),
            "logx.compact.bak".to_owned(),
            "other.compact.bak".to_owned(),
            "other.v1.bak".to_owned(),
        ]
    );
    for (name, bytes) in fixtures {
        assert_eq!(fs::read(path.with_file_name(name)).expect(name), bytes);
    }
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E1/E2: `clear` publishes with one rename; a successful clear leaves no
// `*.tmp*` or rollback `*.bak*` sibling.
#[test]
fn clear_leaves_no_publish_artifacts() {
    let path = temporary_log("clear-clean");
    let service = LearningService::open(&path).expect("open");
    service.learn("かな", "仮名", 3, 4);
    service.maintain().expect("flush");

    assert_eq!(service.clear().expect("clear"), 1);

    assert_eq!(sibling_names(&path), vec!["log.bin".to_owned()]);
    assert!(read_snapshot(&path)
        .expect("empty snapshot")
        .records
        .is_empty());
    drop(service);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E2: when the publish rename cannot replace the canonical file, `clear`
// fails with the old bytes intact and no temporary left behind.
#[test]
#[cfg(windows)]
fn clear_publish_failure_keeps_canonical_and_removes_temporary() {
    let path = temporary_log("clear-publish-failure");
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.maintain().expect("flush");
    let before = fs::read(&path).expect("old canonical");
    let held = hold_without_delete_share(&path);

    service.clear().expect_err("publish rename blocked");

    assert_eq!(fs::read(&path).expect("canonical"), before);
    assert!(
        sibling_names(&path)
            .iter()
            .all(|name| !name.contains(".tmp")),
        "no publish temporary is stranded: {:?}",
        sibling_names(&path)
    );
    drop(held);
    assert_eq!(service.clear().expect("retry after releasing"), 1);
    drop(service);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E2: the same publish failure during compaction keeps the canonical file and
// removes the temporary.
#[test]
#[cfg(windows)]
fn compaction_publish_failure_keeps_canonical_and_removes_temporary() {
    let path = temporary_log("compact-publish-failure");
    let service = LearningService::open(&path).expect("open");
    for _ in 0..4 {
        service.learn("かな", "仮名", 3, 4);
    }
    service.maintain().expect("flush");
    let before = fs::read(&path).expect("old canonical");
    let held = hold_without_delete_share(&path);

    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compact_state(&mut state, 1_024, 2).expect_err("publish rename blocked");
    }

    assert_eq!(fs::read(&path).expect("canonical"), before);
    assert!(
        sibling_names(&path)
            .iter()
            .all(|name| !name.contains(".tmp") && !name.contains("compact.bak")),
        "no publish artifact is stranded: {:?}",
        sibling_names(&path)
    );
    drop(held);
    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        compact_state(&mut state, 1_024, 2).expect("retry compaction");
        assert!(state.log.test_records() <= 2);
    }
    drop(service);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E2/E3: when the upgrade replacement cannot be renamed over the canonical
// file, open fails with the original v1 bytes intact, no temporary left, and
// the retained `v1.bak` copy holding the same old bytes.
#[test]
#[cfg(windows)]
fn upgrade_publish_failure_keeps_canonical_and_removes_temporary() {
    let path = temporary_log("upgrade-publish-failure");
    let old = write_version_one_log(&path, "かな", "加奈");
    let held = hold_without_delete_share(&path);

    LearningService::open(&path).expect_err("publish rename blocked");

    assert_eq!(fs::read(&path).expect("canonical"), old);
    for name in sibling_names(&path) {
        assert!(!name.contains(".tmp"), "publish temporary stranded: {name}");
    }
    assert_eq!(
        fs::read(path.with_extension("v1.bak")).expect("retained backup"),
        old
    );
    drop(held);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E7: after the publish rename commits, a writer-reopen failure cannot roll
// the published empty file back, so `clear` moves forward: it returns Ok with
// the cleared indexes applied, the log mirrors the disk (`file: None`), the
// failure is counted in `maintenance_failures()`, `append` reports
// BrokenPipe, and `maintain` restores the writer.
#[test]
fn clear_post_publish_reopen_failure_leaves_published_state() {
    let path = temporary_log("clear-post-publish");
    let service = LearningService::open(&path).expect("open");
    service.learn("reading", "surface", 3, 4);
    service.maintain().expect("flush");

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::PostPublishAppendOpen]);
        assert_eq!(service.clear().expect("clear publishes durably"), 1);
    }

    // Memory and disk agree immediately: the cleared data is gone from both.
    assert!(!history_contains(&service, "reading", "surface"));
    assert!(read_snapshot(&path).expect("snapshot").records.is_empty());
    assert!(service.maintenance_failures() >= 1);

    // `State::learn` documents the degraded mode: "`false` when the log
    // append failed and the commit lives only in memory". A record learned
    // while the writer is down is ranked in memory but never persisted.
    // The restoring `maintain` goes through `compact_for_open`, whose
    // `Compacted` path rebuilds the indexes from the on-disk log — so the
    // unpersisted record is dropped and memory and disk agree again
    // (pre-existing semantics).
    service.learn("reading", "blocked", 5, 6);
    assert!(history_contains(&service, "reading", "blocked"));
    assert!(service.skipped_writes() >= 1);
    assert_eq!(
        service.maintain().expect("maintain restores the writer"),
        MaintenanceOutcome::Compacted
    );
    assert!(!history_contains(&service, "reading", "blocked"));

    service.learn("reading", "after", 5, 6);
    assert_eq!(
        service.maintain().expect("flush relearned record"),
        MaintenanceOutcome::Flushed
    );
    drop(service);

    let reopened = LearningService::open(&path).expect("reopen");
    assert!(history_contains(&reopened, "reading", "after"));
    assert!(!history_contains(&reopened, "reading", "surface"));
    assert!(!history_contains(&reopened, "reading", "blocked"));
    drop(reopened);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E2/E3: a backup-copy failure in `publish_upgrade` removes the partial
// backup and the temporary file and leaves the canonical v1 log untouched;
// the next open without the fault upgrades normally.
#[test]
fn upgrade_backup_copy_failure_keeps_canonical_and_removes_artifacts() {
    let path = temporary_log("upgrade-backup-failure");
    let old = write_version_one_log(&path, "かな", "加奈");

    {
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::UpgradeBackupCopy]);
        LearningService::open(&path).expect_err("backup copy failure");
    }

    assert_eq!(fs::read(&path).expect("canonical"), old);
    assert_eq!(
        sibling_names(&path),
        vec!["log.bin".to_owned()],
        "partial backup and temporary were removed"
    );

    let upgraded = LearningService::open(&path).expect("upgrade retries");
    assert!(history_contains(&upgraded, "かな", "加奈"));
    assert_eq!(
        fs::read(path.with_extension("v1.bak")).expect("retained backup"),
        old
    );
    drop(upgraded);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

// E7: a writer-reopen failure after a published compaction returns the error
// while the disk keeps the compacted content — never rolled back to the
// pre-compaction bytes. This also proves the publish is a single rename: a
// two-step implementation would restore the old canonical file here.
#[test]
fn compaction_post_publish_reopen_failure_keeps_published_compaction() {
    let path = temporary_log("compact-post-publish");
    let service = LearningService::open(&path).expect("open");
    for _ in 0..4 {
        service.learn("かな", "仮名", 3, 4);
    }
    service.learn("かな", "加奈", 3, 4);
    service.maintain().expect("flush");

    {
        let mut state = service
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _fault = ForgetFaultScope::new(&[ForgetFaultPoint::PostPublishAppendOpen]);
        compact_state(&mut state, 1_024, 2).expect_err("writer reopen after publish");
    }

    // The published compacted file stands: only the two retained records.
    let snapshot = read_snapshot(&path).expect("snapshot");
    assert_eq!(snapshot.records.len(), 2);
    assert!(snapshot
        .records
        .iter()
        .all(|record| record.reading == "かな"));
    assert_eq!(
        sibling_names(&path),
        vec!["log.bin".to_owned()],
        "no rollback artifact is created"
    );
    // The log mirrors the disk and the next maintain() restores the writer.
    assert_eq!(
        service.maintain().expect("maintain restores the writer"),
        MaintenanceOutcome::Compacted
    );
    service.learn("かな", "仮字", 3, 4);
    assert_eq!(
        service.maintain().expect("flush relearned record"),
        MaintenanceOutcome::Flushed
    );
    drop(service);
    let _ = fs::remove_dir_all(path.parent().expect("parent"));
}

#[path = "learning_correction_tests.rs"]
mod correction;
#[path = "learning_quarantine_tests.rs"]
mod quarantine;
#[path = "learning_version_backup_tests.rs"]
mod version_backup;
