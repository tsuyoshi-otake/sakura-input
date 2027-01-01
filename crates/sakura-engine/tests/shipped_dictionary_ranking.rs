//! Candidate order the shipped system dictionary produces.
//!
//! Number readings: upstream Mozc prices every Arabic digit in one numeral
//! class far below the words that share its reading, so before
//! `data/conversion-priorities.tsv` carried digit rows a bare digit led seven
//! of the eleven single-digit readings -- typing `いち` offered `1` ahead of
//! `市`, `位置` and `一`. Sakura has no number rewriter, so the lattice cost is
//! the whole story and the calibration overlay is what keeps a digit behind
//! the word it spells.
//!
//! Issue #62: `きのうしょうかい` must convert as the IT compound `機能紹介`,
//! not the homophone split `昨日紹介`. The shipped image keeps the cheap
//! `昨日` edges for bare `きのう` and date phrases; the compound itself is the
//! evidence that outranks that split.
//!
//! These tests read the built dictionary, which is a local build artifact
//! (`/artifacts/` is not tracked), so they are ignored by default. Run them
//! after `scripts/build-dictionary.ps1`:
//!
//! ```text
//! cargo test --release -p sakura-engine --test shipped_dictionary_ranking -- --ignored
//! SAKURA_SYSTEM_DIC=<path>\system.dic cargo test ... -- --ignored
//! ```
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sakura_core::{
    ConversionInput, ConversionOptions, CrossCommitBridge, InputMethod, InputSupport, Preferences,
    RightContextId, MAX_CROSS_COMMIT_CURRENT_BYTES, MAX_CROSS_COMMIT_TAIL_BYTES,
};
use sakura_engine::dispatch::{Dispatcher, Reply};
use sakura_engine::learning::LearningService;
use sakura_engine::prediction::PredictionRuntime;
use sakura_proto::{
    InputScope, KeyCode, KeyInput, Modifiers, OutputBuf, Request, Response, SessionId,
};

/// `(romaji, reading, the digit that spells it, the kanji numeral the digit
/// must not overtake)`. The trimmed lexicon carries no kanji numeral for `よん`
/// or `ぜろ`, so those only require the digit to trail an ordinary word.
type DigitReading = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
);

const DIGIT_READINGS: &[DigitReading] = &[
    ("ichi", "いち", "1", Some("一")),
    ("ni", "に", "2", Some("二")),
    ("sann", "さん", "3", Some("三")),
    ("yonn", "よん", "4", None),
    ("go", "ご", "5", Some("五")),
    ("roku", "ろく", "6", Some("六")),
    ("nana", "なな", "7", Some("七")),
    ("hachi", "はち", "8", Some("八")),
    ("kyuu", "きゅう", "9", Some("九")),
    ("zero", "ぜろ", "0", None),
    ("rei", "れい", "0", Some("零")),
];

fn dictionary_path() -> PathBuf {
    match std::env::var("SAKURA_SYSTEM_DIC") {
        Ok(value) => PathBuf::from(value),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts/release/system.dic"),
    }
}

fn char_key(ch: char) -> KeyInput {
    KeyInput {
        code: KeyCode::Char,
        ch: Some(ch),
        modifiers: Modifiers::NONE,
        repeat: false,
        test_only: false,
    }
}

fn space_key() -> KeyInput {
    KeyInput {
        code: KeyCode::Space,
        ch: None,
        modifiers: Modifiers::NONE,
        repeat: false,
        test_only: false,
    }
}

fn enter_key() -> KeyInput {
    KeyInput {
        code: KeyCode::Enter,
        ch: None,
        modifiers: Modifiers::NONE,
        repeat: false,
        test_only: false,
    }
}

fn create_normal_session(dispatcher: &mut Dispatcher, process_name: &str) -> SessionId {
    let mut out = OutputBuf::new();
    let session = match dispatcher.dispatch(
        &Request::CreateSession {
            process_name: process_name.to_owned(),
        },
        &mut out,
    ) {
        Reply::Message(Response::SessionCreated { session, .. }) => session,
        other => panic!("unexpected session response: {other:?}"),
    };
    assert!(matches!(
        dispatcher.dispatch(
            &Request::SetInputScope {
                session,
                scope: InputScope::Normal,
            },
            &mut OutputBuf::new(),
        ),
        Reply::Message(Response::Ok)
    ));
    session
}

fn send_key(dispatcher: &mut Dispatcher, session: SessionId, key: KeyInput) -> OutputBuf {
    let mut out = OutputBuf::new();
    let reply = dispatcher.dispatch(&Request::SendKey { session, key }, &mut out);
    assert!(
        matches!(reply, Reply::Output),
        "unexpected key reply: {reply:?}"
    );
    out
}

fn type_romaji(dispatcher: &mut Dispatcher, session: SessionId, romaji: &str) -> OutputBuf {
    let mut out = OutputBuf::new();
    for ch in romaji.chars() {
        out = send_key(dispatcher, session, char_key(ch));
    }
    out
}

fn commit_converted_romaji(
    dispatcher: &mut Dispatcher,
    session: SessionId,
    romaji: &str,
) -> String {
    type_romaji(dispatcher, session, romaji);
    send_key(dispatcher, session, space_key());
    send_key(dispatcher, session, enter_key())
        .to_output()
        .commit
        .unwrap_or_default()
}

fn commit_named_converted_romaji(
    dispatcher: &mut Dispatcher,
    session: SessionId,
    romaji: &str,
    selected_segment: &str,
) -> String {
    type_romaji(dispatcher, session, romaji);
    let converted = send_key(dispatcher, session, space_key());
    let candidates = candidate_surfaces(&converted);
    let index = candidates
        .iter()
        .position(|candidate| candidate == selected_segment)
        .unwrap_or_else(|| panic!("missing {selected_segment} for {romaji}: {candidates:?}"));
    let mut out = OutputBuf::new();
    let reply = dispatcher.dispatch(
        &Request::CommitCandidate {
            session,
            revision: 0,
            candidate_index: u16::try_from(index).expect("bounded candidate index"),
        },
        &mut out,
    );
    assert!(
        matches!(reply, Reply::Output),
        "unexpected commit reply: {reply:?}"
    );
    out.to_output().commit.unwrap_or_default()
}

fn convert_romaji_in_session(
    dispatcher: &mut Dispatcher,
    session: SessionId,
    romaji: &str,
) -> Vec<String> {
    type_romaji(dispatcher, session, romaji);
    candidate_surfaces(&send_key(dispatcher, session, space_key()))
}

fn candidate_surfaces(out: &OutputBuf) -> Vec<String> {
    out.to_output()
        .candidates
        .map(|list| {
            list.items
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

/// Types `romaji`, converts once, and returns the reading it composed together
/// with the candidate surfaces in the order the engine offers them.
fn convert(dispatcher: &mut Dispatcher, romaji: &str) -> (String, Vec<String>) {
    let mut out = OutputBuf::new();
    let session: SessionId = match dispatcher.dispatch(
        &Request::CreateSession {
            process_name: "shipped_dictionary_ranking.exe".to_owned(),
        },
        &mut out,
    ) {
        Reply::Message(Response::SessionCreated { session, .. }) => session,
        other => panic!("session for {romaji}: unexpected {other:?}"),
    };
    dispatcher.dispatch(
        &Request::SetInputScope {
            session,
            scope: InputScope::Normal,
        },
        &mut out,
    );

    for ch in romaji.chars() {
        out = OutputBuf::new();
        dispatcher.dispatch(
            &Request::SendKey {
                session,
                key: char_key(ch),
            },
            &mut out,
        );
    }
    let reading = out
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();

    out = OutputBuf::new();
    dispatcher.dispatch(
        &Request::SendKey {
            session,
            key: space_key(),
        },
        &mut out,
    );
    let candidates = out
        .to_output()
        .candidates
        .map(|list| {
            list.items
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    (reading, candidates)
}

fn open_conversion() -> std::sync::Arc<sakura_engine::dictionary::ConversionService> {
    let path = dictionary_path();
    let path = path
        .canonicalize()
        .unwrap_or_else(|error| panic!("build the dictionary first ({}): {error}", path.display()));
    sakura_engine::dictionary::open(&path).expect("open dictionary")
}

fn candidates_for(reading: &str) -> Vec<String> {
    open_conversion()
        .with_candidates(reading, ConversionOptions::default(), |candidates| {
            candidates
                .iter()
                .map(|candidate| candidate.text().to_owned())
                .collect()
        })
        .unwrap_or_else(|error| panic!("{reading}: {error}"))
}

/// Issue #108: assert the useful candidate precedes a lossy alternative when
/// that alternative exists; removing the bad alternative is also acceptable.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_108_reported_phrases_preserve_reading_before_derived_splices() {
    let mut failures = Vec::new();
    for (reading, expected, displaced) in [
        ("つづけようか", "続けようか", "続け8日"),
        ("すすめようか", "進めようか", "進め8日"),
        ("ろうりょく", "労力", "ロウ力"),
        ("してきますからね", "してきますからね", "指摘ますからね"),
        ("う", "う", "い"),
        ("いて", "いて", "って"),
        ("い", "い", "お"),
        ("なに", "なに", "ない"),
    ] {
        let candidates = candidates_for(reading);
        let expected_at = candidates
            .iter()
            .position(|candidate| candidate == expected);
        let displaced_at = candidates
            .iter()
            .position(|candidate| candidate == displaced);
        if expected_at.is_none()
            || expected_at
                .zip(displaced_at)
                .is_some_and(|(good, bad)| good >= bad)
        {
            failures.push(format!(
                "{reading}: expected {expected} before {displaced}: {candidates:?}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "reported reading regressions: {failures:#?}"
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn general_quality_floor_keeps_tate_vertical_in_the_candidate_page() {
    let candidates = candidates_for("たて");
    assert!(
        candidates.iter().any(|candidate| candidate == "縦"),
        "たて: 縦 is missing from the shipped candidate page: {candidates:?}"
    );
}

/// Issue #94: typing たいあん offered 大安, a lucky-day label from the
/// traditional calendar, ahead of 対案. The overlay re-prices the more common
/// spelling of each pair; these are the readings that decision covers.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_94_repriced_homophones_lead_with_the_common_spelling() {
    for (reading, expected) in [
        ("たいあん", "対案"),
        ("がいちゅう", "外注"),
        ("きんそく", "禁則"),
        ("どうてん", "同点"),
        ("たいせき", "体積"),
        ("とうばん", "当番"),
        ("しれい", "指令"),
        ("こうねつ", "高熱"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead the shipped page: {candidates:?}"
        );
    }
}

/// Issue #94: two independent caps stopped a reading at twelve distinct
/// surfaces. The build-time trim dropped 10,781 surfaces across 963 readings
/// outright -- 旗艦 and 気管 never reached the shipped dictionary at all -- and
/// the converter then spent its own twelve runtime slots before it could reach
/// forms it did hold, so きゅう offered the rare name kanji 邱 but not the digit
/// spelling. Both caps are gone; the affordable homophones must be on the page.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_94_affordable_homophones_reach_the_candidate_page() {
    for (reading, expected) in [
        ("きかん", "旗艦"),
        ("きかん", "気管"),
        ("きゅう", "9"),
        ("きゅう", "窮"),
        ("こう", "光"),
        ("かん", "環"),
    ] {
        let candidates = candidates_for(reading);
        assert!(
            candidates.iter().any(|candidate| candidate == expected),
            "{reading}: {expected} is missing from the shipped candidate page: {candidates:?}"
        );
    }
}

/// Issue #94: a path that opens with a bare one-mora hiragana fragment and then
/// spends a whole kanji word to finish the reading is a splice, not a parse.
/// Those were burying real homophones -- た慰安 sat above 対案, き澗 above 旗艦
/// and 気管. The gate is a cost window rather than a ban, so a cheap splice
/// that happens to spell a real word survives: と場 stays on the とじょう page.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_94_kana_fragment_splices_leave_the_candidate_page() {
    for (reading, rejected) in [
        ("たいあん", "た慰安"),
        ("きかん", "き澗"),
        ("がいちゅう", "が意中"),
    ] {
        let candidates = candidates_for(reading);
        assert!(
            !candidates.iter().any(|candidate| candidate == rejected),
            "{reading}: {rejected} must not reach the shipped candidate page: {candidates:?}"
        );
    }
    let candidates = candidates_for("とじょう");
    assert!(
        candidates.iter().any(|candidate| candidate == "と場"),
        "とじょう: と場 is a real 交ぜ書き and must survive the gate: {candidates:?}"
    );
}

/// Issue #348: `inflection-expand` expanded the generic 五段動詞 class (Mozc OSS
/// id 837, which files す/む/つ/ぐ/ぶ/ぬ verbs as well as る verbs) only with ラ行
/// endings, so 踏んで, 飲みます or 待ったら had no fused edge and the lattice had
/// to assemble them from a stem and a function word, usually losing to a noun
/// splice. The generic class now takes its endings from the kana that ends the
/// dictionary form; these readings are one fused edge in the shipped dictionary.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_348_generic_godan_verbs_convert_as_one_fused_edge() {
    for (reading, expected) in [
        ("ふんで", "踏んで"),
        ("うんで", "生んで"),
        ("ふせいで", "防いで"),
        ("かんだ", "噛んだ"),
        ("のみます", "飲みます"),
        ("まったら", "待ったら"),
        ("やくだった", "役立った"),
        ("まって", "待って"),
        ("みたして", "満たして"),
        ("のがした", "逃した"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead the shipped page: {candidates:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_390_generated_forms_stay_behind_native_sibling_forms() {
    // A generated form no longer undercuts a Mozc-native form of the same
    // reading whose lemma is at least as common (推したら, 係り, 息詰まら), and a
    // native row that only shares the spelling (満つ's 未然形 みた) sets no
    // floor for 見た / 見て.
    for (reading, expected) in [
        ("おしたら", "押したら"),
        ("あんだら", "編んだら"),
        ("かかわり", "関わり"),
        ("いきづまら", "行き詰まら"),
        ("ふりかえよう", "振り替えよう"),
        ("みた", "見た"),
        ("みて", "見て"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead the shipped page: {candidates:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_393_typed_reading_keeps_the_top_over_a_close_repair() {
    // A repair edge covers the rest of the input as one word: the small-っ
    // repair of あっかした reached the fused 明かした and the dakuten repair of
    // たして reached 出して, both within 1,200 of the typed reading's own path.
    // A real typo whose typed path is far dearer still converts.
    for (reading, expected) in [
        ("れいてんしがあっかした", "レイテンシが悪化した"),
        ("3に5をたして", "3に5を足して"),
        ("ちょっとおぐれます", "ちょっと遅れます"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead the shipped page: {candidates:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_330_typed_dictionary_reading_leads_its_repair() {
    // Each typed span is itself a dictionary reading (ひと 人, ばす バス, しってる
    // 知ってる), yet an IT-boosted or cheaper word one repair away (ヒント, パス,
    // してる) led the page.
    for (reading, expected) in [
        ("めがねをかけてるひと", "メガネをかけてる人"),
        ("わたしにとってたいせつなひと", "私にとって大切な人"),
        ("しってる", "知ってる"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead the shipped page: {candidates:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_400_one_verb_no_longer_fills_the_nine() {
    // Every generated form of 呼ぶ and 読み込む was predictable (呼びます,
    // 呼びたい, 呼びました; 読み込んで, 読み込んだ …), so after half the
    // reading 呼び出す and 読み込める left the nine.
    for (prefix, surface) in [("よび", "呼び出す"), ("よみこ", "読み込める")] {
        let predictions = predictions_for(prefix);
        assert!(
            predictions.iter().take(9).any(|(_, s)| s == surface),
            "{prefix}: {surface} must be in the nine: {predictions:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_392_kana_forms_leave_prediction_to_an_as_common_kanji_lemma() {
    // Kana lemmas whose kanji lemma costs no more (でる next to 出る, おいしい
    // next to 美味しい) no longer fill the nine with kana forms, so 飛行機 and
    // 野球 reach them from half the reading. Kana forms of lemmas Mozc prices
    // below their kanji lemma (くださる, いただく) keep completing.
    for (prefix, surface) in [("ひこ", "飛行機"), ("やき", "野球")] {
        let predictions = predictions_for(prefix);
        assert!(
            predictions.iter().take(9).any(|(_, s)| s == surface),
            "{prefix}: {surface} must be in the nine: {predictions:?}"
        );
    }
    for (prefix, kana) in [("でまし", "でました"), ("おいしくな", "おいしくない")]
    {
        let predictions = predictions_for(prefix);
        assert!(
            !predictions.iter().any(|(_, s)| s == kana),
            "{prefix}: the kana form {kana} must leave prediction: {predictions:?}"
        );
    }
    for (prefix, kana) in [("くださっ", "くださって"), ("いただけま", "いただけます")]
    {
        let predictions = predictions_for(prefix);
        assert!(
            predictions.iter().any(|(_, s)| s == kana),
            "{prefix}: the kana form {kana} must stay predictable: {predictions:?}"
        );
    }
}

fn top_text(reading: &str) -> String {
    let candidates = candidates_for(reading);
    assert!(
        !candidates.is_empty(),
        "{reading}: conversion returned no candidates"
    );
    candidates[0].clone()
}

fn open_dispatcher() -> Dispatcher {
    let conversion = open_conversion();
    Dispatcher::new_with_conversion(conversion).expect("dispatcher")
}

fn open_dispatcher_with_input_method(input_method: InputMethod) -> Dispatcher {
    let conversion = open_conversion();
    let learning = Arc::new(LearningService::memory());
    let preferences = Preferences {
        input_method,
        ..Preferences::default()
    };
    Dispatcher::new_with_configuration(conversion, learning, preferences)
        .expect("configured dispatcher")
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn history_audit_ordinary_phrases_keep_the_selected_surface_through_commit() {
    assert_initial_conversion_and_commit(&[
        ("みたいなかんじ", "みたいな感じ"),
        ("ねだんいちらんもちょうだい", "値段一覧も頂戴"),
        ("めんてなー", "メンテナー"),
        ("くろっくせいぎょ", "クロック制御"),
        ("じゃあほかもおねがいね", "じゃあほかもお願いね"),
        ("たいおうさく", "対応策"),
        ("こうていてきな", "肯定的な"),
        ("たげんごはんえい", "多言語反映"),
        ("かんじへんかん", "漢字変換"),
        ("せっていち", "設定値"),
        // #537: keep technical and calendar readings distinct after Space.
        ("あたらしいきのうをためす", "新しい機能を試す"),
        ("きのうのかいぎ", "昨日の会議"),
        ("きのうのしあい", "昨日の試合"),
        ("きのうのせっていをかえる", "機能の設定を変える"),
        ("きのうをつかう", "機能を使う"),
        ("きたいち", "期待値"),
        ("ちょうだいなかんすう", "長大な関数"),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_collocations_preserve_both_technical_and_ordinary_readings() {
    assert_initial_conversion_and_commit(&[
        ("せいどをあげる", "精度を上げる"),
        ("せいどをかえる", "制度を変える"),
        ("かぜをひいた", "風邪をひいた"),
        ("かぜをかんじる", "風を感じる"),
        ("ざんだかをしょうかいする", "残高を照会する"),
        ("そんがいをほしょうする", "損害を補償する"),
        ("せきにんをついきゅうする", "責任を追及する"),
        ("でんしゃでいどうする", "電車で移動する"),
        ("もんだいのかいとう", "問題の解答"),
        ("うんようふか", "運用負荷"),
        ("さーびすかん", "サービス間"),
        ("しようりつ", "使用率"),
        ("みつもり", "見積もり"),
        ("あたらしいきのう", "新しい機能"),
        ("きのうのかいぎ", "昨日の会議"),
        ("きのうのせってい", "機能の設定"),
        ("おたくにうかがう", "お宅に伺う"),
        ("おたくになる", "オタクになる"),
        ("あさいちでやさいをかう", "朝市で野菜を買う"),
        ("もくようびいこう", "木曜日以降"),
        ("しすてむのいこう", "システムの移行"),
        ("みつもりしょ", "見積書"),
        ("しきいちのせってい", "閾値の設定"),
        ("じかんをおくらせる", "時間を遅らせる"),
        ("はやくいきます", "早く行きます"),
        ("やすくかえた", "安く買えた"),
        ("やすくかえたい", "やすく変えたい"),
        ("やすくかいたい", "安く買いたい"),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_spelling_and_particle_boundaries_survive_commit() {
    assert_initial_conversion_and_commit(&[
        ("これのね", "これのね"),
        ("それのね", "それのね"),
        ("それでよ", "それでよ"),
        ("あとでよ", "後でよ"),
        ("むしのね", "虫の音"),
        ("これのねだん", "これの値段"),
        ("それでよかった", "それで良かった"),
        ("あとでよむ", "後で読む"),
        ("ほんとうよ", "本当よ"),
        ("だめよ", "だめよ"),
        ("いえでね", "家でね"),
        ("いえにかえる", "家に帰る"),
        ("ばっちりです", "ばっちりです"),
        ("もしかしてあれのことですか", "もしかしてあれのことですか"),
        ("とりあつかいてんをさがす", "取扱店を探す"),
        ("とりあつかいちゅうい", "取扱注意"),
        ("きみつじょうほうのとりあつかい", "機密情報の取り扱い"),
        ("あめがふるそうです", "雨が降るそうです"),
        ("ふるそうなほん", "古そうな本"),
        ("めがねをかけてるひと", "メガネをかけてる人"),
        ("めがねをつくった", "眼鏡を作った"),
        ("ほんだのくるまをかう", "ホンダの車を買う"),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_homophones_keep_their_meaning_through_commit() {
    // Keep a competing meaning next to each positive case. Exercise both
    // selection and commit on a fresh session without learned preferences.
    assert_initial_conversion_and_commit(&[
        (
            "げつようびのあさいちでおねがいします",
            "月曜日の朝一でお願いします",
        ),
        ("あすのあさいちでさかなをかう", "明日の朝市で魚を買う"),
        ("せっていをかえたらなおった", "設定を変えたら直った"),
        ("くすりをかえたらなおりました", "薬を変えたら治りました"),
        (
            "きのうはありがとうございました",
            "昨日はありがとうございました",
        ),
        ("きのうはとてもさむかった", "昨日はとても寒かった"),
        ("このきのうはとてもべんりです", "この機能はとても便利です"),
        ("きのうはどうさしていますか", "機能は動作していますか"),
        (
            "きしゃのごはってんをこころよりおいのりいたします",
            "貴社のご発展を心よりお祈りいたします",
        ),
        ("きしゃのしつもんにこたえる", "記者の質問に答える"),
        ("けいしょうよりもいじょうをつかう", "継承よりも委譲を使う"),
        ("つうしんのいじょうをけんちする", "通信の異常を検知する"),
        ("はっせいひんどはひくいがしんこく", "発生頻度は低いが深刻"),
        ("しょとくはひくいがしんこくする", "所得は低いが申告する"),
        ("にちようびはれならいこう", "日曜日晴れなら行こう"),
        ("こんやならいこうできる", "今夜なら移行できる"),
        ("かのじょになんどもいって", "彼女に何度も言って"),
        ("きょうとになんどもいっている", "京都に何度も行っている"),
        ("かぎをかけたのにあいていた", "鍵をかけたのに開いていた"),
        ("となりのせきがあいてる", "隣の席が空いてる"),
        (
            "きょうのあさにじしんがありました",
            "今日の朝に地震がありました",
        ),
        ("りょうりにじしんがありました", "料理に自信がありました"),
        ("しりょうをもらってかえる", "資料をもらって帰る"),
        (
            "せっていはきょかをもらってかえる",
            "設定は許可をもらって変える",
        ),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_spoken_counts_and_phrase_boundaries_survive_commit() {
    assert_initial_conversion_and_commit(&[
        ("みっつめのしつもん", "三つ目の質問"),
        ("3つめのしつもん", "3つ目の質問"),
        ("れいをみっつほどあげる", "例を三つほど挙げる"),
        ("ふたつのもんだい", "二つの問題"),
        ("2つのもんだい", "2つの問題"),
        ("よじごろにあいましょう", "四時ごろに会いましょう"),
        ("よじごろにつきます", "四時ごろに着きます"),
        ("じゅうよじごろ", "十四時ごろ"),
        ("にじゅうよじごろ", "二十四時ごろ"),
        ("4じごろにかえります", "4時ごろに帰ります"),
        ("きげんはらいねんさんがつまでです", "期限は来年三月までです"),
        ("らいねん3がつまで", "来年3月まで"),
        ("さんがつのよてい", "3月の予定"),
        ("いっかいりばーとしました", "一回リバートしました"),
        ("いっかいりせっとします", "一回リセットします"),
        ("いっかいだけ", "1回だけ"),
        ("りばーとれいくのちがい", "リバーとレイクの違い"),
        ("へんこうをりばーとする", "変更をリバートする"),
        ("1かいりばーとします", "1回リバートします"),
        ("どらいばーとけーぶる", "ドライバーとケーブル"),
        (
            "はじめましてよろしくおねがいします",
            "初めましてよろしくお願いします",
        ),
        (
            "うけつけたんとうのものでございます",
            "受付担当の者でございます",
        ),
        ("たんとうのものにかわります", "担当の者に代わります"),
        ("かいぎをはじめまして", "会議を始めまして"),
        (
            "こちらはわたしのものでございます",
            "こちらは私のものでございます",
        ),
        (
            "ちかくのほんやによってからかえる",
            "近くの本屋に寄ってから帰る",
        ),
        ("ばしょによってかわる", "場所によって変わる"),
        ("じょうきょうによってかえる", "状況によって変える"),
        (
            "かくにんしてからせっていをかえる",
            "確認してから設定を変える",
        ),
        ("いちにちさんかいくすりをのむ", "一日三回薬を飲む"),
        ("まいあさはをみがく", "毎朝歯を磨く"),
        ("いちにちにかいはをみがく", "一日二回歯を磨く"),
        ("いちにちにかいぎがある", "1日に会議がある"),
        ("1にち3かいはをみがく", "1日3回歯を磨く"),
        ("うでをみがく", "腕を磨く"),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_context_clues_and_competing_meanings_survive_commit() {
    assert_initial_conversion_and_commit(&[
        ("げんこうのこうせいをいらいする", "原稿の校正を依頼する"),
        (
            "しせつのりようりょうをせいきゅうする",
            "施設の利用料を請求する",
        ),
        ("あしをはやめる", "足を速める"),
        (
            "えきから3つめのかどにみせがある",
            "駅から3つ目の角に店がある",
        ),
        ("そつぎょういらいのさいかいだった", "卒業以来の再会だった"),
        ("かべにいろをぬる", "壁に色を塗る"),
        (
            "けんしゅうごにだいきんをしはらいます",
            "検収後に代金を支払います",
        ),
        (
            "けんしゅうごにせいきゅうしょをはっこうします",
            "検収後に請求書を発行します",
        ),
        (
            "せいかぶつのけんしゅうをおねがいします",
            "成果物の検収をお願いします",
        ),
        (
            "けんしゅうごにじゅこうりょうをしはらいます",
            "研修後に受講料を支払います",
        ),
        (
            "しゃいんけんしゅうごにしはらいをおこないます",
            "社員研修後に支払いを行います",
        ),
        (
            "ごじをなおすためにぶんしょうをこうせいする",
            "誤字を直すために文章を校正する",
        ),
        (
            "いんさつまえにぶんしょうをこうせいする",
            "印刷前に文章を校正する",
        ),
        (
            "ぶんしょうをこうせいしてだつじをなおす",
            "文章を校正して脱字を直す",
        ),
        ("げらをこうせいする", "ゲラを校正する"),
        ("ぶんしょうをこうせいするだんらく", "文章を構成する段落"),
        ("ぶんしょうをこうせいするようそ", "文章を構成する要素"),
        (
            "きしょうてんけつでぶんしょうをこうせいする",
            "起承転結で文章を構成する",
        ),
        (
            "しすてむのこうせいをへんこうする",
            "システムの構成を変更する",
        ),
        (
            "さーびすのりようりょうをしはらう",
            "サービスの利用料を支払う",
        ),
        (
            "さーびすのりようりょうが100えんやすくなった",
            "サービスの利用料が100円安くなった",
        ),
        ("げつがくのりようりょうがかわった", "月額の利用料が変わった"),
        (
            "さーびすのりようりょうをけいそくする",
            "サービスの利用量を計測する",
        ),
        (
            "さーびすのりようりょうにおうじてかきんする",
            "サービスの利用量に応じて課金する",
        ),
        (
            "つうしんでーたのりようりょうがかわった",
            "通信データの利用量が変わった",
        ),
        (
            "ひとりでさきにいっちゃあぶないよ",
            "一人で先に行っちゃ危ないよ",
        ),
        (
            "こたえをさきにいっちゃだめだよ",
            "答えを先に言っちゃだめだよ",
        ),
        ("けつまつをさきにいっちゃった", "結末を先に言っちゃった"),
        (
            "きのうはえきにいったのにかれはいなかった",
            "昨日は駅に行ったのに彼はいなかった",
        ),
        (
            "きのうはあいにいったのにいなかった",
            "昨日は会いに行ったのにいなかった",
        ),
        (
            "きのうへやにはいったのにだれもいなかった",
            "昨日部屋に入ったのに誰もいなかった",
        ),
        ("きのうはいったばかりのしんじん", "昨日入ったばかりの新人"),
        (
            "あるいてかえるところをともだちにみられた",
            "歩いて帰るところを友達に見られた",
        ),
        (
            "せっていをかえるところをみられた",
            "設定を変えるところを見られた",
        ),
        (
            "むりにつづけずばあいによってはやめる",
            "無理に続けず場合によってはやめる",
        ),
        (
            "しゅっぱつじこくをばあいによってはやめる",
            "出発時刻を場合によって早める",
        ),
        ("3つめのかどをみぎにまがる", "3つ目の角を右に曲がる"),
        (
            "2つめのかどをひだりにまがってください",
            "2つ目の角を左に曲がってください",
        ),
        ("つぎのかどをまがってすぐです", "次の角を曲がってすぐです"),
        ("つくえのかどにひざをぶつけた", "机の角に膝をぶつけた"),
        ("げんかんにかどまつをかざる", "玄関に門松を飾る"),
        ("おんしとの10ねんぶりのさいかい", "恩師との10年ぶりの再会"),
        ("きゅうゆうとの5ねんぶりのさいかい", "旧友との5年ぶりの再会"),
        (
            "10ねんぶりのさいかいでだきあった",
            "10年ぶりの再会で抱き合った",
        ),
        (
            "まつりは10ねんぶりのさいかいです",
            "祭りは10年ぶりの再開です",
        ),
        ("ろせんの10ねんぶりのさいかい", "路線の10年ぶりの再開"),
        ("そくどがはやいでんしゃにのる", "速度が速い電車に乗る"),
        (
            "じそく200きろではしるはやいでんしゃ",
            "時速200キロで走る速い電車",
        ),
        (
            "いつもより1ぽんはやいでんしゃにのる",
            "いつもより1本早い電車に乗る",
        ),
        (
            "しゅっぱつじこくがはやいでんしゃをえらぶ",
            "出発時刻が早い電車を選ぶ",
        ),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_other_interpretations_remain_on_the_first_page() {
    // The two readings of 昨日はいった must both preserve the trailing
    // いなかった, even though the current corpus expectation omits it.
    let conversion = open_conversion();
    for (reading, first, second) in [
        (
            "けんしゅうごにしはらいをおこないます",
            "研修後に支払いを行います",
            "検収後に支払いを行います",
        ),
        (
            "ぬるぽいんたのさんしょう",
            "ナルポインタの参照",
            "ヌルポインタの参照",
        ),
        (
            "さきにいっちゃだめだよ",
            "先に言っちゃだめだよ",
            "先に行っちゃだめだよ",
        ),
        (
            "きのうはいったのにいなかった",
            "昨日入ったのにいなかった",
            "昨日は行ったのにいなかった",
        ),
        (
            "かえるところをみられた",
            "変えるところを見られた",
            "帰るところを見られた",
        ),
        (
            "ばあいによってはやめる",
            "場合によって早める",
            "場合によってはやめる",
        ),
        ("3つめのかど", "3つ目の門", "3つ目の角"),
        ("10ねんぶりのさいかい", "10年ぶりの再開", "10年ぶりの再会"),
        ("はやいでんしゃにのる", "早い電車に乗る", "速い電車に乗る"),
        (
            "ぶんしょうをこうせいする",
            "文章を構成する",
            "文章を校正する",
        ),
        (
            "さーびすのりようりょうがかわった",
            "サービスの利用量が変わった",
            "サービスの利用料が変わった",
        ),
    ] {
        conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                for alternative in [first, second] {
                    assert!(
                        candidates.iter().take(9).any(|c| c.text() == alternative),
                        "{reading} missing {alternative} in the first nine candidates"
                    );
                }
            })
            .expect("ordinary conversion");
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_loanword_aliases_keep_direct_spellings_and_compounds() {
    assert_initial_conversion_and_commit(&[
        ("でぃぺんでんしーをついかする", "ディペンデンシーを追加する"),
        (
            "でぃぺんでんしーのばーじょん",
            "ディペンデンシーのバージョン",
        ),
        (
            "ぱっけーじのでぃぺんでんしー",
            "パッケージのディペンデンシー",
        ),
        ("でぃぺんでんしーぐらふをひらく", "Dependency graphを開く"),
        ("いっしゅーでぃぺんでんしー", "Issue dependency"),
        ("じょぶでぃぺんでんしー", "Job dependency"),
        ("ぬるちぇっくをする", "ナルチェックをする"),
        ("かべにいろをぬる", "壁に色を塗る"),
    ]);
    for (reading, top, alias) in [
        ("でぃぺんでんしー", "ディペンデンシー", "dependency"),
        (
            "でぃぺんでんしーをこうしんする",
            "ディペンデンシーを更新する",
            "dependencyを更新する",
        ),
        ("ぬるぽいんた", "ナルポインタ", "ヌルポインタ"),
        ("ぬるぽいんた", "ナルポインタ", "nullポインタ"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(candidates[0], top, "{reading}");
        assert!(
            candidates.iter().take(9).any(|c| c == alias),
            "{reading} missing {alias}"
        );
    }
    assert_eq!(top_text("dependency"), "dependency");
    assert_eq!(top_text("dependencyをこうしんする"), "dependencyを更新する");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_technical_aliases_reach_prediction() {
    for (reading, expected) in [
        ("でぃぺんでんしー", "ディペンデンシー"),
        ("でぃぺんでんしー", "dependency"),
        ("ぬるぽいんた", "ヌルポインタ"),
        ("ぬるぽいんた", "ナルポインタ"),
    ] {
        assert!(
            prediction_surfaces(reading, 0)
                .iter()
                .take(9)
                .any(|c| c == expected),
            "{reading} missing {expected} in the first nine predictions"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_537_yesterday_needs_a_destination_or_visit_clue() {
    assert_initial_conversion_and_commit(&[
        (
            "きのうはかいしゃにいったのにだれもいなかった",
            "昨日は会社に行ったのに誰もいなかった",
        ),
        (
            "きのうはむかえにいったのにいなかった",
            "昨日は迎えに行ったのにいなかった",
        ),
        (
            "きのうはやくそくのばしょにいったのにいなかった",
            "昨日は約束の場所に行ったのにいなかった",
        ),
        (
            "きのうきょうしつにはいったのにだれもいなかった",
            "昨日教室に入ったのに誰もいなかった",
        ),
        (
            "きのうはいったよやくをかくにんする",
            "昨日入った予約を確認する",
        ),
        ("きのうはいったみせはやすかった", "昨日入った店は安かった"),
        ("きのうはゆうこうです", "機能は有効です"),
    ]);
}

fn assert_initial_conversion_and_commit(cases: &[(&str, &str)]) {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for &(reading, expected) in cases {
        let mut dispatcher = Dispatcher::new_with_configuration(
            Arc::clone(&conversion),
            Arc::new(LearningService::memory()),
            Preferences {
                input_method: InputMethod::Kana,
                ..Preferences::default()
            },
        )
        .expect("configured dispatcher");
        let session = create_normal_session(&mut dispatcher, "quality-regression.exe");
        for ch in reading.chars() {
            send_key(&mut dispatcher, session, char_key(ch));
        }
        let converted = send_key(&mut dispatcher, session, space_key()).to_output();
        let committed = send_key(&mut dispatcher, session, enter_key()).to_output();
        let surface: String = converted
            .preedit
            .as_ref()
            .expect("converted preedit")
            .segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect();
        if surface != expected || committed.commit.as_deref() != Some(expected) {
            failures.push(format!(
                "{reading}: preedit={:?}, commit={:?}, expected={expected}",
                surface, committed.commit
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn history_audit_single_kanji_tails_are_selectable_and_committable() {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for reading in [
        "こう",
        "しょう",
        "みだり",
        "でかぐらむ",
        "でしぐらむ",
        "へくとぐらむ",
        "せんちぐらむ",
        "でかりっとる",
        "まいくろりっとる",
        "へくとりっとる",
        "せんちりっとる",
        "でかめーとる",
        "へくとめーとる",
    ] {
        let mut dispatcher = Dispatcher::new_with_configuration(
            Arc::clone(&conversion),
            Arc::new(LearningService::memory()),
            Preferences {
                input_method: InputMethod::Kana,
                ..Preferences::default()
            },
        )
        .unwrap();
        let session = create_normal_session(&mut dispatcher, "single-kanji-regression.exe");
        for ch in reading.chars() {
            send_key(&mut dispatcher, session, char_key(ch));
        }
        let converted = send_key(&mut dispatcher, session, space_key()).to_output();
        let list = converted.candidates.expect("single-kanji candidate list");
        let registered: Vec<_> = conversion.dictionary().single_kanji(reading).collect();
        assert!(!registered.is_empty());
        let missing: String = registered
            .iter()
            .filter(|ch| !list.items.iter().any(|item| item.text == ch.to_string()))
            .collect();
        if !missing.is_empty() {
            failures.push(format!("{reading}: missing {missing}"));
            continue;
        }
        let target = registered.last().unwrap().to_string();
        let index = list
            .items
            .iter()
            .position(|item| item.text == target)
            .unwrap();
        // Renderer clicks refer to the displayed page, after navigating there.
        // The production server rejects intents for rows on other pages.
        for _ in 0..index / sakura_proto::CANDIDATE_PAGE_SIZE {
            send_key(
                &mut dispatcher,
                session,
                KeyInput {
                    code: KeyCode::PageDown,
                    ..enter_key()
                },
            );
        }
        let mut committed = OutputBuf::new();
        assert!(matches!(
            dispatcher.dispatch(
                &Request::CommitCandidate {
                    session,
                    revision: 0,
                    candidate_index: index as u16,
                },
                &mut committed
            ),
            Reply::Output
        ));
        assert_eq!(
            committed.to_output().commit.as_deref(),
            Some(target.as_str()),
            "{reading}"
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn history_audit_romaji_and_explicit_homophone_choices_remain_usable() {
    for (romaji, expected) in [
        ("mitainakannji", "みたいな感じ"),
        ("nedannitirannmotyoudai", "値段一覧も頂戴"),
        ("tagengohannei", "多言語反映"),
    ] {
        let mut dispatcher = open_dispatcher_with_input_method(InputMethod::Romaji);
        let session = create_normal_session(&mut dispatcher, "romaji-regression.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, romaji),
            expected,
            "{romaji}"
        );
    }
    for (romaji, alternate) in [("kannji", "漢字"), ("tyoudai", "長大"), ("ne", "値")] {
        let mut dispatcher = open_dispatcher_with_input_method(InputMethod::Romaji);
        let session = create_normal_session(&mut dispatcher, "homophone-regression.exe");
        assert_eq!(
            commit_named_converted_romaji(&mut dispatcher, session, romaji, alternate),
            alternate
        );
        // A deliberate choice continues to outrank the default on repetition.
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, romaji),
            alternate
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_83_shipped_path_uses_a_costed_typed_frontier() {
    let conversion = open_conversion();
    let prefix_right = conversion
        .with_candidates("こうりょ", ConversionOptions::default(), |candidates| {
            candidates
                .iter()
                .find(|candidate| candidate.text() == "考慮")
                .and_then(|candidate| candidate.segments().last())
                .map(|segment| segment.right_id)
                .expect("考慮 terminal right ID")
        })
        .expect("prefix conversion");
    let (tail_right, tail_prefix_cost) = conversion
        .with_candidates(
            "もれ",
            ConversionOptions {
                initial_right_id: prefix_right,
                ..ConversionOptions::default()
            },
            |candidates| {
                let tail = candidates
                    .iter()
                    .find(|candidate| candidate.text() == "漏れ")
                    .expect("tail");
                (
                    tail.segments().last().expect("tail segment").right_id,
                    conversion
                        .cross_commit_prefix_cost(tail)
                        .expect("one-edge system tail"),
                )
            },
        )
        .expect("tail conversion");
    assert!(tail_prefix_cost > 0);
    conversion
        .with_conversion_input_bridge_hints(
            ConversionInput::ordinary("ないか"),
            ConversionOptions {
                initial_right_id: tail_right,
                ..ConversionOptions::default()
            },
            &[],
            Some(CrossCommitBridge {
                tail_reading: "もれ",
                tail_surface: "漏れ",
                prefix_right_id: RightContextId::new(prefix_right),
                prefix_cost: tail_prefix_cost,
            }),
            |candidates, diagnostics| {
                let surfaces = candidates
                    .iter()
                    .map(|candidate| candidate.text())
                    .collect::<Vec<_>>();
                let plain = surfaces
                    .iter()
                    .position(|surface| *surface == "ないか")
                    .unwrap();
                let negative = surfaces
                    .iter()
                    .position(|surface| *surface == "無いか")
                    .unwrap();
                let clinic = surfaces
                    .iter()
                    .position(|surface| *surface == "内科")
                    .unwrap();
                assert!(plain < negative && negative < clinic, "{surfaces:?}");
                // A newer shipped dictionary may also carry legitimate
                // cross-boundary lexical edges (v1.0.36 exposes six here).
                // The frontier and its resulting order are the contract;
                // absence of additional lexical evidence is not.
                assert!(diagnostics.cross_commit_bridge_frontier_paths > 0);
                assert!(diagnostics.cross_commit_bridge_candidates_rescored >= 2);
            },
        )
        .expect("bridged conversion");
}

#[test]
#[ignore = "release-only Issue #83 full-conversion percentile benchmark"]
fn issue_83_cross_commit_bridge_release_percentiles() {
    if cfg!(debug_assertions) {
        panic!("timing evidence must be collected with --release");
    }
    const WARMUP: usize = 500;
    const SAMPLES: usize = 5_000;
    const BUDGET: Duration = Duration::from_millis(20);

    let conversion = open_conversion();
    let prefix_right = conversion
        .with_candidates("こうりょ", ConversionOptions::default(), |candidates| {
            candidates
                .iter()
                .find(|candidate| candidate.text() == "考慮")
                .and_then(|candidate| candidate.segments().last())
                .map(|segment| segment.right_id)
                .expect("考慮 terminal right ID")
        })
        .expect("prefix conversion");
    let (tail_right, tail_prefix_cost) = conversion
        .with_candidates(
            "もれ",
            ConversionOptions {
                initial_right_id: prefix_right,
                ..ConversionOptions::default()
            },
            |candidates| {
                let tail = candidates
                    .iter()
                    .find(|candidate| candidate.text() == "漏れ")
                    .expect("tail");
                (
                    tail.segments().last().expect("tail segment").right_id,
                    conversion
                        .cross_commit_prefix_cost(tail)
                        .expect("one-edge system tail"),
                )
            },
        )
        .expect("tail conversion");
    let target_options = ConversionOptions {
        initial_right_id: tail_right,
        ..ConversionOptions::default()
    };
    let target_bridge = CrossCommitBridge {
        tail_reading: "もれ",
        tail_surface: "漏れ",
        prefix_right_id: RightContextId::new(prefix_right),
        prefix_cost: tail_prefix_cost,
    };

    let max_tail = "あ".repeat(MAX_CROSS_COMMIT_TAIL_BYTES / "あ".len());
    let max_current = "あ".repeat(MAX_CROSS_COMMIT_CURRENT_BYTES / "あ".len());
    assert_eq!(max_tail.len(), MAX_CROSS_COMMIT_TAIL_BYTES);
    assert_eq!(max_current.len(), MAX_CROSS_COMMIT_CURRENT_BYTES);
    let max_bridge = CrossCommitBridge {
        tail_reading: &max_tail,
        tail_surface: &max_tail,
        prefix_right_id: RightContextId::new(0),
        prefix_cost: 0,
    };

    for _ in 0..WARMUP {
        run_timed_conversion(&conversion, "ないか", target_options, None);
        run_timed_conversion(&conversion, "ないか", target_options, Some(target_bridge));
        run_timed_conversion(
            &conversion,
            &max_current,
            ConversionOptions::default(),
            Some(max_bridge),
        );
    }

    let mut absent = Vec::with_capacity(SAMPLES);
    let mut present = Vec::with_capacity(SAMPLES);
    let mut incremental = Vec::with_capacity(SAMPLES);
    let mut maximum = Vec::with_capacity(SAMPLES);
    for index in 0..SAMPLES {
        let (without, with) = if index % 2 == 0 {
            (
                run_timed_conversion(&conversion, "ないか", target_options, None),
                run_timed_conversion(&conversion, "ないか", target_options, Some(target_bridge)),
            )
        } else {
            let with =
                run_timed_conversion(&conversion, "ないか", target_options, Some(target_bridge));
            let without = run_timed_conversion(&conversion, "ないか", target_options, None);
            (without, with)
        };
        absent.push(without);
        present.push(with);
        incremental.push(with.saturating_sub(without));
        maximum.push(run_timed_conversion(
            &conversion,
            &max_current,
            ConversionOptions::default(),
            Some(max_bridge),
        ));
    }

    let absent_report = percentiles(&mut absent);
    let present_report = percentiles(&mut present);
    let incremental_report = percentiles(&mut incremental);
    let maximum_report = percentiles(&mut maximum);
    println!(
        "Issue #83 release benchmark ({SAMPLES} samples after {WARMUP} warmups):\n\
         current-only full conversion: {absent_report}\n\
         target bridge full conversion: {present_report}\n\
         paired bridge increment proxy: {incremental_report}\n\
         max 48-byte tail + 96-byte current full conversion: {maximum_report}"
    );
    assert!(
        present_report.p99 < BUDGET,
        "target bridge p99 {:?} exceeds {BUDGET:?}",
        present_report.p99
    );
    assert!(
        maximum_report.p99 < BUDGET,
        "maximum-bound bridge p99 {:?} exceeds {BUDGET:?}",
        maximum_report.p99
    );
}

fn run_timed_conversion(
    conversion: &sakura_engine::dictionary::ConversionService,
    reading: &str,
    options: ConversionOptions,
    bridge: Option<CrossCommitBridge<'_>>,
) -> Duration {
    let start = Instant::now();
    conversion
        .with_conversion_input_bridge_hints(
            ConversionInput::ordinary(reading),
            options,
            &[],
            bridge,
            |candidates, diagnostics| {
                std::hint::black_box((
                    candidates.first().map(|candidate| candidate.cost),
                    diagnostics.cross_commit_bridge_candidates_examined,
                ));
            },
        )
        .expect("benchmark conversion");
    start.elapsed()
}

#[derive(Clone, Copy)]
struct PercentileReport {
    p50: Duration,
    p99: Duration,
    max: Duration,
}

impl std::fmt::Display for PercentileReport {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "p50={:.3}ms p99={:.3}ms max={:.3}ms",
            self.p50.as_secs_f64() * 1_000.0,
            self.p99.as_secs_f64() * 1_000.0,
            self.max.as_secs_f64() * 1_000.0
        )
    }
}

fn percentiles(samples: &mut [Duration]) -> PercentileReport {
    samples.sort_unstable();
    PercentileReport {
        p50: samples[samples.len() / 2],
        p99: samples[samples.len() * 99 / 100],
        max: samples[samples.len() - 1],
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn committed_kouryo_more_makes_naika_continue_as_a_grammar_phrase() {
    let mut dispatcher = open_dispatcher();
    let session = create_normal_session(&mut dispatcher, "issue-83-cross-commit.exe");

    let composed = type_romaji(&mut dispatcher, session, "kouryomore");
    let reading = composed
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();
    assert_eq!(reading, "こうりょもれ");

    let first_conversion = send_key(&mut dispatcher, session, space_key());
    let rendered = first_conversion
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();
    assert_eq!(
        rendered, "考慮漏れ",
        "the setup must commit the exact reported left context"
    );
    let committed = send_key(&mut dispatcher, session, enter_key());
    assert_eq!(committed.to_output().commit.as_deref(), Some("考慮漏れ"));

    let second_composed = type_romaji(&mut dispatcher, session, "naika");
    let second_reading = second_composed
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();
    assert_eq!(second_reading, "ないか");

    let second_conversion = send_key(&mut dispatcher, session, space_key());
    let candidates = candidate_surfaces(&second_conversion);
    let plain = candidates
        .iter()
        .position(|surface| surface == "ないか")
        .unwrap_or_else(|| panic!("ないか disappeared: {candidates:?}"));
    let negative = candidates
        .iter()
        .position(|surface| surface == "無いか")
        .unwrap_or_else(|| panic!("無いか disappeared: {candidates:?}"));
    let clinic = candidates
        .iter()
        .position(|surface| surface == "内科")
        .unwrap_or_else(|| panic!("内科 disappeared: {candidates:?}"));
    assert!(
        plain < clinic && negative < clinic,
        "考慮漏れ + ないか must prefer grammatical continuations over 内科: {candidates:?}"
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_84_recent_cached_naika_selection_cannot_override_kouryo_more_context() {
    let mut dispatcher = open_dispatcher();
    let session = create_normal_session(&mut dispatcher, "issue-84-reproduction.exe");

    assert_eq!(
        commit_converted_romaji(&mut dispatcher, session, "kyouha"),
        "今日は"
    );
    assert_eq!(
        commit_named_converted_romaji(&mut dispatcher, session, "naika", "内科"),
        "内科",
        "setup must reproduce the user's explicit homophone selection"
    );
    assert_eq!(
        commit_converted_romaji(&mut dispatcher, session, "kouryomore"),
        "考慮漏れ"
    );

    type_romaji(&mut dispatcher, session, "naika");
    let converted = send_key(&mut dispatcher, session, space_key());
    let selected = converted
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.as_str())
                .collect::<String>()
        })
        .unwrap_or_default();
    let candidates = candidate_surfaces(&converted);
    let clinic = candidates
        .iter()
        .position(|surface| surface == "内科")
        .expect("内科 control candidate");
    let grammatical = candidates
        .iter()
        .position(|surface| surface == "ないか" || surface == "無いか")
        .expect("grammatical continuation");

    assert_ne!(selected, "内科", "cached selection leaked across context");
    assert!(
        grammatical < clinic,
        "bridge-supported continuation must outrank cached 内科: {candidates:?}"
    );
}

/// Issue #335: several verbs share one reading (閉める / 占める, 降る / 振る,
/// 呼ぶ / 読む, 起きる / 置く, 切れる / 着れる, 空く / 開く, 着く / 付く), and no
/// word price can choose between them, because the right spelling depends on the
/// noun before the particle. `data/verb-collocation-edges.tsv` prices the whole
/// noun + particle + verb form as one edge, so the spelling follows its noun.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_335_verb_homophones_follow_the_preceding_noun() {
    for (reading, expected) in [
        ("さむかったらまどをしめてね", "寒かったら窓を閉めてね"),
        ("あめがふったらいえにいる", "雨が降ったら家にいる"),
        ("もんだいがおきました", "問題が起きました"),
        ("かれをよんできてくれる", "彼を呼んできてくれる"),
        ("ざいこがきれておりますので", "在庫が切れておりますので"),
        ("あめがふるかもしれない", "雨が降るかもしれない"),
        ("せきがあく", "席が空く"),
        ("えきにつく", "駅に着く"),
        // Contracted te forms connect through their auxiliary's right id
        // (#334); their compound edges must carry that id, or the single
        // generated form wins over the て edge plus the auxiliary.
        ("まどをしめてる", "窓を閉めてる"),
        ("かれをよんでいる", "彼を呼んでいる"),
    ] {
        assert_eq!(
            top_text(reading),
            expected,
            "{reading}: the verb must follow its noun"
        );
    }
    // Controls: these already converted correctly and must keep doing so.
    for (reading, expected) in [
        (
            "もくようびのごごはあいてますか",
            "木曜日の午後は空いてますか",
        ),
        ("あめがふった", "雨が降った"),
    ] {
        assert_eq!(top_text(reading), expected, "{reading}: control row moved");
    }
}

fn issue_335_right_key() -> KeyInput {
    KeyInput {
        code: KeyCode::Right,
        ch: None,
        modifiers: Modifiers::NONE,
        repeat: false,
        test_only: false,
    }
}

/// The preedit segments of a conversion output, each with whether it is the
/// focused segment.
fn issue_335_segments(out: &OutputBuf) -> Vec<(String, bool)> {
    out.to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| {
                    (
                        segment.text.clone(),
                        segment.underline == sakura_proto::UnderlineKind::Focused,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn issue_335_whole(segments: &[(String, bool)]) -> String {
    segments.iter().map(|(text, _)| text.as_str()).collect()
}

/// Types `romaji`, converts, and returns the whole converted text.
fn issue_335_top_text(dispatcher: &mut Dispatcher, session: SessionId, romaji: &str) -> String {
    type_romaji(dispatcher, session, romaji);
    issue_335_whole(&issue_335_segments(&send_key(
        dispatcher,
        session,
        space_key(),
    )))
}

/// Types `romaji`, converts, then for each segment in turn presses Space until
/// the focused segment matches `wanted` at its offset and Right to move on, and
/// finally commits the whole composition with Enter. Returns the commit.
///
/// Keys are used because `CommitCandidate` commits the whole composition with
/// only the focused segment replaced, so it cannot build a spelling that the
/// first conversion splits across segments.
fn issue_335_commit_whole_text(
    dispatcher: &mut Dispatcher,
    session: SessionId,
    romaji: &str,
    wanted: &str,
) -> String {
    type_romaji(dispatcher, session, romaji);
    let mut segments = issue_335_segments(&send_key(dispatcher, session, space_key()));
    for _ in 0..64 {
        let focused = segments
            .iter()
            .position(|(_, focused)| *focused)
            .or_else(|| (segments.len() == 1).then_some(0))
            .unwrap_or_else(|| panic!("{romaji}: no focused segment in {segments:?}"));
        let before = issue_335_whole(&segments[..focused]);
        assert!(
            wanted.starts_with(&before),
            "{romaji}: fixed segments {segments:?} already differ from {wanted:?}"
        );
        if wanted[before.len()..].starts_with(segments[focused].0.as_str()) {
            if focused + 1 == segments.len() {
                break;
            }
            segments = issue_335_segments(&send_key(dispatcher, session, issue_335_right_key()));
        } else {
            segments = issue_335_segments(&send_key(dispatcher, session, space_key()));
        }
    }
    assert_eq!(
        issue_335_whole(&segments),
        wanted,
        "{romaji}: the keys could not compose the wanted text: {segments:?}"
    );
    send_key(dispatcher, session, enter_key())
        .to_output()
        .commit
        .unwrap_or_default()
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_uses_a_visible_unit_or_an_edited_stem_only_in_place() {
    let service = open_conversion();
    // Supply the initial amount as one commit. The counter reading
    // itself has no registration and the new session has no learning.
    service.replace_user_dictionary(
        sakura_core::UserDictionary::parse_tsv(
            "reading\tsurface\tpos\tcomment\nふろあ\t3階\tnoun\tfixture\n",
        )
        .unwrap(),
    );
    let mut dispatcher =
        Dispatcher::new_with_services(service, Arc::new(LearningService::memory())).unwrap();
    let range = create_normal_session(&mut dispatcher, "range.exe");
    assert_eq!(
        commit_named_converted_romaji(&mut dispatcher, range, "furoa", "3階"),
        "3階"
    );
    for literal in ["/", "5"] {
        type_romaji(&mut dispatcher, range, literal);
        send_key(
            &mut dispatcher,
            range,
            KeyInput {
                code: KeyCode::F10,
                ..enter_key()
            },
        );
        assert_eq!(
            send_key(&mut dispatcher, range, enter_key()).commit_text(),
            Some(literal)
        );
    }
    assert_eq!(commit_converted_romaji(&mut dispatcher, range, "kai"), "階");
    send_key(&mut dispatcher, range, issue_335_right_key());
    assert_eq!(issue_335_top_text(&mut dispatcher, range, "kai"), "回");

    let edit = create_normal_session(&mut dispatcher, "edit.exe");
    // Use a suffix with a different standalone default. The isolated
    // reading ご now selects 語 itself, so it cannot detect a cache leak.
    type_romaji(&mut dispatcher, edit, "raifu");
    send_key(
        &mut dispatcher,
        edit,
        KeyInput {
            code: KeyCode::F7,
            ..enter_key()
        },
    );
    assert_eq!(
        send_key(&mut dispatcher, edit, enter_key()).commit_text(),
        Some("ライフ")
    );
    send_key(
        &mut dispatcher,
        edit,
        KeyInput {
            code: KeyCode::Backspace,
            ..enter_key()
        },
    );
    assert_eq!(commit_converted_romaji(&mut dispatcher, edit, "fu"), "付");
    send_key(&mut dispatcher, edit, issue_335_right_key());
    assert_eq!(issue_335_top_text(&mut dispatcher, edit, "fu"), "不");
    let fresh = create_normal_session(&mut dispatcher, "fresh.exe");
    type_romaji(&mut dispatcher, fresh, "eigo");
    send_key(
        &mut dispatcher,
        fresh,
        KeyInput {
            code: KeyCode::F7,
            ..enter_key()
        },
    );
    assert_eq!(
        send_key(&mut dispatcher, fresh, enter_key()).commit_text(),
        Some("エイゴ")
    );
    send_key(
        &mut dispatcher,
        fresh,
        KeyInput {
            code: KeyCode::Backspace,
            ..enter_key()
        },
    );
    assert_eq!(commit_converted_romaji(&mut dispatcher, fresh, "go"), "語");
    send_key(&mut dispatcher, fresh, issue_335_right_key());
    assert_eq!(issue_335_top_text(&mut dispatcher, fresh, "go"), "語");
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_distinguishes_stems_names_and_independent_characters() {
    let service = open_conversion();
    for (reading, raw, chosen) in [
        ("きたの", "きたの", "北野"),
        ("やなせ", "やなせ", "柳瀬"),
        ("おがみ", "拝み", "尾上"),
        ("かかり", "かかり", "係"),
        ("つき", "つき", "月"),
        ("らん", "ラン", "欄"),
        ("え", "得", "絵"),
        ("ご", "ご", "語"),
    ] {
        let (mut dispatcher, session, shown) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
        let page = candidate_surfaces(&shown);
        assert_eq!(page[0], raw, "{reading} raw");
        assert!(page.iter().any(|text| text == chosen), "{reading}");
        assert_eq!(shown.preedit_text(), chosen, "{reading} Space");
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(chosen)
        );
        if raw != reading {
            assert_learned_alternative(&service, reading, raw);
        }
    }
    assert_initial_conversion_and_commit(&[
        ("さくら", "桜"),
        ("かんだ", "噛んだ"),
        ("ほった", "掘った"),
        ("ねこ", "猫"),
        ("かみ", "髪"),
        ("きょう", "今日"),
    ]);
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_uses_the_head_before_a_particle_and_the_edited_number() {
    let service = open_conversion();
    for (before, before_text, reading, wanted) in [
        ("jikannga", "時間が", "dekinai", "出来ない"),
        ("jikannha", "時間は", "nai", "無い"),
        ("jikannmo", "時間も", "iiyo", "良いよ"),
    ] {
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), Arc::new(LearningService::memory()))
                .unwrap();
        let session = create_normal_session(&mut dispatcher, "predicate.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, before),
            before_text
        );
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, reading),
            wanted,
            "{reading}"
        );
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(wanted)
        );
    }
    let mut dispatcher =
        Dispatcher::new_with_services(service, Arc::new(LearningService::memory())).unwrap();
    let session = create_normal_session(&mut dispatcher, "number.exe");
    type_romaji(&mut dispatcher, session, "3-");
    send_key(
        &mut dispatcher,
        session,
        KeyInput {
            code: KeyCode::F10,
            ..enter_key()
        },
    );
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some("3-")
    );
    send_key(
        &mut dispatcher,
        session,
        KeyInput {
            code: KeyCode::Backspace,
            ..enter_key()
        },
    );
    assert_eq!(
        commit_converted_romaji(&mut dispatcher, session, "kyou"),
        "強"
    );
    send_key(&mut dispatcher, session, issue_335_right_key());
    assert_eq!(issue_335_top_text(&mut dispatcher, session, "kyou"), "今日");
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_on_an_erased_name_keeps_the_shape_of_the_spelling() {
    let service = open_conversion();
    let reading = "うきた";
    let (mut dispatcher, session, shown) =
        start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
    assert_eq!(shown.preedit_text(), "宇喜多");
    send_key(&mut dispatcher, session, enter_key());
    for _ in 0..3 {
        send_key(
            &mut dispatcher,
            session,
            KeyInput {
                code: KeyCode::Backspace,
                ..enter_key()
            },
        );
    }
    for ch in reading.chars() {
        send_key(&mut dispatcher, session, char_key(ch));
    }
    let shown = send_key(&mut dispatcher, session, space_key());
    assert_eq!(shown.preedit_text(), "宇喜田");
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some("宇喜田")
    );
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_keeps_conversational_kana_across_a_clause_boundary() {
    let service = open_conversion();
    for (head, confirmed, tail, expected) in [
        ("soreyori", "それより", "iinnda", "いいんだ"),
        ("soredemo", "それでも", "iinndakedo", "いいんだけど"),
        ("jikannga", "時間が", "dekinainara", "できないなら"),
        ("jikannga", "時間が", "dekitane", "出来たね"),
    ] {
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), Arc::new(LearningService::memory()))
                .unwrap();
        let session = create_normal_session(&mut dispatcher, "clause.exe");
        // The conjunction is confirmed literally. Space here also invokes
        // input repair for the head, unrelated to selection of the tail.
        if confirmed.chars().all(|c| matches!(c, 'ぁ'..='ゖ')) {
            type_romaji(&mut dispatcher, session, head);
            assert_eq!(
                send_key(&mut dispatcher, session, enter_key()).commit_text(),
                Some(confirmed)
            );
        } else {
            assert_eq!(
                commit_converted_romaji(&mut dispatcher, session, head),
                confirmed
            );
        }
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, tail),
            expected,
            "{confirmed}"
        );
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(expected)
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_completes_a_dictionary_word_without_changing_the_page() {
    let service = open_conversion();
    for (head, confirmed, tail, raw, wanted) in [
        ("kennkyuu", "研究", "sho", "書", "所"),
        ("keisatsu", "警察", "sho", "書", "署"),
        ("tosho", "図書", "kann", "感", "館"),
        ("shinnbunn", "新聞", "shi", "し", "紙"),
        ("jidou", "自動", "sha", "者", "車"),
        ("shuppann", "出版", "sha", "者", "社"),
        ("kuu", "空", "kou", "校", "港"),
        // Competing dictionary words exist. Do not guess 家 or 科.
        ("onngaku", "音楽", "ka", "化", "化"),
    ] {
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), Arc::new(LearningService::memory()))
                .unwrap();
        let session = create_normal_session(&mut dispatcher, "compound.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, head),
            confirmed
        );
        type_romaji(&mut dispatcher, session, tail);
        let shown = send_key(&mut dispatcher, session, space_key());
        assert_eq!(candidate_surfaces(&shown)[0], raw, "{confirmed}");
        assert_eq!(shown.preedit_text(), wanted, "{confirmed}");
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(wanted)
        );
        if tail == "sha" {
            send_key(&mut dispatcher, session, issue_335_right_key());
            assert_eq!(issue_335_top_text(&mut dispatcher, session, tail), "者");
        }
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_compound_respects_the_session_and_explicit_choice() {
    let service = open_conversion();
    for (association_enabled, learn, expected) in [
        (false, false, "書"),
        (true, false, "所"),
        (true, true, "書"),
    ] {
        let learning = Arc::new(LearningService::memory());
        if learn {
            let right = service
                .with_candidates("しょ", ConversionOptions::default(), |rows| {
                    rows.iter()
                        .find(|row| row.text() == "書")
                        .unwrap()
                        .segments()
                        .last()
                        .unwrap()
                        .right_id
                })
                .unwrap();
            learning.learn("しょ", "書", 0, right);
        }
        let mut dispatcher = Dispatcher::new_with_configuration(
            service.clone(),
            learning,
            Preferences {
                association_enabled,
                ..Preferences::default()
            },
        )
        .unwrap();
        let session = create_normal_session(&mut dispatcher, "compound.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, "kennkyuu"),
            "研究"
        );
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, "sho"),
            expected
        );
        let moved = send_key(&mut dispatcher, session, space_key());
        assert_ne!(moved.preedit_text(), expected);
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(moved.preedit_text())
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_interprets_a_suffix_after_a_literal_without_teaching_it() {
    let service = open_conversion();
    for (stem, transform, literal, suffix, expected, standalone) in [
        ("sa-ba-", KeyCode::F7, "サーバー", "gawa", "側", "側"),
        ("abc", KeyCode::F10, "abc", "sha", "社", "者"),
        ("api", KeyCode::F10, "api", "hou", "法", "法"),
    ] {
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), Arc::new(LearningService::memory()))
                .unwrap();
        let session = create_normal_session(&mut dispatcher, "literal.exe");
        type_romaji(&mut dispatcher, session, stem);
        send_key(
            &mut dispatcher,
            session,
            KeyInput {
                code: transform,
                ..enter_key()
            },
        );
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(literal)
        );
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, suffix),
            expected
        );
        send_key(&mut dispatcher, session, issue_335_right_key());
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, suffix),
            standalone
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_keeps_technical_nouns_after_an_it_commit() {
    let service = open_conversion();
    // A technical commit protects a technical default, but it should
    // still allow the challenger when the glossary favors that instead.
    for (input, expected) in [("kidou", "起動"), ("koutei", "工程"), ("taikei", "体系")] {
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), Arc::new(LearningService::memory()))
                .unwrap();
        let session = create_normal_session(&mut dispatcher, "technical.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, "kannsuu"),
            "関数"
        );
        // Clear the grammatical connection while retaining the recent IT ratio.
        send_key(&mut dispatcher, session, issue_335_right_key());
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, input),
            expected
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_uses_dictionary_evidence_before_learning_a_homophone() {
    let service = open_conversion();
    for (reading, original, wanted) in [
        ("せいど", "制度", "精度"),
        ("しかい", "視界", "司会"),
        ("ほしょう", "補償", "保証"),
        ("いし", "医師", "意思"),
        ("だい", "第", "台"),
        ("ばん", "番", "版"),
        ("かいふくやく", "回復役", "回復薬"),
        ("そくていき", "測定機", "測定器"),
        ("しゅぎょうちゅう", "修業中", "修行中"),
        ("きんせい", "近世", "金星"),
        ("きのう", "昨日", "機能"),
        ("じしん", "自身", "地震"),
        ("み", "見", "身"),
        ("ちょう", "超", "庁"),
        ("かみ", "上", "髪"),
        ("ぶん", "分", "文"),
        ("がいしゃ", "会社", "外車"),
        ("かいめん", "界面", "海面"),
        ("こうじょう", "向上", "工場"),
        ("たいき", "待機", "大気"),
        ("かんせつ", "間接", "関節"),
        ("かびん", "過敏", "花瓶"),
        ("がわ", "川", "側"),
        ("しっこう", "執行", "失効"),
        ("そうぞう", "創造", "想像"),
        ("かへい", "花柄", "貨幣"),
        ("ほう", "方", "法"),
        ("みせ", "見せ", "店"),
        ("さけ", "避け", "酒"),
        ("しるし", "記し", "印"),
        ("とり", "取り", "鳥"),
        ("かね", "かね", "金"),
        ("ちゃ", "ちゃ", "茶"),
        ("たいけい", "体型", "体系"),
        ("けっさい", "決裁", "決済"),
        ("きどう", "起動", "軌道"),
        ("こうてい", "工程", "皇帝"),
        ("こうよう", "紅葉", "公用"),
    ] {
        let (mut dispatcher, session, shown) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
        let page = candidate_surfaces(&shown);
        assert_eq!(page[0], original, "{reading}: page order");
        assert!(page.iter().any(|s| s == wanted));
        assert_eq!(shown.preedit_text(), wanted, "{reading}: first Space");
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(wanted)
        );
        assert_learned_alternative(&service, reading, original);
    }
    for (reading, wanted) in [
        ("せいどをかえる", "制度を変える"),
        ("せいどがたかい", "精度が高い"),
        ("しゃかいほしょうせいど", "社会保障制度"),
        ("きゅうりょう", "給料"),
        ("かいこう", "開口"),
        ("いちねん", "一年"),
        ("きょうちょう", "強調"),
        ("めじるし", "目印"),
        ("きのうのよる", "昨日の夜"),
        ("つつみ", "包み"),
        ("みせて", "見せて"),
        ("さける", "避ける"),
        ("ほとけ", "仏"),
        ("かいしゃ", "会社"),
        ("ふそく", "不足"),
        ("そういうわけではない", "そういうわけではない"),
        ("いちばん", "一番"),
        ("おはようございます", "おはようございます"),
    ] {
        let (_, _, shown) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
        assert_eq!(shown.preedit_text(), wanted, "{reading}");
    }

    // Exercise the romaji path and an explicit return to the original
    // surface. The session cache must beat the dictionary-only selection.
    let mut dispatcher = Dispatcher::new_with_conversion(service.clone()).unwrap();
    let session = create_normal_session(&mut dispatcher, "isolated.exe");
    assert_eq!(
        issue_335_top_text(&mut dispatcher, session, "seido"),
        "精度"
    );
    let mut out = OutputBuf::new();
    assert!(matches!(
        dispatcher.dispatch(
            &Request::CommitCandidate {
                session,
                revision: 0,
                candidate_index: 0
            },
            &mut out
        ),
        Reply::Output
    ));
    assert_eq!(out.commit_text(), Some("制度"));
    send_key(&mut dispatcher, session, issue_335_right_key());
    assert_eq!(
        issue_335_top_text(&mut dispatcher, session, "seido"),
        "制度"
    );

    service.replace_user_dictionary(
        sakura_core::UserDictionary::parse_tsv(concat!(
            "reading\tsurface\tpos\tcomment\n",
            "せいど\t清土\tnoun\tfixture\n",
        ))
        .unwrap(),
    );
    let (_, _, registered) =
        start_kana_conversion(&service, Arc::new(LearningService::memory()), "せいど");
    assert_eq!(registered.preedit_text(), "清土");
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_recalls_one_confirmed_homophone_in_a_fresh_session() {
    let service = open_conversion();
    for (romaji, original, wanted) in [
        ("kikann", "期間", "帰還"),
        ("shikou", "思考", "試行"),
        ("kousei", "構成", "校正"),
    ] {
        let learning = Arc::new(LearningService::memory());
        let mut dispatcher =
            Dispatcher::new_with_services(service.clone(), learning.clone()).unwrap();
        let first = create_normal_session(&mut dispatcher, "first.exe");
        type_romaji(&mut dispatcher, first, romaji);
        let page = send_key(&mut dispatcher, first, space_key());
        assert_eq!(page.preedit_text(), original);
        let rows = candidate_surfaces(&page);
        let index = rows
            .iter()
            .position(|s| s == wanted)
            .expect("choice on page");
        assert!(index >= 2);
        let mut out = OutputBuf::new();
        assert!(matches!(
            dispatcher.dispatch(
                &Request::CommitCandidate {
                    session: first,
                    revision: 0,
                    candidate_index: index as u16,
                },
                &mut out
            ),
            Reply::Output
        ));
        assert_eq!(out.commit_text(), Some(wanted));
        let fresh = create_normal_session(&mut dispatcher, "next.exe");
        type_romaji(&mut dispatcher, fresh, romaji);
        let shown = send_key(&mut dispatcher, fresh, space_key());
        assert_eq!(shown.preedit_text(), wanted);
        assert_eq!(
            candidate_surfaces(&shown),
            rows,
            "selection must not reorder the page"
        );
        assert_eq!(
            send_key(&mut dispatcher, fresh, enter_key()).commit_text(),
            Some(wanted)
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_fused_kanji_spelling_keeps_endings_and_honors_kana() {
    let service = open_conversion();
    for (reading, wanted) in [
        ("わかるまで", "分かるまで"),
        ("できたね", "出来たね"),
        ("できるように", "出来るように"),
        ("できるだけ", "できるだけ"),
        ("いただきたいです", "いただきたいです"),
        ("すでに", "既に"),
        ("さすが", "流石"),
        ("いいですね", "良いですね"),
        ("いいますか", "言いますか"),
        ("わかりますか", "分かりますか"),
        ("ほしいですか", "欲しいですか"),
        ("いいけど", "良いけど"),
        ("ほしいだけ", "欲しいだけ"),
        ("わかるし", "分かるし"),
        ("ときに", "時に"),
        ("ために", "ために"),
        ("おはようございます", "おはようございます"),
        ("ここでは", "ここでは"),
        ("そこへね", "そこへね"),
        ("くださいね", "くださいね"),
        ("ばかり", "ばかり"),
        ("になって", "になって"),
        ("ないんです", "ないんです"),
    ] {
        let (mut dispatcher, session, shown) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
        assert_eq!(shown.preedit_text(), wanted, "{reading}");
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(wanted)
        );
    }

    // The unchanged reading is still selectable. Choosing it through the
    // candidate page must beat the new default even outside the session cache.
    let mut dispatcher =
        Dispatcher::new_with_services(service, Arc::new(LearningService::memory())).unwrap();
    let first = create_normal_session(&mut dispatcher, "first.exe");
    assert_eq!(
        issue_335_top_text(&mut dispatcher, first, "iidesune"),
        "良いですね"
    );
    assert_eq!(
        send_key(&mut dispatcher, first, enter_key()).commit_text(),
        Some("良いですね")
    );
    send_key(&mut dispatcher, first, issue_335_right_key());
    assert_eq!(
        commit_named_converted_romaji(&mut dispatcher, first, "iidesune", "いいですね"),
        "いいですね"
    );
    send_key(&mut dispatcher, first, issue_335_right_key());
    assert_eq!(
        issue_335_top_text(&mut dispatcher, first, "iidesune"),
        "いいですね"
    );
    assert_eq!(
        send_key(&mut dispatcher, first, enter_key()).commit_text(),
        Some("いいですね")
    );
    let fresh = create_normal_session(&mut dispatcher, "next.exe");
    assert_eq!(
        issue_335_top_text(&mut dispatcher, fresh, "iidesune"),
        "いいですね"
    );
    assert_eq!(
        send_key(&mut dispatcher, fresh, enter_key()).commit_text(),
        Some("いいですね")
    );
}

/// Measure the complete split input, including misses on the first half.
/// These are dictionary coverage cases, not an estimate of everyday usage.
#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_split_collocation_coverage() {
    let service = open_conversion();
    let source = include_str!("../../../data/verb-collocations.tsv");
    let mut total = 0;
    let mut prefixes = 0;
    let mut correct = 0;
    let mut misses = Vec::new();
    for line in source
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .skip(1)
    {
        let [noun, spelling, particle, verb, expected]: [&str; 5] = line
            .split('\t')
            .collect::<Vec<_>>()
            .try_into()
            .expect("collocation row");
        total += 1;
        let reading = format!("{noun}{particle}");
        let (mut dispatcher, session, first) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), &reading);
        let committed = send_key(&mut dispatcher, session, enter_key());
        assert_eq!(
            committed.commit_text(),
            Some(first.preedit_text()),
            "{reading}"
        );
        if first.preedit_text() != format!("{spelling}{particle}") {
            continue;
        }
        prefixes += 1;
        for ch in verb.chars() {
            send_key(&mut dispatcher, session, char_key(ch));
        }
        let shown = send_key(&mut dispatcher, session, space_key());
        let committed = send_key(&mut dispatcher, session, enter_key());
        assert_eq!(
            committed.commit_text(),
            Some(shown.preedit_text()),
            "{line}"
        );
        if shown.preedit_text() == expected {
            correct += 1;
        } else {
            misses.push(format!(
                "{reading}+{verb}: {} vs {expected}",
                shown.preedit_text()
            ));
        }
    }
    println!("split input: {correct}/{total}, prefix correct: {prefixes}/{total}");
    assert!(prefixes >= 270 && correct >= 263, "{misses:?}");
}

/// The first Space selects a current row. It must not change text that was
/// already committed or force a different spelling on a later Space.
#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_uses_collocations_across_committed_particles() {
    let service = open_conversion();
    for (noun, particle, confirmed, verb, expected) in [
        ("mado", "wo", "窓を", "shimeru", "閉める"),
        ("mado", "wo", "窓を", "shimeruyoteidesu", "閉める予定です"),
        ("ame", "ga", "雨が", "furu", "降る"),
        ("eki", "ni", "駅に", "tsuita", "着いた"),
        ("shashinn", "wo", "写真を", "toru", "撮る"),
        ("sakana", "wo", "魚を", "toru", "捕る"),
        ("shainn", "wo", "社員を", "toru", "採る"),
        ("fuku", "wo", "服を", "kiru", "着る"),
        ("honn", "no", "本の", "soutei", "装丁"),
    ] {
        for separate in [false, true] {
            let mut dispatcher = Dispatcher::new_with_conversion(service.clone()).unwrap();
            let session = create_normal_session(&mut dispatcher, "split.exe");
            let prefix = if separate {
                let head = commit_converted_romaji(&mut dispatcher, session, noun);
                type_romaji(&mut dispatcher, session, particle);
                let tail = send_key(&mut dispatcher, session, enter_key());
                head + tail.commit_text().unwrap()
            } else {
                commit_converted_romaji(&mut dispatcher, session, &format!("{noun}{particle}"))
            };
            assert_eq!(prefix, confirmed, "separate={separate}");
            let shown = issue_335_top_text(&mut dispatcher, session, verb);
            assert_eq!(shown, expected, "{prefix}{verb} separate={separate}");
            assert_eq!(
                send_key(&mut dispatcher, session, enter_key()).commit_text(),
                Some(expected)
            );
        }
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_collocations_do_not_teach_a_context_free_default() {
    let mut dispatcher =
        Dispatcher::new_with_services(open_conversion(), Arc::new(LearningService::memory()))
            .unwrap();
    let session = create_normal_session(&mut dispatcher, "split.exe");
    for (prefix, noun, expected) in [
        ("shashinnwo", "写真を", "撮る"),
        ("sakanawo", "魚を", "捕る"),
        ("shainnwo", "社員を", "採る"),
        ("shashinnwo", "写真を", "撮る"),
    ] {
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, prefix),
            noun
        );
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, "toru"),
            expected
        );
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(expected)
        );
    }
    // An explicit selection does teach the spelling, including in a fresh
    // session which cannot see the first session's cache.
    assert_eq!(
        commit_converted_romaji(&mut dispatcher, session, "shashinnwo"),
        "写真を"
    );
    assert_eq!(
        commit_named_converted_romaji(&mut dispatcher, session, "toru", "取る"),
        "取る"
    );
    let fresh = create_normal_session(&mut dispatcher, "split.exe");
    assert_eq!(
        commit_converted_romaji(&mut dispatcher, fresh, "shashinnwo"),
        "写真を"
    );
    assert_eq!(issue_335_top_text(&mut dispatcher, fresh, "toru"), "取る");
}

#[test]
#[ignore = "needs the built system dictionary"]
fn first_space_collocations_respect_learning_navigation_and_settings() {
    let service = open_conversion();
    for (association_enabled, learned, expected) in [
        (false, false, "占める"),
        (true, true, "占める"),
        (true, false, "閉める"),
    ] {
        let learning = Arc::new(LearningService::memory());
        if learned {
            let right_id = service
                .with_candidates("しめる", ConversionOptions::default(), |rows| {
                    rows.iter()
                        .find(|c| c.text() == "占める")
                        .unwrap()
                        .segments()
                        .last()
                        .unwrap()
                        .right_id
                })
                .unwrap();
            learning.learn("しめる", "占める", 379, right_id);
        }
        let mut dispatcher = Dispatcher::new_with_configuration(
            service.clone(),
            learning,
            Preferences {
                association_enabled,
                ..Preferences::default()
            },
        )
        .unwrap();
        let session = create_normal_session(&mut dispatcher, "split.exe");
        assert_eq!(
            commit_converted_romaji(&mut dispatcher, session, "madowo"),
            "窓を"
        );
        type_romaji(&mut dispatcher, session, "shimeru");
        let first = send_key(&mut dispatcher, session, space_key());
        assert_eq!(first.preedit_text(), expected);
        assert!(candidate_surfaces(&first).iter().any(|s| s == "占める"));
        let next = send_key(&mut dispatcher, session, space_key());
        assert_ne!(next.preedit_text(), first.preedit_text());
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(next.preedit_text())
        );
    }
}

/// Issue #335: a compound verb-collocation edge is priced a fixed margin below
/// its competitor, and that margin must not outweigh what the user chose. After
/// one commit of the spelling the edge demotes, the next conversion of the same
/// reading leads with the learned spelling, compared on the whole converted text.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_335_learned_homophone_leads_over_verb_collocation_edges() {
    // (romaji, the spelling the compound edge leads with, the spelling it demotes)
    for (romaji, led, learned) in [
        ("madowoshimete", "窓を閉めて", "窓を占めて"),
        ("amegafuttara", "雨が降ったら", "雨が振ったら"),
    ] {
        let mut probe = open_dispatcher();
        let probe_session = create_normal_session(&mut probe, "issue-335-probe.exe");
        assert_eq!(
            issue_335_top_text(&mut probe, probe_session, romaji),
            led,
            "{romaji}: the compound edge must lead before any learning"
        );

        let mut dispatcher = open_dispatcher();
        let session = create_normal_session(&mut dispatcher, "issue-335-learning.exe");
        assert_eq!(
            issue_335_commit_whole_text(&mut dispatcher, session, romaji, learned),
            learned,
            "{romaji}: setup must commit the demoted spelling"
        );
        assert_eq!(
            issue_335_top_text(&mut dispatcher, session, romaji),
            learned,
            "{romaji}: the learned spelling must lead after one commit"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_83_shipped_japanese_bridge_controls() {
    let conversion = open_conversion();
    let (tail_right, tail) = conversion
        .with_candidates(
            "きさいもれ",
            ConversionOptions::default(),
            |candidates| {
                let candidate = candidates
                    .iter()
                    .find(|candidate| candidate.text() == "記載漏れ")
                    .expect("記載漏れ candidate");
                assert!(candidate.system_entry_index().is_some());
                (
                    candidate.segments().last().expect("tail segment").right_id,
                    conversion
                        .cross_commit_tail(candidate)
                        .expect("tail evidence"),
                )
            },
        )
        .expect("記載漏れ evidence");
    assert_eq!(tail.reading_start, 0, "記載漏れ is one selected raw edge");
    let options = ConversionOptions {
        initial_right_id: tail_right,
        ..ConversionOptions::default()
    };
    let direct = conversion
        .with_candidates("ないか", options, relevant_naika_costs)
        .expect("記載漏れ current-only costs");
    let (bridged, diagnostics) = conversion
        .with_conversion_input_bridge_hints(
            ConversionInput::ordinary("ないか"),
            options,
            &[],
            Some(CrossCommitBridge {
                tail_reading: "きさいもれ",
                tail_surface: "記載漏れ",
                prefix_right_id: tail.prefix_right_id,
                prefix_cost: tail.prefix_cost,
            }),
            |candidates, diagnostics| (relevant_naika_costs(candidates), diagnostics),
        )
        .expect("記載漏れ bridge");
    assert!(bridged[0] < direct[0], "ないか receives lexical evidence");
    assert!(bridged[1] < direct[1], "無いか receives lexical evidence");
    assert_eq!(bridged[2], direct[2], "内科 is not context-boosted");
    assert!(
        bridged[2] < bridged[0],
        "the selected atomic 記載漏れ path's retained reanalysis cost must not be erased"
    );
    assert!(diagnostics.cross_commit_bridge_frontier_paths > 0);

    for (romaji, expected_commit) in [("jouhoumore", "情報漏れ"), ("jouhougamore", "情報が漏れ")]
    {
        let mut dispatcher = open_dispatcher();
        let session = create_normal_session(&mut dispatcher, "issue-83-japanese-controls.exe");
        let committed = commit_converted_romaji(&mut dispatcher, session, romaji);
        assert_eq!(committed, expected_commit, "control setup for {romaji}");
        let candidates = convert_romaji_in_session(&mut dispatcher, session, "naika");
        let plain = candidates.iter().position(|item| item == "ないか").unwrap();
        let negative = candidates.iter().position(|item| item == "無いか").unwrap();
        let clinic = candidates.iter().position(|item| item == "内科").unwrap();
        assert!(
            plain < negative && negative < clinic,
            "{expected_commit} must use the generic grammatical bridge: {candidates:?}"
        );
    }
}

fn relevant_naika_costs(candidates: &[sakura_core::ConversionCandidate]) -> [i64; 3] {
    ["ないか", "無いか", "内科"].map(|surface| {
        candidates
            .iter()
            .find(|candidate| candidate.text() == surface)
            .unwrap_or_else(|| panic!("missing {surface}"))
            .cost
    })
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_84_bridge_bounds_conflicting_learning_but_preserves_other_authorities() {
    let mut baseline_dispatcher = open_dispatcher();
    let (_, baseline) = convert(&mut baseline_dispatcher, "naika");
    assert!(!baseline.is_empty(), "fresh current-only conversion");
    assert_eq!(baseline.first().map(String::as_str), Some("ないか"));

    let conversion = open_conversion();
    let association_off_it_bias = conversion
        .with_candidates(
            "こうりょもれ",
            ConversionOptions::default(),
            |candidates| {
                let committed = candidates
                    .iter()
                    .find(|candidate| candidate.text() == "考慮漏れ")
                    .expect("考慮漏れ candidate");
                let (it_words, total_words) =
                    committed
                        .segments()
                        .iter()
                        .fold((0u16, 0u16), |(it, total), segment| {
                            (
                                it.saturating_add(u16::from(segment.it_word_count)),
                                total.saturating_add(u16::from(segment.word_count)),
                            )
                        });
                let ratio = it_words
                    .saturating_mul(1_000)
                    .checked_div(total_words)
                    .unwrap_or(0);
                100u16.saturating_add((ratio / 5).min(150))
            },
        )
        .expect("association-off domain ratio");
    let expected_disabled = conversion
        .with_candidates(
            "ないか",
            ConversionOptions {
                initial_right_id: 0,
                it_bias_per_mille: association_off_it_bias,
                ..ConversionOptions::default()
            },
            |candidates| {
                candidates
                    .iter()
                    .map(|candidate| candidate.text().to_owned())
                    .collect::<Vec<_>>()
            },
        )
        .expect("association-off current-only conversion");
    let association_off = Preferences {
        association_enabled: false,
        ..Preferences::default()
    };
    let mut disabled = Dispatcher::new_with_configuration(
        Arc::clone(&conversion),
        Arc::new(LearningService::memory()),
        association_off,
    )
    .expect("association-off dispatcher");
    let disabled_session = create_normal_session(&mut disabled, "issue-83-disabled.exe");
    assert_eq!(
        commit_converted_romaji(&mut disabled, disabled_session, "kouryomore"),
        "考慮漏れ"
    );
    let disabled_candidates = convert_romaji_in_session(&mut disabled, disabled_session, "naika");
    assert_eq!(
        disabled_candidates, expected_disabled,
        "association off must retain the complete current-only order at the existing domain bias"
    );

    let left_context = conversion
        .with_candidates(
            "こうりょもれ",
            ConversionOptions::default(),
            |candidates| {
                let committed = candidates
                    .iter()
                    .find(|candidate| candidate.text() == "考慮漏れ")
                    .expect("考慮漏れ candidate");
                committed
                    .segments()
                    .last()
                    .expect("committed tail")
                    .right_id
            },
        )
        .expect("context conversion");
    let clinic_right = conversion
        .with_candidates(
            "ないか",
            ConversionOptions {
                initial_right_id: left_context,
                ..ConversionOptions::default()
            },
            |current| {
                current
                    .iter()
                    .find(|candidate| candidate.text() == "内科")
                    .and_then(|candidate| candidate.segments().last())
                    .map(|segment| segment.right_id)
                    .expect("内科 right ID")
            },
        )
        .expect("current conversion");
    let learning_root = std::env::temp_dir().join(format!(
        "sakura-issue-84-learning-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&learning_root).expect("create durable learning root");
    let learning_path = learning_root.join("learning.log");
    {
        let durable = LearningService::open(&learning_path).expect("open durable learning");
        for _ in 0..2 {
            durable.learn("ないか", "内科", left_context, clinic_right);
        }
        durable.maintain().expect("flush durable learning");
    }
    let learning = Arc::new(
        LearningService::open(&learning_path).expect("reopen persisted learned homophone"),
    );
    let mut learned =
        Dispatcher::new_with_configuration(conversion, learning, Preferences::default())
            .expect("learned dispatcher");
    let learned_session = create_normal_session(&mut learned, "issue-83-learned.exe");
    assert_eq!(
        commit_converted_romaji(&mut learned, learned_session, "kouryomore"),
        "考慮漏れ"
    );
    type_romaji(&mut learned, learned_session, "naika");
    let learned_output = send_key(&mut learned, learned_session, space_key());
    let learned_surface = learned_output
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();
    // The learned 内科 stays bounded: the bridge-rescored window rejects a
    // learned preference that was not itself rescored, so it cannot override
    // the context. What remains is the reading-identical first row — and
    // since #448 exempts function-word clusters (ない + か, right class 325)
    // from the reading skip, the hiragana form is the intended surface.
    // The old code reached 無いか only as the first non-identity row.
    assert_eq!(
        learned_surface, "ないか",
        "bounded learning yields to the function-word cluster's hiragana row (#448)"
    );
    drop(learned);
    std::fs::remove_dir_all(learning_root).expect("remove durable learning root");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_83_medical_particle_contexts_keep_the_current_only_naika_order() {
    for (romaji, reading, selected_segment, expected) in [
        ("shinnryoukaha", "しんりょうかは", "診療科は", "診療科は"),
        (
            "jushinnsakihasougoubyouinnno",
            "じゅしんさきはそうごうびょういんの",
            "受診",
            "受診先は総合病院の",
        ),
    ] {
        let conversion = open_conversion();
        let prior_right = conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                candidates
                    .iter()
                    .find(|candidate| candidate.text() == expected)
                    .and_then(|candidate| candidate.segments().last())
                    .map(|segment| segment.right_id)
                    .expect("medical control right ID")
            })
            .expect("medical control conversion");
        let current_only = conversion
            .with_candidates(
                "ないか",
                ConversionOptions {
                    initial_right_id: prior_right,
                    ..ConversionOptions::default()
                },
                |candidates| {
                    candidates
                        .iter()
                        .map(|candidate| candidate.text().to_owned())
                        .collect::<Vec<_>>()
                },
            )
            .expect("current-only medical conversion");

        let mut dispatcher =
            Dispatcher::new_with_conversion(conversion).expect("medical dispatcher");
        let session = create_normal_session(&mut dispatcher, "issue-83-medical.exe");
        let committed =
            commit_named_converted_romaji(&mut dispatcher, session, romaji, selected_segment);
        assert_eq!(committed, expected, "medical control setup: {romaji}");
        let candidates = convert_romaji_in_session(&mut dispatcher, session, "naika");
        assert_eq!(
            candidates, current_only,
            "a particle-ending medical context must retain its current-only order: {expected}"
        );
    }
}

fn predictions_for(prefix: &str) -> Vec<(String, String)> {
    let conversion = open_conversion();
    let runtime = PredictionRuntime::start(Arc::clone(&conversion)).expect("prediction runtime");
    let result = runtime
        .service()
        .request(
            1,
            1,
            prefix,
            0,
            InputSupport::default(),
            false,
            Duration::from_secs(1),
        )
        .unwrap_or_else(|| panic!("{prefix}: prediction request failed"));
    let candidates = result
        .candidates()
        .iter()
        .map(|candidate| {
            (
                candidate.reading().to_owned(),
                candidate.surface().to_owned(),
            )
        })
        .collect();
    runtime.stop().expect("joined prediction runtime");
    candidates
}

fn convert_direct_kana(dispatcher: &mut Dispatcher, kana: &str) -> (String, Vec<String>) {
    let mut out = OutputBuf::new();
    let session: SessionId = match dispatcher.dispatch(
        &Request::CreateSession {
            process_name: "shipped_dictionary_ranking-kana.exe".to_owned(),
        },
        &mut out,
    ) {
        Reply::Message(Response::SessionCreated { session, .. }) => session,
        other => panic!("session for {kana}: unexpected {other:?}"),
    };
    dispatcher.dispatch(
        &Request::SetInputScope {
            session,
            scope: InputScope::Normal,
        },
        &mut out,
    );

    for ch in kana.chars() {
        out = OutputBuf::new();
        dispatcher.dispatch(
            &Request::SendKey {
                session,
                key: char_key(ch),
            },
            &mut out,
        );
    }
    let reading = out
        .to_output()
        .preedit
        .map(|preedit| {
            preedit
                .segments
                .iter()
                .map(|segment| segment.text.clone())
                .collect::<String>()
        })
        .unwrap_or_default();

    out = OutputBuf::new();
    dispatcher.dispatch(
        &Request::SendKey {
            session,
            key: space_key(),
        },
        &mut out,
    );
    let candidates = out
        .to_output()
        .candidates
        .map(|list| {
            list.items
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    (reading, candidates)
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn reported_prediction_prefixes_keep_direct_candidates_before_repairs() {
    let conversion = open_conversion();
    let runtime = PredictionRuntime::start(Arc::clone(&conversion)).expect("prediction runtime");
    let service = runtime.service();

    let mut first_mismatches = Vec::new();
    for (generation, (prefix, expected_first)) in [
        ("かが", "香川"),
        ("みみ", "みみ"),
        ("まだ", "まだ"),
        ("ただ", "ただ"),
    ]
    .into_iter()
    .enumerate()
    {
        let result = service
            .request(
                1,
                u64::try_from(generation).expect("generation"),
                prefix,
                1_000,
                InputSupport::default(),
                false,
                Duration::from_secs(1),
            )
            .unwrap_or_else(|| panic!("{prefix}: prediction request failed"));
        let candidates = result.candidates();
        let direct_count = candidates
            .iter()
            .filter(|candidate| candidate.reading().starts_with(prefix))
            .count();
        let first_repair = candidates
            .iter()
            .position(|candidate| !candidate.reading().starts_with(prefix));
        let direct_after_repair = first_repair
            .map(|repair| {
                candidates[repair..]
                    .iter()
                    .any(|candidate| candidate.reading().starts_with(prefix))
            })
            .unwrap_or(false);
        let surfaces: Vec<&str> = candidates
            .iter()
            .map(|candidate| candidate.surface())
            .collect();

        assert!(
            direct_count > 0,
            "{prefix}: no direct candidate in {:?}",
            surfaces
        );
        if candidates.first().map(|candidate| candidate.surface()) != Some(expected_first) {
            first_mismatches.push(format!(
                "{prefix}: expected {expected_first}, got {surfaces:?}"
            ));
        }
        assert!(
            !direct_after_repair,
            "{prefix}: direct candidate followed a repair in {surfaces:?}"
        );
        for (index, surface) in surfaces.iter().enumerate() {
            assert_eq!(
                surfaces[..index]
                    .iter()
                    .filter(|previous| *previous == surface)
                    .count(),
                0,
                "{prefix}: duplicate surface {surface} in {surfaces:?}"
            );
        }
    }

    assert!(first_mismatches.is_empty(), "{first_mismatches:#?}");

    runtime.stop().expect("joined prediction runtime");
}

fn prediction_surfaces(prefix: &str, domain_it_per_mille: u16) -> Vec<String> {
    let conversion = open_conversion();
    let runtime = PredictionRuntime::start(Arc::clone(&conversion)).expect("prediction runtime");
    let result = runtime
        .service()
        .request(
            1,
            1,
            prefix,
            domain_it_per_mille,
            InputSupport::default(),
            false,
            Duration::from_secs(1),
        )
        .unwrap_or_else(|| panic!("{prefix}: prediction request failed"));
    let surfaces = result
        .candidates()
        .iter()
        .map(|candidate| candidate.surface().to_owned())
        .collect();
    runtime.stop().expect("joined prediction runtime");
    surfaces
}

/// Issue #338. Conjugation-fragment rows (Mozc rows whose left id is an
/// imperfective, hypothetical or imperative form, ...) and glossary
/// translation aliases are conversion-only.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn fragment_rows_and_translation_aliases_are_not_predicted() {
    // (prefix, IT per mille, surface that must NOT be offered)
    let absent = [
        ("やすみゃ", 0, "休みゃ"),
        ("あさから", 0, "浅から"),
        ("えきすれ", 0, "役すれ"),
        ("ほうぜよ", 0, "報ぜよ"),
        ("おそいかかろ", 0, "襲いかかろ"),
        ("たしかめろ", 0, "確かめろ"),
        ("たしかめよ", 0, "確かめよ"),
        ("わびりゃ", 0, "詫びりゃ"),
        ("さきんずれ", 0, "先んずれ"),
        ("ますたーで", 1_000, "Master Data List"),
        ("けいやく", 1_000, "Contract"),
    ];
    for (prefix, domain, surface) in absent {
        let surfaces = prediction_surfaces(prefix, domain);
        assert!(
            !surfaces.iter().any(|offered| offered == surface),
            "{prefix}: {surface} must be conversion-only, got {surfaces:?}"
        );
    }
    // (prefix, IT per mille, surface that must still be offered)
    let present = [
        ("あさから", 0, "朝から晩"),
        ("ぎっと", 1_000, "Git"),
        ("えらー", 1_000, "error"),
        ("ぱすわーど", 1_000, "password"),
    ];
    for (prefix, domain, surface) in present {
        let surfaces = prediction_surfaces(prefix, domain);
        assert!(
            surfaces.iter().any(|offered| offered == surface),
            "{prefix}: {surface} must stay predictable, got {surfaces:?}"
        );
    }
}

/// Issue #338. Spelling repair must still fire for a mistyped reading whose
/// exact-reading rows were all excluded from prediction: such rows are not
/// evidence that the typed reading is a finished word.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn repair_still_offers_the_intended_word_when_only_excluded_rows_match() {
    // (typed reading with a dakuten slip, intended surface)
    let typos = [
        ("いせん", "以前"),
        ("ごうしん", "更新"),
        ("ほしゅう", "募集"),
        ("ぞうしん", "送信"),
        ("しゅうしょ", "住所"),
    ];
    for (typed, intended) in typos {
        let surfaces = prediction_surfaces(typed, 0);
        assert!(
            surfaces.iter().take(9).any(|offered| offered == intended),
            "{typed}: {intended} missing from the first nine of {surfaces:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn advanced_reading_only_repair_is_absent_for_romaji_and_direct_kana() {
    let mut romaji_dispatcher = open_dispatcher();
    let (romaji_reading, romaji_candidates) = convert(&mut romaji_dispatcher, "nazeka");
    assert_eq!(romaji_reading, "なぜか");
    assert!(
        romaji_candidates.iter().all(|surface| surface != "内科"),
        "Romaji なぜか must not expose the Advanced-derived 内科 candidate: {romaji_candidates:?}"
    );

    let mut kana_dispatcher = open_dispatcher_with_input_method(InputMethod::Kana);
    let (kana_reading, kana_candidates) = convert_direct_kana(&mut kana_dispatcher, "なぜか");
    assert_eq!(kana_reading, "なぜか");
    assert!(
        kana_candidates.iter().all(|surface| surface != "内科"),
        "direct Kana なぜか must not expose the Advanced-derived 内科 candidate: {kana_candidates:?}"
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn raw_key_phase1_repairs_stay_after_direct_candidates_in_shipped_dictionary() {
    let mut dispatcher = open_dispatcher();

    let (nazka_reading, nazka_candidates) = convert(&mut dispatcher, "nazka");
    println!("Romaji nazka => {nazka_reading:?}: {nazka_candidates:?}");
    assert_eq!(nazka_reading, "なzか");
    assert_eq!(
        nazka_candidates.first().map(String::as_str),
        Some("nazka"),
        "the exact physical keys lead under the 2026-10-13 input contract"
    );
    assert_eq!(nazka_candidates.get(1).map(String::as_str), Some("なzか"));
    assert!(
        nazka_candidates.iter().any(|surface| surface == "なぜか"),
        "Romaji nazka must expose the local completion なぜか: {nazka_candidates:?}"
    );
    for (index, surface) in nazka_candidates.iter().enumerate() {
        assert_eq!(
            nazka_candidates[..index]
                .iter()
                .filter(|previous| *previous == surface)
                .count(),
            0,
            "nazka: duplicate surface {surface} in {nazka_candidates:?}"
        );
    }

    // Keep each positive in its own isolated dispatcher.  The live dispatcher
    // intentionally fences simultaneous composing sessions from the same host
    // process, while this artifact regression is about independent readings.
    let mut naik_dispatcher = open_dispatcher();
    let (naikniiku_reading, naikniiku_candidates) = convert(&mut naik_dispatcher, "naikniiku");
    println!("Romaji naikniiku => {naikniiku_reading:?}: {naikniiku_candidates:?}");
    assert_eq!(naikniiku_reading, "ないkにいく");
    assert_eq!(
        naikniiku_candidates.first().map(String::as_str),
        Some("naikniiku"),
        "the exact physical keys lead under the 2026-10-13 input contract"
    );
    assert_eq!(
        naikniiku_candidates.get(1).map(String::as_str),
        Some("ないkにいく")
    );
    let semantic_candidate = naikniiku_candidates
        .iter()
        .find(|surface| surface.contains("内科"))
        .unwrap_or_else(|| {
            panic!(
                "Romaji naikniiku must expose a candidate representing 内科に行く: {naikniiku_candidates:?}"
            )
        });
    assert!(
        semantic_candidate.contains("行") || semantic_candidate.contains("いく"),
        "unexpected 内科 candidate for naikniiku: {semantic_candidate}"
    );
    for (index, surface) in naikniiku_candidates.iter().enumerate() {
        assert_eq!(
            naikniiku_candidates[..index]
                .iter()
                .filter(|previous| *previous == surface)
                .count(),
            0,
            "naikniiku: duplicate surface {surface} in {naikniiku_candidates:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn a_bare_digit_never_leads_a_single_digit_reading() {
    for (romaji, reading, digit, kanji_numeral) in DIGIT_READINGS {
        let mut dispatcher = open_dispatcher();
        let (composed, candidates) = convert(&mut dispatcher, romaji);
        assert_eq!(&composed, reading, "{romaji} composed {composed}");
        assert!(!candidates.is_empty(), "{reading}: no candidates at all");

        assert_ne!(
            &candidates[0],
            digit,
            "{reading}: the bare digit leads the list ({:?})",
            &candidates[..candidates.len().min(6)]
        );

        let digit_at = candidates
            .iter()
            .position(|item| item == digit)
            .unwrap_or_else(|| {
                panic!(
                    "{reading}: the digit spelling disappeared ({:?})",
                    &candidates[..candidates.len().min(6)]
                )
            });

        if let Some(numeral) = kanji_numeral {
            let numeral_at = candidates
                .iter()
                .position(|item| item == numeral)
                .unwrap_or_else(|| {
                    panic!(
                        "{reading}: {numeral} missing from the candidates ({:?})",
                        &candidates[..candidates.len().min(8)]
                    )
                });
            assert!(
                numeral_at < digit_at,
                "{reading}: the digit still precedes {numeral} ({:?})",
                &candidates[..candidates.len().min(8)]
            );
        }
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn bare_spoken_numbers_defer_to_common_words_but_keep_numeric_forms() {
    for (reading, lexical, numeric_forms) in [
        ("せん", "線", ["1000", "１０００", "千"]),
        ("にじゅう", "二重", ["20", "２０", "二十"]),
        ("さんぜん", "産前", ["3000", "３０００", "三千"]),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(lexical),
            "{reading}: unexpected first candidate ({:?})",
            &candidates[..candidates.len().min(9)]
        );
        for numeric in numeric_forms {
            assert!(
                candidates.iter().any(|candidate| candidate == numeric),
                "{reading}: {numeric} disappeared ({:?})",
                &candidates[..candidates.len().min(12)]
            );
        }
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn voiced_place_markers_do_not_steal_lexical_phrases() {
    // #380: ぜん voices only after さん/なん, so しぜんに must not parse as
    // 4*1000+2. Before the fix the whole-reading numeral dropped every
    // lexical split and 4002 was committed.
    for (reading, wrong_top, expected_top) in [
        ("しぜんに", "4002", "自然に"),
        ("ごぜんに", "5002", "午前に"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected_top),
            "{reading}: unexpected first candidate ({:?})",
            &candidates[..candidates.len().min(9)]
        );
        assert!(
            !candidates.iter().any(|candidate| candidate == wrong_top),
            "{reading}: {wrong_top} stayed reachable ({:?})",
            &candidates[..candidates.len().min(12)]
        );
    }
    // The conditioned forms still parse where they are phonologically legal.
    let candidates = candidates_for("よんせんに");
    assert_eq!(
        candidates.first().map(String::as_str),
        Some("4002"),
        "よんせんに: the numeric forms were lost ({:?})",
        &candidates[..candidates.len().min(9)]
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn dakuten_repair_shadow_cannot_eclipse_direct_entries() {
    // #385: a voiced-repair path (ぶかい→深い) undercut the direct entry's
    // cost and claimed the surface first; dedup kept it, then the
    // exact-lexical quality gate removed it and 深い vanished outright.
    // Same-shape losses measured: 111 readings. These lead the recovered
    // set; every expected surface must stay reachable at top.
    for (reading, expected_top) in [
        ("ふかい", "深い"),
        ("つらい", "辛い"),
        ("ふそく", "不足"),
        ("すすき", "鈴木"),
        ("はぜがわ", "長谷川"),
        ("あんとう", "安藤"),
        ("ふしい", "藤井"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected_top),
            "{reading}: unexpected first candidate ({:?})",
            &candidates[..candidates.len().min(9)]
        );
    }
    // The repriced IT term keeps its sentence lead (same incident, priced 60
    // below the 境界+地 mosaic that the un-shadowed comparison exposed).
    let candidates = candidates_for("きょうかいちのてすとがふそく");
    assert_eq!(
        candidates.first().map(String::as_str),
        Some("境界値のテストが不足"),
        "unexpected first candidate ({:?})",
        &candidates[..candidates.len().min(9)]
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn counter_and_calendar_number_readings_keep_their_strong_forms() {
    for (reading, expected) in [("せんにち", "千日"), ("にじゅうよんにち", "24日")] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: unexpected first candidate ({:?})",
            &candidates[..candidates.len().min(9)]
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_505_quantity_paths_keep_registered_words_and_system_candidates() {
    let conversion = open_conversion();
    // #515. The two interpretations differ in amount, not just spelling.
    conversion
        .with_candidates(
            "ごうけいにじゅうまんえん",
            ConversionOptions::default(),
            |candidates| {
                for surface in ["合計二十万円", "合計に十万円"] {
                    assert!(candidates.iter().any(|c| c.text() == surface), "{surface}");
                }
            },
        )
        .unwrap();
    conversion
        .with_candidates("7ねんご", ConversionOptions::default(), |candidates| {
            for form in ["7年後", "７年後", "七年後"] {
                assert!(candidates.iter().any(|c| c.text() == form), "{form}");
            }
        })
        .unwrap();
    conversion.replace_user_dictionary(
        sakura_core::UserDictionary::parse_tsv(concat!(
            "reading\tsurface\tpos\tcomment\n",
            "すうひゃくおくえん\t概算例\tnoun\tfixture\n",
            "じゅうまんえん\t予算例\tnoun\tfixture\n",
            "にじゅうまんえん\t見積例\tnoun\tfixture\n",
        ))
        .unwrap(),
    );
    for (reading, registered, ordinary) in [
        ("すうひゃくおくえん", "概算例", "数百億円"),
        ("じゅうまんえん", "予算例", "十万円"),
        ("にじゅうまんえん", "見積例", "二十万円"),
    ] {
        conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                for expected in [registered, ordinary] {
                    assert!(
                        candidates.iter().any(|c| c.text() == expected),
                        "{reading}: {expected}"
                    );
                }
            })
            .unwrap();
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_505_explicit_learning_still_beats_the_whole_adjective() {
    let conversion = open_conversion();
    let learning = Arc::new(LearningService::memory());
    let right = conversion
        .with_candidates("しぶとい", ConversionOptions::default(), |candidates| {
            candidates
                .iter()
                .find(|c| c.text() == "し太い")
                .and_then(|c| c.segments().last())
                .map(|s| s.right_id)
        })
        .unwrap()
        .expect("the alternate spelling remains selectable");
    for _ in 0..10 {
        learning.learn("しぶとい", "し太い", 0, right);
    }
    let mut dispatcher = Dispatcher::new_with_services(conversion, learning).unwrap();
    let session = create_normal_session(&mut dispatcher, "learned-adjective.exe");
    assert_eq!(
        issue_335_top_text(&mut dispatcher, session, "shibutoi"),
        "し太い"
    );
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some("し太い")
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_505_quantity_and_phrase_selection_survives_commit() {
    let mut failures = Vec::new();
    let conversion = open_conversion();
    for (reading, expected) in [
        ("すうじゅうおくえんのよさん", "数十億円の予算"),
        ("すうせんまんえんみまん", "数千万円未満"),
        ("すうひゃくおくえん", "数百億円"),
        ("すうせんおくえん", "数千億円"),
        ("すうじゅうまんぶ", "数十万部"),
        ("すうじゅうおくにん", "数十億人"),
        ("すうひゃくまんえんいじょう", "数百万円以上"),
        ("すうせんまんこ", "数千万個"),
        ("じゅうまんえんのよさん", "十万円の予算"),
        // #515. The amount starts after the qualifier, even when its
        // first mora could be the particle に or the qualifier ends in く.
        ("やくじゅうまんえん", "約十万円"),
        ("やくにじゅうまんえん", "約二十万円"),
        ("ごうけいじゅうまんえん", "合計十万円"),
        ("ごうけいにじゅうまんえん", "合計二十万円"),
        ("やくじゅうまんえんのよさん", "約十万円の予算"),
        ("やくにじゅうまんえんのよさん", "約二十万円の予算"),
        ("ごうけいじゅうまんえんのよさん", "合計十万円の予算"),
        ("ごうけいにじゅうまんえんのよさん", "合計二十万円の予算"),
        ("やくじゅうまんえんです", "約十万円です"),
        ("やくにじゅうまんえんです", "約二十万円です"),
        ("ごうけいじゅうまんえんです", "合計十万円です"),
        ("ごうけいにじゅうまんえんです", "合計二十万円です"),
        ("やくきゅうじゅうまんえん", "約九十万円"),
        ("よさんはやくにじゅうまんえん", "予算は約二十万円"),
        ("けいやくにじゅうまんえんかかる", "契約に十万円かかる"),
        ("かれにじゅうまんえん", "彼に十万円"),
        ("かれににじゅうまんえん", "彼に二十万円"),
        ("ごうけいでにじゅうまんえん", "合計で二十万円"),
        ("じゅうおくえんのよさん", "十億円の予算"),
        ("すうひゃくおくにん", "数百億人"),
        ("すうひゃくまんにん", "数百万人"),
        ("すうじゅうねんかん", "数十年間"),
        ("すうがくのもんだい", "数学の問題"),
        ("すうじのいみ", "数字の意味"),
        ("7ねんご", "7年後"),
        ("７ねんご", "7年後"),
        ("１２ねんはん", "12年半"),
        ("7ねんはん", "7年半"),
        ("7ねんいない", "7年以内"),
        ("1ねんかんのけいやく", "1年間の契約"),
        ("３ねんかんのほしょう", "3年間の保証"),
        ("12ねんかん", "12年間"),
        ("1999ねんうまれ", "1999年生まれ"),
        ("２００３ねんうまれ", "2003年生まれ"),
        ("7ねんせい", "7年生"),
        ("7ねんせいさん", "7年生産"),
        ("12ねんせいさん", "12年生産"),
        ("7ねんまえ", "7年前"),
        ("7じかんご", "7時間後"),
        ("7しゅうかんご", "7週間後"),
        ("よさんがく", "予算額"),
        ("よていがく", "予定額"),
        ("ごうけいがく", "合計額"),
        ("みつもりがく", "見積額"),
        ("けいざいがく", "経済学"),
        ("いがく", "医学"),
        ("きんがく", "金額"),
        ("そうがく", "総額"),
        ("およぎたいのよ", "泳ぎたいのよ"),
        ("うたいたいのよ", "歌いたいのよ"),
        ("ねむりたいのよ", "眠りたいのよ"),
        ("かきたいのよ", "書きたいのよ"),
        ("ききたいのよ", "聞きたいのよ"),
        ("やすみたいのよ", "休みたいのよ"),
        ("げんざいのね", "現在の値"),
        ("えんぴつをね", "鉛筆をね"),
        ("こうえんにね", "公園にね"),
        // #505 follow-up: distinguish grades, manufacture, course lengths,
        // productive quantities and actual Space selection.
        ("2024ねんせいのくるま", "2024年製の車"),
        ("２０２４ねんせいのぱそこん", "2024年製のパソコン"),
        ("1998ねんせいのかめら", "1998年製のカメラ"),
        ("2024ねんせいです", "2024年製です"),
        ("2024ねんせい", "2024年製"),
        ("2024ねんせいぞう", "2024年製造"),
        ("しょうがく3ねんせい", "小学3年生"),
        ("3ねんせいのきょうしつ", "3年生の教室"),
        ("しょうがく3ねんせいむけ", "小学3年生向け"),
        ("3ねんせいたち", "3年生たち"),
        ("3ねんせいだ", "3年生だ"),
        ("3ねんせいよう", "3年生用"),
        ("3ねんはんぶり", "3年半ぶり"),
        ("3ねんはんご", "3年半後"),
        ("つぎは3ねんごだ", "次は3年後だ"),
        ("4ねんせいだいがく", "4年制大学"),
        ("4ねんせいのだいがく", "4年制の大学"),
        ("2ねんせいのせんもんがっこう", "2年制の専門学校"),
        ("3ねんごと", "3年ごと"),
        ("にじゅうまんえん", "二十万円"),
        ("さんじゅうまんえん", "三十万円"),
        ("ごじゅうまんえん", "五十万円"),
        ("せんまんえん", "千万円"),
        ("いっせんまんえん", "一千万円"),
        ("にひゃくまんえん", "二百万円"),
        ("にせんまんえん", "二千万円"),
        ("ひゃくおくえん", "百億円"),
        ("にじゅうおくえん", "二十億円"),
        ("すうじゅうちょうえん", "数十兆円"),
        ("すうひゃくちょうえん", "数百兆円"),
        ("じゅうまんにん", "十万人"),
        ("にじゅうまんえんいじょう", "二十万円以上"),
        ("ぜんぶでにじゅうまんえん", "全部で二十万円"),
        ("いちおくえん", "1億円"),
        ("せいきゅうがく", "請求額"),
        ("こんげつのせいきゅうがく", "今月の請求額"),
        ("しはらいがく", "支払い額"),
        ("けいやくがく", "契約額"),
        ("こうにゅうがく", "購入額"),
        ("うりあげがく", "売上額"),
        ("にゅうきんがく", "入金額"),
        ("しゅっきんがく", "出金額"),
        ("こうじょがく", "控除額"),
        ("きぼうがく", "希望額"),
        ("もくひょうがく", "目標額"),
        ("しぶとい", "しぶとい"),
        ("しぶといね", "しぶといね"),
        ("いまえきにつきました", "今駅に着きました"),
        ("ごはんにしよう", "ご飯にしよう"),
        ("ろじっくあならいざ", "ロジックアナライザ"),
        ("ろじっくあならいざー", "ロジックアナライザー"),
        ("ゆにばーさるきばん", "ユニバーサル基板"),
        (
            "かいぎのじかんをかえられますか",
            "会議の時間を変えられますか",
        ),
        ("しようりょう", "使用量"),
        ("しようしょ", "仕様書"),
        ("ぎょうむにしようする", "業務に使用する"),
        ("ここにしようしょがある", "ここに仕様書がある"),
        ("いえにかえられますか", "家に帰られますか"),
        ("ろっぴゃくまんえん", "六百万円"),
        ("にじゅうさんおくえん", "二十三億円"),
        ("さんぜんまんにん", "三千万人"),
        ("3ねんせいのだいがくせい", "3年生の大学生"),
        (
            "しょうがく3ねんせいのだいがくけんがく",
            "小学3年生の大学見学",
        ),
        ("かれにじゅうまんえんをわたす", "彼に十万円を渡す"),
        ("こどもにひゃくまんえん", "子どもに百万円"),
        ("きゅうりょうはにじゅうまんえん", "給料は二十万円"),
        ("しはらいがくはにじゅうまんえん", "支払い額は二十万円"),
        ("そのえきにつきました", "その駅に着きました"),
        ("ここにしようしょ", "ここに仕様書"),
        ("おねがいね", "お願いね"),
    ] {
        let top = conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                candidates.first().map(|c| c.text().to_owned())
            })
            .unwrap();
        let mut dispatcher = Dispatcher::new_with_configuration(
            conversion.clone(),
            Arc::new(LearningService::memory()),
            Preferences {
                input_method: InputMethod::Kana,
                ..Preferences::default()
            },
        )
        .unwrap();
        let session = create_normal_session(&mut dispatcher, "quantity-regression.exe");
        for ch in reading.chars() {
            send_key(&mut dispatcher, session, char_key(ch));
        }
        let selected = issue_335_whole(&issue_335_segments(&send_key(
            &mut dispatcher,
            session,
            space_key(),
        )));
        let committed = send_key(&mut dispatcher, session, enter_key())
            .to_output()
            .commit;
        if top.as_deref() != Some(expected)
            || selected != expected
            || committed.as_deref() != Some(expected)
        {
            failures.push(format!("{reading}: top {top:?}, selected {selected:?}, commit {committed:?}, expected {expected}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn start_kana_conversion(
    conversion: &Arc<sakura_engine::dictionary::ConversionService>,
    learning: Arc<LearningService>,
    reading: &str,
) -> (Dispatcher, SessionId, OutputBuf) {
    let mut dispatcher = Dispatcher::new_with_configuration(
        conversion.clone(),
        learning,
        Preferences {
            input_method: InputMethod::Kana,
            ..Preferences::default()
        },
    )
    .unwrap();
    let session = create_normal_session(&mut dispatcher, "initial-selection.exe");
    for ch in reading.chars() {
        send_key(&mut dispatcher, session, char_key(ch));
    }
    let shown = send_key(&mut dispatcher, session, space_key());
    (dispatcher, session, shown)
}

#[test]
#[ignore = "needs the built system dictionary"]
fn issue_506_whole_path_survives_segment_operations() {
    let service = open_conversion();
    for action in ["enter", "click", "number", "next"] {
        let (mut dispatcher, session, shown) = start_kana_conversion(
            &service,
            Arc::new(LearningService::memory()),
            "1ぱくで8000えん",
        );
        assert_eq!(shown.preedit_text(), "1泊で8000円");
        let mut expected = "1泊で8000円".to_owned();
        let result = if action == "enter" {
            send_key(&mut dispatcher, session, enter_key())
        } else {
            send_key(&mut dispatcher, session, issue_335_right_key());
            // Digits start a new composition until the list has focus.
            let mut page = send_key(
                &mut dispatcher,
                session,
                KeyInput {
                    code: KeyCode::Tab,
                    ..space_key()
                },
            );
            assert_eq!(page.preedit_text(), expected);
            assert_eq!(page.selected_candidate(), Some(0));
            assert_eq!(page.candidate(0).unwrap().0, "泊で");
            let other = page.candidate(1).expect("alternative").0;
            assert_ne!(other, "泊で");
            if action == "click" {
                let reply = dispatcher.dispatch(
                    &Request::CommitCandidate {
                        session,
                        revision: 1,
                        candidate_index: 0,
                    },
                    &mut page,
                );
                assert_eq!(reply, Reply::Output);
                page
            } else {
                expected = format!("1{other}8000円");
                if action == "number" {
                    send_key(&mut dispatcher, session, char_key('2'))
                } else {
                    let next = send_key(&mut dispatcher, session, space_key());
                    assert_eq!(next.preedit_text(), expected);
                    send_key(&mut dispatcher, session, enter_key())
                }
            }
        };
        assert_eq!(result.commit_text(), Some(expected.as_str()), "{action}");
    }
}

#[test]
#[ignore = "needs the built system dictionary"]
fn issue_488_space_keeps_kana_after_a_particle() {
    assert_initial_conversion_and_commit(&[
        ("それもよ", "それもよ"),
        ("これがよ", "これがよ"),
        ("そちらもよ", "そちらもよ"),
        ("あなたもよ", "あなたもよ"),
        ("それもね", "それもね"),
        ("それでもいい", "それでも良い"),
        ("むしのね", "虫の音"),
        ("ひとのよ", "人の世"),
    ]);
    assert_learned_alternative(&open_conversion(), "それもよ", "それも良");
}

#[test]
#[ignore = "needs the built system dictionary"]
fn issue_508_kana_first_selection_respects_authority() {
    let service = open_conversion();
    for (reading, expected) in [
        ("おやすみなさい", "おやすみなさい"),
        ("になってたやつ", "になってたやつ"),
        ("まさかそんなことが", "まさかそんなことが"),
        ("そういうわけではない", "そういうわけではない"),
        ("そんなはずはないんだけど", "そんなはずはないんだけど"),
        ("わかりました", "分かりました"),
        ("なるほどわかりました", "なるほど分かりました"),
        (
            "まだわからないけどやってみる",
            "まだ分からないけどやってみる",
        ),
        ("ばかり", "ばかり"),
        ("だけ", "だけ"),
        ("には", "には"),
        ("しぶとい", "しぶとい"),
    ] {
        let (mut dispatcher, session, shown) =
            start_kana_conversion(&service, Arc::new(LearningService::memory()), reading);
        assert_eq!(shown.preedit_text(), expected, "{reading}");
        assert_eq!(
            send_key(&mut dispatcher, session, enter_key()).commit_text(),
            Some(expected),
            "{reading}"
        );
    }
    let learning = Arc::new(LearningService::memory());
    for _ in 0..10 {
        learning.learn("おやすみなさい", "オヤスミナサイ", 0, 2591);
    }
    let (mut dispatcher, session, shown) =
        start_kana_conversion(&service, learning, "おやすみなさい");
    assert_eq!(shown.preedit_text(), "オヤスミナサイ");
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some("オヤスミナサイ")
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn kana_hour_and_week_counters_select_and_commit_complete_numbers() {
    let mut failures = Vec::new();
    for (reading, spellings) in [
        ("じゅういちじ", ["11時", "十一時"]),
        ("じゅうにじ", ["12時", "十二時"]),
        ("じゅうさんじかん", ["13時間", "十三時間"]),
        ("にしゅうかん", ["2週間", "二週間"]),
        ("さんしゅうかん", ["3週間", "三週間"]),
        ("いっしゅうかん", ["1週間", "一週間"]),
        ("じゅういちじはん", ["11時半", "十一時半"]),
        ("にしゅうかんご", ["2週間後", "二週間後"]),
    ] {
        let candidates = candidates_for(reading);
        if !spellings
            .iter()
            .all(|spelling| candidates.iter().any(|text| text == spelling))
            || !candidates
                .first()
                .is_some_and(|text| spellings.contains(&text.as_str()))
        {
            failures.push(format!(
                "{reading}: candidate order {:?}",
                &candidates[..candidates.len().min(8)]
            ));
        }
        let mut dispatcher = open_dispatcher_with_input_method(InputMethod::Kana);
        let session = create_normal_session(&mut dispatcher, "kana-counter-regression.exe");
        for ch in reading.chars() {
            send_key(&mut dispatcher, session, char_key(ch));
        }
        let converted = send_key(&mut dispatcher, session, space_key()).to_output();
        let selected: String = converted
            .preedit
            .as_ref()
            .expect("converted preedit")
            .segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect();
        let committed = send_key(&mut dispatcher, session, enter_key())
            .to_output()
            .commit
            .unwrap_or_default();
        if !spellings.contains(&selected.as_str()) || committed != selected {
            failures.push(format!(
                "{reading}: selected {selected:?}, committed {committed:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn compound_number_words_keep_both_spellings() {
    // Compounds are their own lexicon entries, so the single-digit calibration
    // must not move them: both spellings stay reachable and the whole-reading
    // word still wins where upstream priced it first.
    let expectations: &[(&str, &str, &[&str], &str)] = &[
        ("ichigatsu", "いちがつ", &["1月", "一月"], ""),
        ("hachigatsu", "はちがつ", &["8月", "八月"], ""),
        ("ichinichi", "いちにち", &["一日", "1日"], "一日"),
        ("ichido", "いちど", &["一度", "1度"], "一度"),
        ("ichibann", "いちばん", &["一番", "1番"], "一番"),
    ];

    for (romaji, reading, required, top) in expectations {
        let mut dispatcher = open_dispatcher();
        let (composed, candidates) = convert(&mut dispatcher, romaji);
        assert_eq!(&composed, reading, "{romaji} composed {composed}");
        for surface in *required {
            assert!(
                candidates.iter().any(|item| item == surface),
                "{reading}: {surface} is unreachable ({:?})",
                &candidates[..candidates.len().min(8)]
            );
        }
        if !top.is_empty() {
            assert_eq!(
                &candidates[0],
                top,
                "{reading}: unexpected first candidate ({:?})",
                &candidates[..candidates.len().min(8)]
            );
        }
    }
}

/// A digit run is a neutral passthrough edge carrying the numeral class, so it
/// connects to the counter word that follows. Before #331 the rows other than
/// the last three had one candidate, the reading itself; `1じかん` and
/// `3じかん` already led with the dictionary word (kept).
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_331_digit_runs_lead_with_the_counter_word() {
    for (reading, expected) in [
        ("12じかん", "12時間"),
        ("24じかん", "24時間"),
        ("12じ", "12時"),
        ("10ぷん", "10分"),
        ("15ふん", "15分"),
        ("12にん", "12人"),
        ("11めい", "11名"),
        ("20けん", "20件"),
        ("30てん", "30点"),
        ("1じかん", "1時間"),
        ("3じかん", "3時間"),
        ("100えん", "100円"),
        ("12じはんからかいぎ", "12時半から会議"),
        ("8じごろにかえります", "8時ごろに帰ります"),
        ("1じかんはんかかる", "1時間半かかる"),
        ("2しゅうかんごにおくる", "2週間後に送る"),
        ("さんじかんほどねむった", "三時間ほど眠った"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead ({:?})",
            &candidates[..candidates.len().min(6)]
        );
    }
}

/// `%` is carried like a digit. Before #331 the first candidate was the reading.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_331_percent_sign_connects_to_the_following_word() {
    for (reading, expected) in [
        ("10ぱーせんと", "10%"),
        ("50%はさける", "50%は避ける"),
        ("8%のしょうひぜい", "8%の消費税"),
        ("10%ふえました", "10%増えました"),
        ("100%かんせい", "100%完成"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: {expected} must lead ({:?})",
            &candidates[..candidates.len().min(6)]
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn ranks_function_introduction_above_yesterday_introduction() {
    let candidates = candidates_for("きのうしょうかい");
    assert_eq!(
        candidates.first().map(String::as_str),
        Some("機能紹介"),
        "きのうしょうかい: unexpected first candidate ({:?})",
        &candidates[..candidates.len().min(8)]
    );
    assert!(
        candidates.iter().any(|item| item == "昨日紹介"),
        "きのうしょうかい: 昨日紹介 disappeared ({:?})",
        &candidates[..candidates.len().min(8)]
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn composes_prefix_with_function_introduction() {
    assert_eq!(top_text("ぜんきのうしょうかい"), "全機能紹介");
    assert_eq!(top_text("しんきのうしょうかい"), "新機能紹介");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn ranks_function_requirement_above_yesterday_requirement() {
    assert_eq!(top_text("きのうようけん"), "機能要件");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn ranks_function_component_above_yesterday_component() {
    assert_eq!(top_text("きのうこんぽーねんと"), "機能コンポーネント");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn preserves_standalone_yesterday() {
    assert_eq!(top_text("きのう"), "昨日");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn preserves_yesterday_date_compounds() {
    assert_eq!(top_text("きのういがい"), "昨日以外");
    assert_eq!(top_text("きのうげんざい"), "昨日現在");
    assert_eq!(top_text("きのうごご"), "昨日午後");
    assert_eq!(top_text("きのうあさ"), "昨日朝");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn preserves_existing_function_compounds_and_sibling_dates() {
    assert_eq!(top_text("きのういちらん"), "機能一覧");
    assert_eq!(top_text("きのうがいよう"), "機能概要");
    assert_eq!(top_text("きのうせっけい"), "機能設計");
    assert_eq!(top_text("きょう"), "今日");
    assert_eq!(top_text("あした"), "明日");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn ranks_more_function_compounds_above_yesterday_splits() {
    let wanted = [
        ("きのうついか", "機能追加"),
        ("きのうせいげん", "機能制限"),
        ("きのうかいぜん", "機能改善"),
        ("きのうかくちょう", "機能拡張"),
        ("きのうさくじょ", "機能削除"),
        ("きのうじっそう", "機能実装"),
        ("きのうきょうか", "機能強化"),
        ("きのうていし", "機能停止"),
        ("きのうようぼう", "機能要望"),
        ("きのうへんこう", "機能変更"),
        ("きのうせつめい", "機能説明"),
        ("きのうひょうか", "機能評価"),
        ("きのうかいはつ", "機能開発"),
        ("きのうてすと", "機能テスト"),
        ("きのうしよう", "機能仕様"),
        ("きのうてき", "機能的"),
        ("きのうじょう", "機能上"),
        ("きのうめい", "機能名"),
        ("きのうめん", "機能面"),
    ];
    for (reading, want) in wanted {
        assert_eq!(top_text(reading), want, "{reading}");
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn ranks_business_compounds_above_homophone_splits() {
    let wanted = [
        ("けんしゅうかんりょう", "検収完了"),
        ("けんしゅうしょ", "検収書"),
        ("けんしゅうしけん", "検収試験"),
        ("けっさいしょ", "決裁書"),
        ("けっさいしゃ", "決裁者"),
        ("いどうとどけ", "異動届"),
        ("しゅうぎょうきてい", "就業規程"),
        ("しゃないきてい", "社内規程"),
        ("ふくむきてい", "服務規程"),
        ("はいふきんじゅん", "配賦基準"),
        ("こうつうひせいさん", "交通費精算"),
        ("しょうひょうしょるい", "証憑書類"),
    ];
    for (reading, want) in wanted {
        assert_eq!(top_text(reading), want, "{reading}");
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn generic_candidate_quality_covers_reported_unregistered_readings() {
    for (reading, expected) in [
        ("きのうかくにん", "機能確認"),
        ("きのうぜんぱん", "機能全般"),
        ("きのうとうごう", "機能統合"),
    ] {
        let candidates = candidates_for(reading);
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(expected),
            "{reading}: generic compound coherence failed: {:?}",
            &candidates[..candidates.len().min(9)]
        );
    }

    let nin = candidates_for("にん");
    let whole = nin
        .iter()
        .position(|surface| surface == "人")
        .expect("にん keeps the whole-reading 人 candidate");
    let shortened = nin.iter().position(|surface| surface == "に");
    assert!(
        shortened.is_none_or(|shortened| whole < shortened),
        "にん: a shortened repair outranked the whole reading: {nin:?}"
    );

    let mut dispatcher = open_dispatcher();
    let (reading, ui_nin) = convert(&mut dispatcher, "ninn");
    assert_eq!(reading, "にん");
    assert_eq!(
        ui_nin.first().map(String::as_str),
        Some("人"),
        "にん: the user-facing path did not prefer the whole reading: {ui_nin:?}"
    );
    assert!(
        ui_nin.iter().take(9).all(|surface| surface != "に"),
        "にん: a shortened candidate reached the first page: {ui_nin:?}"
    );

    let azure = candidates_for("あじゅーる");
    assert_eq!(
        azure.first().map(String::as_str),
        Some("アジュール"),
        "あじゅーる: unexpected top candidate: {azure:?}"
    );
    assert!(
        azure.iter().take(9).any(|surface| surface == "Azure"),
        "あじゅーる: exact Azure spelling left the first page: {azure:?}"
    );
    assert!(
        azure.iter().take(9).all(|surface| {
            !surface.starts_with("あジュール")
                && !surface.starts_with("亜ジュール")
                && !surface.starts_with("亜joule")
                && !surface.starts_with("亜Joule")
        }),
        "あじゅーる: low-evidence mosaic reached the first page: {azure:?}"
    );

    let weekly = candidates_for("しゅうじ");
    assert!(
        weekly.iter().take(9).any(|surface| surface == "週次"),
        "しゅうじ: 週次 is missing from the first page: {weekly:?}"
    );
}

fn assert_candidate_precedes(
    reading: &str,
    candidates: &[String],
    expected: &str,
    displaced: &str,
) {
    let expected_at = candidates
        .iter()
        .position(|candidate| candidate == expected)
        .unwrap_or_else(|| panic!("{reading}: missing expected {expected}: {candidates:?}"));
    let displaced_at = candidates
        .iter()
        .position(|candidate| candidate == displaced)
        .unwrap_or_else(|| panic!("{reading}: missing displaced {displaced}: {candidates:?}"));
    assert!(
        expected_at < displaced_at,
        "{reading}: expected {expected} at {expected_at} before {displaced} at {displaced_at}: {candidates:?}"
    );
}

fn assert_exact_surface_is_not_replaced(reading: &str, candidates: &[String], displaced: &str) {
    let exact_at = candidates
        .iter()
        .position(|candidate| candidate == reading)
        .unwrap_or_else(|| panic!("{reading}: missing exact surface: {candidates:?}"));
    if let Some(displaced_at) = candidates
        .iter()
        .position(|candidate| candidate == displaced)
    {
        assert!(
            exact_at < displaced_at,
            "{reading}: exact surface ranked at {exact_at} after {displaced} at {displaced_at}: {candidates:?}"
        );
    }
}

/// Issue #108: recent shipped-dictionary regressions must not let generated
/// calendar surfaces or a lossy fuzzy splice outrank the exact phrase a user
/// typed. The assertions use the public dictionary candidate page and do not
/// seed or inspect private learning state.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_108_shipped_dictionary_keeps_recent_general_japanese_leaders() {
    for (reading, expected, calendar_splices) in [
        (
            "つづけようか",
            "続けようか",
            ["続け８日", "続け8日", "続け八日"],
        ),
        (
            "すすめようか",
            "進めようか",
            ["進め８日", "進め8日", "進め八日"],
        ),
    ] {
        let candidates = candidates_for(reading);
        for splice in calendar_splices {
            assert_candidate_precedes(reading, &candidates, expected, splice);
        }
    }

    let labor = candidates_for("ろうりょく");
    assert_candidate_precedes("ろうりょく", &labor, "労力", "ロウ力");

    let lossless = candidates_for("してきますからね");
    assert_candidate_precedes(
        "してきますからね",
        &lossless,
        "してきますからね",
        "指摘ますからね",
    );
}

/// Issue #108: an isolated exact reading must not be replaced by an
/// unrelated one-character Advanced repair. Check both conversion and the
/// clean prediction worker without any learning service or durable profile.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_108_clean_short_readings_keep_conversion_and_prediction_exact() {
    for (romaji, reading, displaced) in [
        ("ite", "いて", "って"),
        ("i", "い", "お"),
        ("nani", "なに", "ない"),
    ] {
        let mut dispatcher = open_dispatcher();
        let (composed, candidates) = convert(&mut dispatcher, romaji);
        assert_eq!(composed, reading, "{romaji}: unexpected composed reading");
        assert_exact_surface_is_not_replaced(reading, &candidates, displaced);

        let predictions = predictions_for(reading);
        assert!(
            !predictions.is_empty(),
            "{reading}: isolated prediction returned no candidates"
        );
        assert!(
            predictions.iter().all(|(candidate_reading, surface)| {
                candidate_reading.starts_with(reading) && surface != displaced
            }),
            "{reading}: isolated prediction escaped the exact prefix or exposed replacement {displaced}: {predictions:?}"
        );
        assert!(
            predictions
                .iter()
                .all(|(_, surface)| surface != displaced),
            "{reading}: isolated prediction exposed Advanced replacement {displaced}: {predictions:?}"
        );
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn prediction_prefers_exact_readings_and_does_not_repair_known_words() {
    let oracle = predictions_for("おらくる");
    assert_eq!(
        oracle.first().map(|(_, surface)| surface.as_str()),
        Some("オラクル"),
        "おらくる: an extension outranked the exact reading: {oracle:?}"
    );

    let should = predictions_for("すべき");
    assert!(
        should
            .iter()
            .all(|(reading, _)| reading.starts_with("すべき")),
        "すべき: a known exact reading triggered unrelated repair predictions: {should:?}"
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn conversion_candidates_do_not_show_bracket_tags() {
    let readings = [
        "きのう",
        "きのうしょうかい",
        "きのうしよう",
        "きのうてすと",
        "あまぞん",
        "amazon",
    ];
    for reading in readings {
        open_conversion()
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                for candidate in candidates {
                    let annotation = candidate.annotation();
                    assert!(
                        !annotation.starts_with('['),
                        "{reading} / {} shows bracket tag {annotation:?}",
                        candidate.text()
                    );
                }
            })
            .unwrap_or_else(|error| panic!("{reading}: {error}"));
    }
}

/// Issue #101: the glossary the IT overlay is generated from is a *glossary*,
/// so it supplies each term's Japanese expansion, not the reading a user types.
/// `ACM` was reachable only from `えーだぶりゅーえすさーてぃふぃけーとまねーじゃー`;
/// `XML`, `TLS` and `UDP` carried nothing but their Latin spelling; and the
/// glossary's compound-only headwords left `IT Phase`, `SSH Key` and
/// `GPU Shape` in the image with no bare `IT`, `SSH` or `GPU` behind them. Of
/// the 687 acronyms in the shipped sources only 207 could be reached by
/// spelling their letters, and `じーぴーゆー` answered `CPU`.
const ISSUE_101_SPOKEN_READINGS: &[(&str, &str)] = &[
    // Absent from the image entirely until the overlay carried them.
    ("あいてぃー", "IT"),
    ("えすえすえいち", "SSH"),
    ("えすえすえる", "SSL"),
    ("じーぴーゆー", "GPU"),
    ("じーゆーあい", "GUI"),
    ("おーおーす", "OAuth"),
    ("あいぴーぶいふぉー", "IPv4"),
    ("あいぴーぶいろく", "IPv6"),
    ("しゃーにごーろく", "SHA-256"),
    ("えむでぃーふぁいぶ", "MD5"),
    ("べーすろくじゅうよん", "Base64"),
    ("あすきー", "ASCII"),
    ("ゆにこーど", "Unicode"),
    ("じーしーぴー", "GCP"),
    ("いーしーつー", "EC2"),
    ("ぴーえいちぴー", "PHP"),
    ("えすえむてぃーぴー", "SMTP"),
    // In the image, but reachable only by typing Latin letters.
    ("えっくすえむえる", "XML"),
    ("てぃーえるえす", "TLS"),
    ("ゆーでぃーぴー", "UDP"),
    ("てぃーしーぴー", "TCP"),
    // In the image, but reachable only through the Japanese expansion.
    ("えーしーえむ", "ACM"),
    ("えーしーえす", "ACS"),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_101_it_terms_are_reachable_from_their_spoken_reading() {
    let conversion = open_conversion();
    let mut unreachable = Vec::new();
    for &(reading, surface) in ISSUE_101_SPOKEN_READINGS {
        let found = conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                candidates
                    .iter()
                    .any(|candidate| candidate.text() == surface)
            })
            .unwrap_or_else(|error| panic!("{reading}: {error}"));
        if !found {
            unreachable.push(format!("{reading} -> {surface}"));
        }
    }
    assert!(
        unreachable.is_empty(),
        "readings that still cannot reach their IT term: {unreachable:?}"
    );
}

/// Letter-spelled readings that answered the *wrong* acronym before the
/// overlay, with the acronym each one has to answer now.
///
/// Measured, not guessed: the same 754 readings were converted against a
/// dictionary built from HEAD and against one built with the overlay, and
/// the two leaders were compared. These sixteen changed leader while the
/// displaced string was itself a real dictionary entry -- reached from this
/// reading only by a fuzzy edge, because the right acronym was absent.
///
/// A wrong first candidate is worse than a missing one: it is the answer a
/// user accepts without looking. `じーぴーゆー` answering `CPU` is the
/// report this issue opened with.
const ISSUE_101_LETTER_READING_CORRECTIONS: &[(&str, &str, &str)] = &[
    ("あいてぃー", "ID", "IT"),
    ("あーるえーじー", "RAC", "RAG"),
    ("いーえすぴー", "ESB", "ESP"),
    ("えいちぴーしー", "HBC", "HPC"),
    ("えすえすでぃー", "SST", "SSD"),
    ("しーぴーえす", "CBS", "CPS"),
    ("じーでぃー", "CD", "GD"),
    ("じーぴーゆー", "CPU", "GPU"),
    ("てぃーえいちてぃー", "DHT", "THT"),
    ("でぃーあい", "TI", "DI"),
    ("びーえむ", "PM", "BM"),
    ("びーじーぴー", "BCP", "BGP"),
    ("びーびーあーる", "PBR", "BBR"),
    ("ぴーえいちぴー", "BHP", "PHP"),
    ("ぴーぴーあーる", "PBR", "PPR"),
    ("ぴーぴーてぃー", "PBT", "PPT"),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_101_letter_readings_answer_their_own_acronym() {
    let mut wrong = Vec::new();
    for &(reading, displaced, expected) in ISSUE_101_LETTER_READING_CORRECTIONS {
        let candidates = candidates_for(reading);
        if candidates.first().map(String::as_str) != Some(expected) {
            wrong.push(format!(
                "{reading}: expected {expected} to lead (it used to answer \"{displaced}\"), got {candidates:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // The displaced acronyms must still own the readings that are actually
    // theirs -- the fix is a correction, not a swap.
    assert_eq!(top_text("しーぴーゆー"), "CPU");
    assert_eq!(top_text("ぴーえむ"), "PM");
}

/// The 32 readings where an added IT row landed on a reading the shipped
/// image already answered with a dictionary entry of its own, and the word
/// that has to keep leading it.
///
/// Derived, not guessed: every (reading, surface) pair of a dictionary built
/// from HEAD was dumped and intersected with the overlay's 754 kana readings.
/// Where the IT term outranked the existing word it is re-priced in
/// `data/curated-terms.tsv` to yield -- to cost 9000, or 16000 where 9000 was
/// not enough. Yielding rank one is not the same as disappearing, so the test
/// also holds the IT term reachable; it lands between rank two and rank seven.
///
/// Eight further readings were dropped from the overlay outright rather than
/// re-priced, because adding an exact entry took a common word out of the
/// candidate list entirely instead of merely reordering it: `しすく`/CISC
/// (雫), `ぞっど`/Zod (ゾッと), `ぴんぐ`/ping (ピンク), `ふぁいど`/FIDO
/// (ファイト), `ぶりん`/BRIN (プリン), `ぐろっく`/Grok (クロック, 黒く),
/// `へろく`/Heroku (平六), and `での`/Deno -- the last because `での` is an
/// ordinary particle sequence, not a typo neighbour. All eight stay reachable
/// through their ASCII reading.
///
/// This is the boundary the project's own rule draws: an IT gain may not be
/// paid for with a general-Japanese regression. A future re-pricing that
/// hands one of these readings back to the IT term fails here.
const ISSUE_101_CONTESTED_READINGS: &[(&str, &str, &str)] = &[
    ("あいえー", "アイエー", "IA"),
    ("あしっど", "アシッド", "ACID"),
    ("あすきー", "アスキー", "ASCII"),
    ("あっぷすとりーむ", "アップストリーム", "AppStream"),
    ("あんどろいど", "アンドロイド", "Android"),
    ("いんてる", "インテル", "Intel"),
    ("いーさねっと", "イーサネット", "Ethernet"),
    ("うの", "宇野", "UNO"),
    ("えくせる", "エクセル", "Excel"),
    ("えりくさー", "エリクサー", "Elixir"),
    ("かふか", "カフカ", "Kafka"),
    ("くろんじょぶ", "cronジョブ", "CronJob"),
    ("ぐらぶ", "グラブ", "GRUB"),
    ("ぐーぐる", "グーグル", "Google"),
    ("さいだー", "サイダー", "CIDR"),
    ("さむ", "寒", "SAM"),
    ("ぜふぁー", "ゼファー", "Zephyr"),
    ("だっくす", "ダックス", "DAX"),
    ("とむる", "止むる", "TOML"),
    ("どら", "ドラ", "DORA"),
    ("はすける", "は透ける", "Haskell"),
    ("ばーと", "バーと", "BERT"),
    ("ぱむ", "パム", "PAM"),
    ("ぴーしーえー", "ピー・シー・エー", "PCA"),
    ("やっぷ", "ヤップ", "Yup"),
    ("ゆにこーど", "ユニコード", "Unicode"),
    ("ゆーちゅーぶ", "ユーチューブ", "YouTube"),
    ("らすと", "ラスト", "Rust"),
    ("りすく", "リスク", "RISC"),
    ("りぽじとり", "リポジトリ", "repository"),
    ("れすと", "レスト", "REST"),
    ("わっつあっぷ", "ワッツアップ", "WhatsApp"),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_101_contested_readings_keep_their_existing_leader() {
    let conversion = open_conversion();
    let mut wrong = Vec::new();
    for &(reading, existing, it_term) in ISSUE_101_CONTESTED_READINGS {
        let candidates = conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                candidates
                    .iter()
                    .map(|candidate| candidate.text().to_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|error| panic!("{reading}: {error}"));
        if candidates.first().map(String::as_str) != Some(existing) {
            wrong.push(format!(
                "{reading}: expected {existing} to lead, got {candidates:?}"
            ));
        }
        // Yielding rank one is not the same as disappearing: the IT term still
        // has to be reachable, or the row bought nothing.
        if !candidates.iter().any(|candidate| candidate == it_term) {
            wrong.push(format!(
                "{reading}: {it_term} is unreachable, {candidates:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Adding an exact entry for a reading stops the engine expanding that reading
/// fuzzily, so words the fuzzy list used to carry drop out of it. Thirty-four
/// such drops were measured across the 754 overlay readings -- `じーぴーゆー`
/// alone went from 108 candidates to two.
///
/// That is the intended shape of the fix, but only while every dropped word is
/// still reachable from the reading that is actually its own. These are the
/// dropped words a Japanese user would really type, paired with that reading.
const ISSUE_101_PRUNED_FUZZY_PATHS: &[(&str, &str)] = &[
    ("あぶろう", "炙ろう"),
    ("あぶろう", "焙ろう"),
    ("おかん", "悪寒"),
    ("めんたい", "明太"),
    ("しゅんた", "春太"),
    ("うめお", "梅雄"),
    ("あいびー", "アイビー"),
    ("あんぶろ", "アンブロ"),
    ("ぶりんく", "ブリンク"),
    ("しーでぃー", "シーディー"),
    ("しーぴーゆー", "プロセッサ"),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_101_pruned_fuzzy_paths_stay_reachable_from_their_own_reading() {
    let mut lost = Vec::new();
    for &(reading, surface) in ISSUE_101_PRUNED_FUZZY_PATHS {
        let candidates = candidates_for(reading);
        if !candidates.iter().any(|candidate| candidate == surface) {
            lost.push(format!("{reading}: {surface} is gone, got {candidates:?}"));
        }
    }
    assert!(
        lost.is_empty(),
        "the overlay may prune a fuzzy path, never a word: {lost:#?}"
    );
}

/// Every kana reading the overlay adds must be spelled in kana. A reading that
/// mixes scripts is reachable from no input path at all, and would be a typo
/// that silently ships as a dead row.
#[test]
fn issue_101_curated_kana_readings_are_well_formed() {
    let curated = dictc_core::parse_entries(
        "data/curated-terms.tsv",
        include_str!("../../../data/curated-terms.tsv"),
    )
    .expect("curated terms");
    let mut kana = BTreeMap::new();
    for entry in &curated {
        if entry.reading.is_ascii() {
            continue;
        }
        assert!(
            entry
                .reading
                .chars()
                .all(|c| matches!(c, '\u{3041}'..='\u{3096}' | 'ー')),
            "{} is neither ASCII nor hiragana",
            entry.reading
        );
        kana.insert(entry.reading.as_str(), entry.surface.as_str());
    }
    assert!(
        kana.len() > 400,
        "the overlay carries only {} kana readings",
        kana.len()
    );
    for &(reading, _, it_term) in ISSUE_101_CONTESTED_READINGS {
        assert!(
            kana.contains_key(reading),
            "{reading} is pinned as contested but {it_term} no longer claims it"
        );
    }
}

/// Issue #282: `(reading, the word that must lead it, the IT glossary term
/// that must stay right behind)`. The glossary's discount on a Mozc match
/// (`移行` at Mozc cost - 400) used to outrank the word Mozc itself ranks
/// first; the importer now prices such a term just behind that word.
const ISSUE_282_SHORT_READINGS: &[(&str, &str, Option<&str>)] = &[
    ("いこう", "以降", Some("移行")),
    ("しゃさい", "車載", Some("社債")),
    ("かいぎょう", "改行", None),
    ("してき", "指摘", None),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_282_short_readings_lead_with_the_upstream_word() {
    let mut wrong = Vec::new();
    for &(reading, leader, glossary_term) in ISSUE_282_SHORT_READINGS {
        let candidates = candidates_for(reading);
        if candidates.first().map(String::as_str) != Some(leader) {
            wrong.push(format!(
                "{reading}: expected {leader} to lead, got {candidates:?}"
            ));
        }
        if let Some(glossary_term) = glossary_term {
            if candidates.get(1).map(String::as_str) != Some(glossary_term) {
                wrong.push(format!(
                    "{reading}: expected {glossary_term} right behind {leader}, got {candidates:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #282: `漢字` and `欲しい` trail a kana-spelled or ordinary leader
/// (`感じ`, the auxiliary `ほしい`) that the rule deliberately leaves alone;
/// learning promotes them after one selection. They must stay one step away.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_282_learned_short_words_stay_one_step_from_the_top() {
    for (reading, surface) in [("かんじ", "漢字"), ("ほしい", "欲しい")] {
        let candidates = candidates_for(reading);
        let rank = candidates.iter().position(|candidate| candidate == surface);
        assert!(
            rank.is_some_and(|rank| rank <= 1),
            "{reading}: expected {surface} in the first two, got {candidates:?}"
        );
    }
}

// #305: one 返信 correction must displace accumulated 変身 learning in a fresh
// session; both exact right IDs come from the built dictionary.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_305_henshin_correction_beats_accumulated_learning() {
    let conversion = open_conversion();
    let keys = conversion
        .with_candidates("へんしん", ConversionOptions::default(), |candidates| {
            ["変身", "返信"].map(|surface| {
                let right_id = candidates
                    .iter()
                    .find(|candidate| candidate.text() == surface)
                    .and_then(|candidate| candidate.segments().last())
                    .unwrap_or_else(|| panic!("missing {surface} in the built dictionary"))
                    .right_id;
                (surface, right_id)
            })
        })
        .expect("へんしん conversion");
    let learning = Arc::new(LearningService::memory());
    for _ in 0..15 {
        learning.learn("へんしん", keys[0].0, 0, keys[0].1);
    }
    let mut dispatcher = Dispatcher::new_with_services(conversion, Arc::clone(&learning))
        .expect("isolated learning dispatcher");
    let first = create_normal_session(&mut dispatcher, "issue-305-henshin-choice.exe");
    assert_eq!(
        commit_named_converted_romaji(&mut dispatcher, first, "hennshinn", "返信"),
        "返信"
    );
    assert!(matches!(
        dispatcher.dispatch(
            &Request::ResetDocumentContext { session: first },
            &mut OutputBuf::new(),
        ),
        Reply::Message(Response::Ok)
    ));
    let exact = learning.preference("へんしん", 0, keys).exact;
    let fresh = create_normal_session(&mut dispatcher, "issue-305-henshin-fresh.exe");
    assert_ne!(first, fresh);
    type_romaji(&mut dispatcher, fresh, "hennshinn");
    let selected = send_key(&mut dispatcher, fresh, space_key())
        .preedit_text()
        .to_owned();
    let committed = send_key(&mut dispatcher, fresh, enter_key())
        .to_output()
        .commit;
    assert_eq!(
        (selected.as_str(), committed.as_deref()),
        ("返信", Some("返信"))
    );
    assert_eq!(
        exact,
        Some(1),
        "the dictionary's exact right ID must match learning"
    );
}

// #305/#282: a single near-candidate choice must be selected and committed on
// repetition in a fresh session, not just remain present in the candidate list.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_305_one_kannji_selection_is_selected_and_committed_next_time() {
    for (reading, romaji, surface) in [("かんじ", "kannji", "漢字"), ("ほしい", "hoshii", "欲しい")]
    {
        let conversion = open_conversion();
        let rank = conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                candidates
                    .iter()
                    .position(|candidate| candidate.text() == surface)
            })
            .expect("short-reading conversion");
        assert!(
            rank.is_some_and(|rank| rank <= 1),
            "#282 near-candidate floor: {reading}"
        );
        let learning = Arc::new(LearningService::memory());
        let mut dispatcher = Dispatcher::new_with_services(conversion, learning)
            .expect("isolated learning dispatcher");
        let first = create_normal_session(&mut dispatcher, "issue-305-short-choice.exe");
        assert_eq!(
            commit_named_converted_romaji(&mut dispatcher, first, romaji, surface),
            surface
        );
        assert!(matches!(
            dispatcher.dispatch(
                &Request::ResetDocumentContext { session: first },
                &mut OutputBuf::new(),
            ),
            Reply::Message(Response::Ok)
        ));
        let fresh = create_normal_session(&mut dispatcher, "issue-305-short-fresh.exe");
        assert_ne!(first, fresh);
        type_romaji(&mut dispatcher, fresh, romaji);
        let selected = send_key(&mut dispatcher, fresh, space_key())
            .preedit_text()
            .to_owned();
        let committed = send_key(&mut dispatcher, fresh, enter_key())
            .to_output()
            .commit;
        assert_eq!(
            (selected.as_str(), committed.as_deref()),
            (surface, Some(surface)),
            "{reading}: a learned near choice must reach the document"
        );
    }
}

/// Issue #282: a yielded glossary term keeps leading the IT compounds it
/// belongs to, and a loanword spelled as its reading (`ヌル`/`ナル`, `リント`,
/// `ラン`) does not yield at all, because a lifted word cost would reach every
/// compound built from it.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_282_it_compounds_still_lead_after_the_yield() {
    let mut wrong = Vec::new();
    for (reading, compound) in [
        ("でーたいこう", "データ移行"),
        ("いこうさぎょう", "移行作業"),
        ("しゃさいきき", "車載機器"),
        ("ぬるちぇっく", "ナルチェック"),
        ("ぬるぽいんた", "ナルポインタ"),
        ("りんとえらー", "リントエラー"),
        ("らんかんすう", "ラン関数"),
        ("わーくふろーらん", "ワークフローラン"),
    ] {
        let top = top_text(reading);
        if top != compound {
            wrong.push(format!("{reading}: expected {compound}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #282: Mozc prices `曲` below `癖` and `夫妻` below `負債` in the same
/// class, which the glossary's discount used to hide. The yield exposed both
/// in every phrase, so `data/conversion-priorities.tsv` re-prices `癖` and
/// `負債` ahead of them. The name-suffix `夫妻` edge is a different edge.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_282_repriced_homophones_lead_in_every_context() {
    let mut wrong = Vec::new();
    for (reading, leader) in [("くせ", "癖"), ("ふさい", "負債")] {
        let candidates = candidates_for(reading);
        if candidates.first().map(String::as_str) != Some(leader) {
            wrong.push(format!(
                "{reading}: expected {leader} to lead, got {candidates:?}"
            ));
        }
    }
    for (reading, phrase) in [
        ("くせがある", "癖がある"),
        ("くせになる", "癖になる"),
        ("ふさいがある", "負債がある"),
        ("ふさいをかかえる", "負債を抱える"),
        ("やまだふさい", "山田夫妻"),
    ] {
        let top = top_text(reading);
        if top != phrase {
            wrong.push(format!("{reading}: expected {phrase}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #336: noun homophones whose expected word lost on a price, on the
/// per-reading edge limit or for want of a compound edge. Each sentence led
/// with the homophone (餡, 正体, 最終盤, 方, ...) before the rows in
/// `data/conversion-priorities.tsv` re-priced the expected word.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_336_noun_homophones_lead_in_the_sentences_that_lost() {
    let mut wrong = Vec::new();
    for (reading, expected) in [
        ("しょうたいをおくりました", "招待を送りました"),
        (
            "のちほどかれんだーのしょうたいをおおくりします",
            "後ほどカレンダーの招待をお送りします",
        ),
        (
            "さいしゅうばんをかくにんしていただきたくぞんじます",
            "最終版を確認していただきたく存じます",
        ),
        (
            "けいやくしょのあんをおおくりします",
            "契約書の案をお送りします",
        ),
        (
            "ぎょうむいたくけいやくのあんをおおくりします",
            "業務委託契約の案をお送りします",
        ),
        ("れつのかたをへんこうするとき", "列の型を変更するとき"),
        ("ふどうしょうすうてんのひかく", "浮動小数点の比較"),
        ("もどりちのかたをめいじする", "戻り値の型を明示する"),
    ] {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #336: the compound edges lead as whole words, alone and in a short
/// phrase. Before the rows 因子性, 不動小数点, 検索昨日, 昨日フラグ, 一次停止 and
/// 最終盤 led their readings.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_336_compound_rows_lead_as_whole_words() {
    let mut wrong = Vec::new();
    for (reading, expected) in [
        ("さいしゅうばん", "最終版"),
        ("さいしゅうばんをかくにん", "最終版を確認"),
        ("ふどうしょうすうてん", "浮動小数点"),
        ("きのうふらぐ", "機能フラグ"),
        ("きのうふらぐをおん", "機能フラグをオン"),
        ("けんさくきのう", "検索機能"),
        ("いんしぜい", "印紙税"),
        ("いんしぜいをのうふ", "印紙税を納付"),
        ("いちじていし", "一時停止"),
        ("いちじていしする", "一時停止する"),
    ] {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #336: the rows must not move the readings they sit next to. These
/// leaders were already correct before the rows, so a failure here means a
/// row price spilled into a bare reading or a general sentence.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_336_rows_leave_the_neighbouring_leaders_alone() {
    let mut wrong = Vec::new();
    for (reading, expected) in [
        ("かた", "方"),
        ("れつのかた", "列の方"),
        ("ひだりのかたがいたい", "左の方が痛い"),
        ("きのう", "昨日"),
        ("あん", "案"),
        ("あんをだす", "案を出す"),
        ("しょうたい", "招待"),
        ("しょうたいじょう", "招待状"),
        ("しょうたいする", "招待する"),
        // 戻り値 needs no row: #332 prices its alias 返り値 behind it.
        ("もどりち", "戻り値"),
    ] {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #291: `(reading, yielded glossary surface, owner)` for every edge the
/// glossary importer priced behind the word that owns its reading, read from
/// the checked-in report so a new yield is covered without editing this file.
fn issue_291_upstream_yields() -> Vec<(&'static str, &'static str, &'static str)> {
    include_str!("../../../data/it-terms.report.json")
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_end_matches(',').strip_prefix('"')?;
            let line = line.strip_suffix('"')?;
            let (edge, owner) = line.split_once(", below ")?;
            let (reading, rest) = edge.split_once('/')?;
            let (surface, _) = rest.split_once(": ")?;
            Some((reading, surface, owner))
        })
        .collect()
}

/// Issue #291: the IT coherence passes used to lift a yielded glossary edge
/// back over its owner whenever the reading was converted by itself
/// (`きょうかい` -> `境界` instead of `協会`). Every yielded reading now leads
/// with its owner, unless `data/conversion-priorities.tsv` re-prices the
/// yielded surface itself (`癖`, `負債`), which then decides rank one.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_291_yielded_readings_lead_with_their_owner_alone() {
    let priorities = include_str!("../../../data/conversion-priorities.tsv");
    let repriced = |reading: &str, surface: &str| {
        priorities.lines().any(|line| {
            let mut columns = line.split('\t');
            columns.next() == Some(reading) && columns.next() == Some(surface)
        })
    };
    let yields = issue_291_upstream_yields();
    assert!(
        yields.len() >= 30,
        "the report no longer lists the upstream yields: {yields:?}"
    );
    let mut wrong = Vec::new();
    for (reading, surface, owner) in yields {
        if repriced(reading, surface) {
            continue;
        }
        let candidates = candidates_for(reading);
        if candidates.first().map(String::as_str) != Some(owner) {
            wrong.push(format!(
                "{reading}: expected {owner} ahead of the yielded {surface}, got {candidates:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #291: inside a longer reading a yielded word is ordinary IT
/// evidence, so the compounds and phrases built from it keep leading.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_291_compounds_of_yielded_words_still_lead() {
    let mut wrong = Vec::new();
    for (reading, compound) in [
        ("きょうかいいしき", "境界意識"),
        ("じょうちょうか", "冗長化"),
        ("したうけほう", "下請法"),
        ("けっかんみつど", "欠陥密度"),
        ("ていけいぶん", "定型文"),
        ("ちょうかきんむ", "超過勤務"),
    ] {
        let top = top_text(reading);
        if top != compound {
            wrong.push(format!("{reading}: expected {compound}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #307: the first entry is a preservation case; the other three need
/// whole-word calibration or restoration after the Mozc cost trim.
const ISSUE_307_LOANWORDS: &[(&str, &str, &str)] = &[
    ("menshonn", "めんしょん", "メンション"),
    ("anninsuto-ru", "あんいんすとーる", "アンインストール"),
    (
        "kontoribyu-shonn",
        "こんとりびゅーしょん",
        "コントリビューション",
    ),
    ("mainanba-", "まいなんばー", "マイナンバー"),
];

fn issue_307_candidate_costs(candidates: &[sakura_core::ConversionCandidate]) -> String {
    candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "{index}: {:?} cost={} evidence={:?}",
                candidate.text(),
                candidate.cost,
                candidate.evidence_class()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn issue_307_check_lexical_top(
    conversion: &sakura_engine::dictionary::ConversionService,
    reading: &str,
    expected: &str,
    options: ConversionOptions,
    failures: &mut Vec<String>,
) {
    conversion
        .with_candidates(reading, options, |candidates| {
            let correct = candidates.first().is_some_and(|candidate| {
                candidate.text() == expected
                    && candidate.evidence_class() == sakura_core::CandidateEvidence::ExactSystem
                    && candidate.origin() == sakura_core::conversion::CandidateOrigin::Direct
                    && candidate.has_full_system_coverage(reading.len())
            });
            if !correct {
                failures.push(format!(
                    "{reading}: expected whole exact-system {expected}; options={options:?}\n{}",
                    issue_307_candidate_costs(candidates)
                ));
            }
        })
        .unwrap_or_else(|error| panic!("{reading}: conversion failed: {error}"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_307_loanwords_lead_as_whole_lexical_words() {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for &(_, reading, expected) in ISSUE_307_LOANWORDS {
        issue_307_check_lexical_top(
            &conversion,
            reading,
            expected,
            ConversionOptions::default(),
            &mut failures,
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_307_loanwords_remain_whole_through_commit() {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for &(romaji, reading, expected) in ISSUE_307_LOANWORDS {
        // A new memory-only learning store and session prevent one case's
        // commit or domain context from changing the next case's selection.
        let mut dispatcher = open_dispatcher_with_input_method(InputMethod::Romaji);
        let session = create_normal_session(&mut dispatcher, "issue-307-loanwords.exe");
        let typed = type_romaji(&mut dispatcher, session, romaji).to_output();
        let composed: String = typed
            .preedit
            .as_ref()
            .map(|preedit| {
                preedit
                    .segments
                    .iter()
                    .map(|segment| segment.text.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let converted = send_key(&mut dispatcher, session, space_key()).to_output();
        let preedit: String = converted
            .preedit
            .as_ref()
            .map(|preedit| {
                preedit
                    .segments
                    .iter()
                    .map(|segment| segment.text.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let committed = send_key(&mut dispatcher, session, enter_key()).to_output();
        if composed != reading
            || preedit != expected
            || committed.commit.as_deref() != Some(expected)
        {
            // The wire candidates expose surfaces, not costs. Print them
            // together with the full core list and its actual ranking costs.
            let costs = conversion
                .with_candidates(
                    reading,
                    ConversionOptions::default(),
                    issue_307_candidate_costs,
                )
                .expect("loanword cost diagnostics");
            failures.push(format!(
                "{romaji}: expected reading={reading}, surface={expected}; \
                 composed={composed:?}, preedit={preedit:?}, commit={:?}, \
                 wire_candidates={:?}\ncore candidates:\n{costs}",
                committed.commit, converted.candidates
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_307_does_not_reprice_constituents_or_japanese_words() {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for it_bias_per_mille in [0, 100] {
        let options = ConversionOptions {
            it_bias_per_mille,
            ..ConversionOptions::default()
        };
        for (reading, expected) in [
            ("いんすとーる", "インストール"),
            ("なんばー", "ナンバー"),
            ("めんてなー", "メンテナー"),
            ("あんない", "案内"),
            ("まいにち", "毎日"),
            ("めんせき", "面積"),
            ("しょうかい", "紹介"),
            ("しょうめん", "正面"),
        ] {
            conversion
                .with_candidates(reading, options, |candidates| {
                    if candidates.first().map(|candidate| candidate.text()) != Some(expected) {
                        failures.push(format!(
                            "{reading}: expected {expected}; IT bias={it_bias_per_mille}\n{}",
                            issue_307_candidate_costs(candidates)
                        ));
                    }
                })
                .unwrap_or_else(|error| panic!("{reading}: {error}"));
        }
        // Preserve full inventories in RED/GREEN logs for comparison without
        // inventing leaders for these ambiguous standalone constituents.
        for reading in ["めん", "あん", "まい", "とり"] {
            conversion
                .with_candidates(reading, options, |candidates| {
                    eprintln!(
                        "#307 constituent {reading}, IT bias={it_bias_per_mille}:\n{}",
                        issue_307_candidate_costs(candidates)
                    );
                    if candidates.is_empty() {
                        failures.push(format!("{reading}: no constituent candidates; {options:?}"));
                    }
                })
                .unwrap_or_else(|error| panic!("{reading}: {error}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_307_loanwords_survive_it_bias_and_search_limits() {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for it_bias_per_mille in [0, 100, 1_000] {
        for max_candidates in [18, ConversionOptions::default().max_candidates] {
            let options = ConversionOptions {
                it_bias_per_mille,
                max_it_boost: 800,
                max_candidates,
                ..ConversionOptions::default()
            };
            for &(_, reading, expected) in ISSUE_307_LOANWORDS {
                issue_307_check_lexical_top(&conversion, reading, expected, options, &mut failures);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// #306: measured old leaders from sweep306-old-on.tsv, with 小川 read こがわ.
const ISSUE_306_R1_CONTROLS: &[(&str, &str)] = &[
    ("いしがわ", "石川"),
    ("いちがわ", "市川"),
    ("たまがわ", "多摩川"),
    ("きそがわ", "木曽川"),
    ("こがわ", "小川"),
    ("たつがわ", "立川"),
    ("まちがわ", "間違わ"),
    ("ねがわ", "願わ"),
    ("にじがわ", "二次側"),
    ("がわ", "川"),
    ("えどがわ", "江戸川"),
    ("よどがわ", "淀川"),
    ("うちがわ", "内側"),
    ("そとがわ", "外側"),
    ("みぎがわ", "右側"),
    ("あおがわ", "青川"),
    ("ありまがわ", "有馬川"),
    ("いちのせがわ", "一ノ瀬川"),
    ("いちばんがわ", "一番川"),
    ("いろがわ", "色川"),
    ("おとがわ", "音川"),
    ("おとこがわ", "男川"),
    ("おんせんがわ", "温泉川"),
    ("かみがわ", "神川"),
    ("じょうげがわ", "上下川"),
    ("すがたがわ", "姿川"),
    ("たちばがわ", "立場川"),
    ("なかのがわ", "中の川"),
    ("なかまがわ", "仲間川"),
    ("ながのがわ", "長野川"),
    ("なつがわ", "夏川"),
    ("にゅうがわ", "入川"),
    ("はながわ", "花川"),
    ("ひがわ", "日川"),
    ("まがわ", "真川"),
    ("めがわ", "目川"),
];

// Through the engine, 9 of 16 fail before #306; 7 already lead on main and are preservation controls.
const ISSUE_306_APPENDIX_B: &[(&str, &str)] = &[
    ("こちらがわ", "こちら側"),
    ("ゆーざーがわ", "ユーザー側"),
    ("さーばーがわのせってい", "サーバー側の設定"),
    ("くらいあんとがわでしょり", "クライアント側で処理"),
    ("ていきょうがわ", "提供側"),
    ("ろうどうしゃがわ", "労働者側"),
    ("しようしゃがわ", "使用者側"),
    ("はっちゅうしゃがわ", "発注者側"),
    ("じゅちゅうがわ", "受注側"),
    ("りようしゃがわ", "利用者側"),
    ("うんようがわ", "運用側"),
    ("かんりしゃがわ", "管理者側"),
    ("ほすとがわ", "ホスト側"),
    ("げすとがわ", "ゲスト側"),
    ("ふろんとえんどがわ", "フロントエンド側"),
    ("ばっくえんどがわ", "バックエンド側"),
];

const ISSUE_306_PHRASE_CONTROLS: &[(&str, &str)] = &[
    ("なかがわさんにれんらく", "中川さんに連絡"),
    ("しながわえきでまつ", "品川駅で待つ"),
    ("えどがわくやくしょ", "江戸川区役所"),
    ("かがわけんのうどん", "香川県のうどん"),
    ("たにがわだけ", "谷川岳"),
];

fn issue_306_candidate_costs(candidates: &[sakura_core::ConversionCandidate]) -> String {
    candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "{index}: {:?} cost={} evidence={:?}",
                candidate.text(),
                candidate.cost,
                candidate.evidence_class()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn issue_306_check_top(
    conversion: &sakura_engine::dictionary::ConversionService,
    reading: &str,
    expected: &str,
    options: ConversionOptions,
    failures: &mut Vec<String>,
) {
    conversion
        .with_candidates(reading, options, |candidates| {
            if candidates.first().map(|candidate| candidate.text()) != Some(expected) {
                failures.push(format!(
                    "{reading}: expected {expected}; options={options:?}\n{}",
                    issue_306_candidate_costs(candidates)
                ));
            }
        })
        .unwrap_or_else(|error| panic!("{reading}: {error}"));
}

fn issue_306_check_matrix(cases: &[(&str, &str)]) {
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for it_bias_per_mille in [0, 100, 1_000] {
        for max_candidates in [18, ConversionOptions::default().max_candidates] {
            let options = ConversionOptions {
                it_bias_per_mille,
                max_it_boost: 800,
                max_candidates,
                ..ConversionOptions::default()
            };
            for &(reading, expected) in cases {
                issue_306_check_top(&conversion, reading, expected, options, &mut failures);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_306_productive_gawa_phrases_survive_it_bias_and_candidate_limits() {
    let mut cases = Vec::new();
    for (reading, surface) in [
        ("さーばー", "サーバー"),
        ("くらいあんと", "クライアント"),
        ("ゆーざー", "ユーザー"),
        ("りようしゃ", "利用者"),
        ("うんよう", "運用"),
        ("かんりしゃ", "管理者"),
        ("ほすと", "ホスト"),
    ] {
        for particle in ["", "の", "を", "に", "で"] {
            cases.push((
                format!("{reading}がわ{particle}"),
                format!("{surface}側{particle}"),
            ));
        }
    }
    cases.push((
        "さーばーがわのせってい".to_owned(),
        "サーバー側の設定".to_owned(),
    ));
    cases.push((
        "くらいあんとがわでしょり".to_owned(),
        "クライアント側で処理".to_owned(),
    ));
    assert_eq!(cases.len(), 37);
    let borrowed: Vec<_> = cases
        .iter()
        .map(|(reading, surface)| (reading.as_str(), surface.as_str()))
        .collect();
    issue_306_check_matrix(&borrowed);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_306_appendix_b_productive_changes() {
    assert_eq!(ISSUE_306_APPENDIX_B.len(), 16);
    issue_306_check_matrix(ISSUE_306_APPENDIX_B);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_306_r1_whole_readings_keep_measured_leaders() {
    assert_eq!(ISSUE_306_R1_CONTROLS.len(), 36);
    issue_306_check_matrix(ISSUE_306_R1_CONTROLS);
    // At IT bias 1000 main already ranks 値川 first: pre-existing, outside #306.
    let conversion = open_conversion();
    let mut failures = Vec::new();
    for it_bias_per_mille in [0, 100] {
        for max_candidates in [18, ConversionOptions::default().max_candidates] {
            issue_306_check_top(
                &conversion,
                "ちがわ",
                "違わ",
                ConversionOptions {
                    it_bias_per_mille,
                    max_candidates,
                    ..ConversionOptions::default()
                },
                &mut failures,
            );
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_306_names_inside_phrases_keep_measured_leaders() {
    issue_306_check_matrix(ISSUE_306_PHRASE_CONTROLS);
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_306_zumi_and_standalone_candidates_are_preserved() {
    issue_306_check_matrix(&[
        ("かくにんずみ", "確認済み"),
        ("たいおうずみ", "対応済み"),
        ("しょりずみ", "処理済み"),
        ("こうにゅうずみ", "購入済み"),
        ("ずみ", "済み"),
        ("がわ", "川"),
    ]);
    let conversion = open_conversion();
    for (reading, surfaces) in [
        ("ずみ", &["済み", "済", "ズミ"][..]),
        ("がわ", &["川", "側"][..]),
    ] {
        conversion
            .with_candidates(reading, ConversionOptions::default(), |candidates| {
                for surface in surfaces {
                    assert!(
                        candidates
                            .iter()
                            .any(|candidate| candidate.text() == *surface),
                        "{reading}: missing {surface}\n{}",
                        issue_306_candidate_costs(candidates)
                    );
                }
            })
            .expect("standalone candidates");
    }
}

/// Issue #337: readings whose plain-kana spelling Mozc priced below the
/// ordinary kanji writing, so conversion led with the unconverted reading.
const ISSUE_337_KANJI_LEADERS: &[(&str, &str)] = &[
    ("よろしくおねがいします", "よろしくお願いします"),
    (
        "いじょうでよろしくおねがいします",
        "以上でよろしくお願いします",
    ),
    ("たしかにそうですね", "確かにそうですね"),
    ("おまかせします", "お任せします"),
    ("おまかせでおねがいします", "お任せでお願いします"),
    (
        "あけましておめでとうございます",
        "明けましておめでとうございます",
    ),
    ("そろそろいかないと", "そろそろ行かないと"),
    ("いかなきゃいけない", "行かなきゃいけない"),
    ("おそれいりますが", "恐れ入りますが"),
    (
        "おいそがしいところおそれいりますが",
        "お忙しいところ恐れ入りますが",
    ),
];

/// Readings from `ISSUE_337_KANJI_LEADERS` whose kana spelling is measured to
/// stay among the candidates behind the kanji leader.
const ISSUE_337_KANA_STAYS: &[&str] = &[
    "よろしくおねがいします",
    "たしかにそうですね",
    "おまかせします",
    "あけましておめでとうございます",
    "そろそろいかないと",
    "おそれいりますが",
];

/// Issue #337: the kana spellings that are the ordinary writing keep leading.
const ISSUE_337_KANA_CONTROLS: &[&str] = &[
    "わかりました",
    "なるほどわかりました",
    "あっちのほうがいいんじゃないですか",
    "まだわからないけどやってみる",
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_337_kana_priced_phrases_and_conjugations_lead_in_kanji() {
    let mut wrong = Vec::new();
    for &(reading, expected) in ISSUE_337_KANJI_LEADERS {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_337_kana_spelling_stays_a_candidate_behind_the_kanji_leader() {
    let mut missing = Vec::new();
    for &reading in ISSUE_337_KANA_STAYS {
        if !candidates_for(reading).iter().any(|text| text == reading) {
            missing.push(reading);
        }
    }
    assert!(missing.is_empty(), "kana spelling dropped: {missing:?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_337_ordinary_kana_writings_keep_leading() {
    let mut wrong = Vec::new();
    for &reading in ISSUE_337_KANA_CONTROLS {
        let top = top_text(reading);
        if top != reading {
            wrong.push(format!("{reading}: expected the kana writing, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #371: set phrases and collocations the developer history converted
/// wrong with learning and the reranker off (reading, expected top).
const ISSUE_371_LEADERS: &[(&str, &str)] = &[
    ("しつれいのないように", "失礼のないように"),
    ("ごかいのないように", "誤解のないように"),
    ("せいどがたかい", "精度が高い"),
    ("せいどもたかい", "精度も高い"),
    ("せいどのひくい", "精度の低い"),
    ("けいせいがぎゃくてんした", "形勢が逆転した"),
    ("なりきん", "成金"),
    ("まるまる", "丸々"),
];

/// Issue #371: the words the new edges compete with keep their own contexts.
const ISSUE_371_CONTROLS: &[(&str, &str)] = &[
    ("このないようについて", "この内容について"),
    (
        "めーるのないようにあやまりがあります",
        "メールの内容に誤りがあります",
    ),
    ("せいど", "制度"),
    ("せいどをかえる", "制度を変える"),
    ("けいせいする", "形成する"),
    ("まるまるさん", "〇〇さん"),
];

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_371_set_phrases_and_collocations_lead() {
    let mut wrong = Vec::new();
    for &(reading, expected) in ISSUE_371_LEADERS {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_371_competing_words_keep_their_own_contexts() {
    let mut wrong = Vec::new();
    for &(reading, expected) in ISSUE_371_CONTROLS {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_334_function_words_stay_separate_from_the_next_word() {
    // Authored corpus rows a1-123, a1-096, a2-044, a2-104, a4-025, a4-026. In
    // 2.0.16 the tops were これ出会ってる, 説明語りませんでした,
    // いただけます用お願い..., 今の話をしてる and ここでずっと舞ってる.
    for (reading, expected) in [
        ("これであってる", "これで合ってる"),
        ("せつめいがたりませんでした", "説明が足りませんでした"),
        (
            "ごしじをいただけますようおねがいします",
            "ご指示をいただけますようお願いします",
        ),
        (
            "ごしゅっせきいただけますようおねがいもうしあげます",
            "ご出席いただけますようお願い申し上げます",
        ),
        ("いまのはなしをしってる", "今の話を知ってる"),
        ("ここでずっとまってる", "ここでずっと待ってる"),
    ] {
        assert_eq!(top_text(reading), expected, "{reading}");
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_334_ainai_to_is_not_read_as_na_ito() {
    // 意図 (いと) used to carry the IT flag; its bonus (1,200) beat ない + と by
    // 801 although the dictionary-only path of the latter is 399 cheaper. The
    // English term `intent` keeps its own IT row.
    for (reading, expected) in [
        ("これぐらいないと", "これぐらいないと"),
        ("それぐらいないと", "それぐらいないと"),
    ] {
        assert_eq!(top_text(reading), expected, "{reading}");
    }
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_334_contracted_te_forms_stay_predictable_from_a_short_prefix() {
    // Their word cost rises above the 6,000 prediction limit, but prediction
    // keeps the former cost and flag: しっ -> 知ってる and 知っている,
    // おもっ -> 思ってる are in the first nine, as in 2.0.16.
    for (prefix, reading, surface) in [
        ("しっ", "しってる", "知ってる"),
        ("おもっ", "おもってる", "思ってる"),
        ("しっ", "しっている", "知っている"),
    ] {
        let predictions = predictions_for(prefix);
        assert!(
            predictions
                .iter()
                .any(|(r, s)| r == reading && s == surface),
            "{prefix}: {reading} -> {surface} missing from {predictions:?}"
        );
    }
}

fn issue_334_dictionary_at(
    variable: &str,
) -> std::sync::Arc<sakura_engine::dictionary::ConversionService> {
    let value = std::env::var(variable).unwrap_or_else(|_| panic!("set {variable}"));
    let path = Path::new(&value)
        .canonicalize()
        .unwrap_or_else(|error| panic!("{value}: {error}"));
    sakura_engine::dictionary::open(&path).expect("open dictionary")
}

fn issue_334_matteru_top_with(learning: Arc<LearningService>) -> String {
    let mut dispatcher =
        Dispatcher::new_with_services(open_conversion(), learning).expect("dispatcher");
    let session = create_normal_session(&mut dispatcher, "issue-334-learning.exe");
    type_romaji(&mut dispatcher, session, "matteru");
    send_key(&mut dispatcher, session, space_key())
        .preedit_text()
        .to_owned()
}

#[test]
#[ignore = "needs two built dictionaries: SAKURA_BASE_SYSTEM_DIC (before) and SAKURA_SYSTEM_DIC (after)"]
fn issue_334_learning_made_on_the_old_te_form_right_id_still_applies() {
    // The right id of the generated te forms changes (825 -> 1097) while the
    // learning index keys an exact record by (left context, right id, reading,
    // surface) and also writes a general record (learning.rs, LearningKey).
    // This test learns 舞ってる on the OLD right id, read from the dictionary
    // built before the change, and converts with the NEW dictionary.
    //
    // Precondition: without learning, 舞ってる must not lead on the dictionary
    // under test, otherwise the test shows nothing about learning. That holds on
    // the changed dictionary (top 待ってる) and fails on the one built before
    // the change, where 舞ってる already leads; so run it with
    // SAKURA_BASE_SYSTEM_DIC set to the old dictionary and SAKURA_SYSTEM_DIC to
    // the new one. A learned record on right id 1, 825 or 1097 all make 舞ってる
    // lead on the changed dictionary: a right-id-independent record carries it.
    let old = issue_334_dictionary_at("SAKURA_BASE_SYSTEM_DIC");
    let old_right = old
        .with_candidates("まってる", ConversionOptions::default(), |candidates| {
            candidates
                .iter()
                .find(|candidate| candidate.text() == "舞ってる")
                .and_then(|candidate| candidate.segments().last())
                .map(|segment| segment.right_id)
        })
        .expect("base conversion")
        .expect("base dictionary has 舞ってる");
    let unlearned = issue_334_matteru_top_with(Arc::new(LearningService::memory()));
    assert_ne!(
        unlearned, "舞ってる",
        "precondition: 舞ってる must not lead without learning on this dictionary"
    );
    let learning = Arc::new(LearningService::memory());
    for _ in 0..10 {
        learning.learn("まってる", "舞ってる", 0, old_right);
    }
    let selected = issue_334_matteru_top_with(learning);
    assert_eq!(
        selected, "舞ってる",
        "old right id {old_right}: the learned spelling must still lead"
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_372_short_readings_do_not_end_on_a_ta_connection_stem() {
    // Authored corpus rows a4-254..a4-257. Before Issue #372 the tops were
    // に書い, に巻い, に空い and におい: the reading ended on a 連用タ接続
    // stem (or a kana split) that Mozc never lets finish a sentence.
    let mut wrong = Vec::new();
    for (reading, expected) in [
        ("にかい", "二階"),
        ("にまい", "二枚"),
        ("にあい", "似合い"),
        ("におい", "匂い"),
        // Generated full forms share the stem's class but carry no flag.
        ("かいた", "書いた"),
        ("いった", "言った"),
        ("てがみをかいた", "手紙を書いた"),
        // The stem alone still leads when nothing else owns the reading.
        ("いっ", "言っ"),
    ] {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_372_a_segment_before_more_preedit_keeps_its_stem() {
    // A segment the user shrank to あるい inside あるいて is followed by て,
    // so it is open-ended and 歩い stays its first candidate. A reading that
    // closes the input prefers a word that can finish it: にかい is 二階, and
    // に書い only before て.
    let conversion = open_conversion();
    let top = |reading: &str, open_end: bool| {
        conversion
            .with_candidates(
                reading,
                ConversionOptions {
                    open_end,
                    ..ConversionOptions::default()
                },
                |candidates| candidates[0].text().to_owned(),
            )
            .expect("the reading converts")
    };
    assert_eq!(top("あるい", true), "歩い");
    assert_eq!(top("にかい", true), "に書い");
    assert_eq!(top("にかい", false), "二階");
}

/// Issue #495: a word that owns the whole reading, against the splice that led
/// in 2.0.49. The rules and the rejected variants are in
/// `docs/decisions/issue-372-initial-word.md`.
const ISSUE_495_LEADERS: &[(&str, &str)] = &[
    // A particle, an auxiliary or the ordinal 第 does not start these.
    ("にしゅうかん", "二週間"),
    ("はちょう", "波長"),
    ("ただいがく", "他大学"),
    ("だいもんだい", "大問題"),
    // がわ is 川 only inside a word spelled with it.
    ("かいしゃがわ", "会社側"),
    ("かいはつがわ", "開発側"),
    // The lexicon knows no number with these readings.
    ("きゅうしゅうは", "吸収は"),
    ("じっしゅう", "実習"),
    ("れいねん", "例年"),
    // One whole word keeps the support of 確認 + 画面.
    ("かくにんがめん", "確認画面"),
    ("がめんきょうゆう", "画面共有"),
    // No katakana echo of a native word.
    ("はいし", "廃止"),
    ("かいしゃが", "会社が"),
    // Priced rows, one or two per reason.
    ("ごけんち", "誤検知"),
    ("ごどうさ", "誤動作"),
    ("しきべつし", "識別子"),
    ("しんこくさ", "深刻さ"),
    ("いちじょうほう", "位置情報"),
    ("さいぶんか", "細分化"),
    ("せんたくか", "選択可"),
    ("ついかきのう", "追加機能"),
    ("ごごきゅう", "午後休"),
    ("まんかい", "満開"),
    ("てんぽよくすすめる", "テンポよく進める"),
    ("わんりょく", "腕力"),
    ("らんし", "卵子"),
    ("こうしんひんど", "更新頻度"),
];

/// Issue #495: the readings next to those keep their own spelling.
const ISSUE_495_CONTROLS: &[(&str, &str)] = &[
    ("をかくにん", "を確認"),
    ("がひつよう", "が必要"),
    ("だいいっかい", "第一回"),
    ("だいなんかい", "第何回"),
    ("いしかわ", "石川"),
    ("さんじかん", "三時間"),
    ("ろくにん", "六人"),
    ("おおきなじしん", "大きな地震"),
    ("しきべつします", "識別します"),
    ("かくちょうしない", "拡張しない"),
    ("さぎした", "詐欺した"),
    ("せんたくかのう", "選択可能"),
    ("すうまんかい", "数万回"),
    ("きのうはありがとう", "昨日はありがとう"),
    ("ごはんていをおねがいします", "ご判定をお願いします"),
    ("てんぽ", "店舗"),
    ("わん", "ワン"),
    ("ろう", "ロウ"),
    ("らん", "ラン"),
    ("ひんと", "ヒント"),
];

/// Issue #495: composed numbers, dates and everyday phrases that 2.0.49 led with
/// a phrase nobody writes (3年感, 室を上げる, 側をわたる, 期限が着れて).
const ISSUE_495_PHRASES: &[(&str, &str)] = &[
    ("さんじゅうにん", "三十人"),
    ("ごじゅっぷん", "五十分"),
    ("はっぴゃくえん", "八百円"),
    ("ごひゃっけんのもうしこみ", "五百件の申し込み"),
    ("にじゅうよじかん", "24時間"),
    ("じゅうくじにおわる", "19時に終わる"),
    ("じゅうよにんがさんかした", "十四人が参加した"),
    ("しちがつなのかにでかける", "7月7日に出かける"),
    ("ごがついつかはやすみ", "5月5日は休み"),
    ("にじかんでおわる", "二時間で終わる"),
    ("くじかんねむる", "九時間眠る"),
    ("10ふんかんかく", "10分間隔"),
    ("がらすをわるな", "ガラスを割るな"),
    ("ごじかんでおわる", "五時間で終わる"),
    ("さんねんかん", "3年間"),
    ("さんねんかんつかった", "3年間使った"),
    ("よっかかんのりょこう", "4日間の旅行"),
    ("じゅうがついこうによてい", "10月以降に予定"),
    ("みっかかんかくで", "3日間隔で"),
    ("にねんはん", "2年半"),
    ("じゅうにちかん", "10日間"),
    ("さんじゅうにちいこう", "30日以降"),
    ("いちねんせい", "1年生"),
    ("3ねんせいより", "3年生より"),
    ("3ねんせいなので", "3年生なので"),
    ("さんねんせいばかり", "3年生ばかり"),
    ("2024ねんせいかもしれない", "2024年製かもしれない"),
    ("ごじからかいぎ", "五時から会議"),
    ("さんじにしゅうごう", "三時に集合"),
    ("ごぜんにじ", "午前二時"),
    ("ごごにじはん", "午後二時半"),
    ("ごごろくじから", "午後六時から"),
    ("ごごじゅうじまで", "午後十時まで"),
    ("ごごじゅういちじ", "午後十一時"),
    ("よるじゅうじ", "夜十時"),
    ("ごじいこう", "五時以降"),
    ("ごぜんにじにじゅっぷん", "午前二時二十分"),
    ("はちじさんじゅっぷんから", "八時三十分から"),
    ("じゅういちじよんじゅっぷん", "十一時四十分"),
    ("さんじゅっぷんまつ", "三十分待つ"),
    ("にじかんべんきょうした", "二時間勉強した"),
    ("ごふんかんかく", "五分間隔"),
    ("じゅうびょういない", "十秒以内"),
    ("さんびょうかん", "三秒間"),
    ("しすてむにいじょうがはっせい", "システムに異常が発生"),
    ("こうせいなひょうか", "公正な評価"),
    ("たいしょうなずけい", "対称な図形"),
    (
        "せっしょんがきれてしまいました",
        "セッションが切れてしまいました",
    ),
    ("そうにちがいありません", "そうに違いありません"),
    ("かわをわたる", "川を渡る"),
    ("しつをあげる", "質を上げる"),
    ("しつとりょう", "質と量"),
    ("はがいたい", "歯が痛い"),
    ("ちがでる", "血が出る"),
    ("けがぬける", "毛が抜ける"),
    ("うまくいきました", "うまくいきました"),
    ("ねんのためかくにんします", "念のため確認します"),
    ("せんぽうにれんらくする", "先方に連絡する"),
    ("このひょうをみてください", "この表を見てください"),
    ("しないかんこう", "市内観光"),
    ("ほごしゃかい", "保護者会"),
    ("そうはいってもむずかしい", "そうは言っても難しい"),
    ("みちのはしをあるく", "道の端を歩く"),
    ("おみやげをかいすぎた", "お土産を買いすぎた"),
    ("くすりがきく", "薬が効く"),
    ("さんぜんにん", "三千人"),
    ("さんよう", "山陽"),
    ("よねん", "四年"),
    ("にゅうりょくらん", "入力欄"),
    ("うちのねこ", "うちの猫"),
];

/// Issue #495: phrases next to those. Each keeps the noun, the time or the
/// particle that the new rules must not touch.
const ISSUE_495_PHRASE_CONTROLS: &[(&str, &str)] = &[
    ("2024ねんせいなので", "2024年製なので"),
    ("にせんにじゅうねんせいらしい", "2020年製らしい"),
    ("2024ねんせいだいに", "2024年盛大に"),
    ("くじにあたる", "くじに当たる"),
    ("にじがかかる", "虹がかかる"),
    ("さんじにそなえる", "惨事に備える"),
    ("ごごにじかんがある", "午後に時間がある"),
    ("ごごにじしゅうする", "午後に自習する"),
    ("そうじにじゅっぷんかかる", "掃除に十分かかる"),
    ("ごごにじにんした", "午後に辞任した"),
    ("だいひょうはちじから", "代表は知事から"),
    ("じこによるさんじ", "事故による惨事"),
    ("じゅうびょうのかんじゃ", "重病の患者"),
    ("ごじにきづく", "誤字に気づく"),
    ("ごじ", "誤字"),
    ("こうせいなので", "構成なので"),
    ("たいしょうなので", "対象なので"),
    ("かだいなし", "課題なし"),
    ("はながきれいです", "花がきれいです"),
    ("いとがきれる", "糸が切れる"),
    ("しつをかりる", "室を借りる"),
    ("しつをつかう", "室を使う"),
    ("しつがくらい", "室が暗い"),
    ("じゅうにちゃく", "十二着"),
    ("せんにちかん", "千日間"),
    ("はちがつなのかをかくにんする", "8月なのかを確認する"),
    ("じかんかんかくがくるう", "時間感覚が狂う"),
    ("かれにじかんがない", "彼に時間がない"),
    ("しちがつなのかな", "7月なのかな"),
    ("そうにわけてせっけいする", "層に分けて設計する"),
    ("しつがいき", "室外機"),
    ("しつないであそぶ", "室内で遊ぶ"),
    ("ひょうがふる", "雹が降る"),
    ("ひょうをいれる", "票を入れる"),
    ("にねんのためのじゅんび", "2年のための準備"),
    ("ちがうみちをいく", "違う道を行く"),
    ("けががなおる", "怪我が治る"),
    ("ごけんいじょうがはっせい", "五件以上が発生"),
    ("いじょうです", "以上です"),
    ("よねんがない", "余念がない"),
    ("いちじゅういっさい", "一汁一菜"),
    ("じゅうだい", "重大"),
    ("ひゃくえん", "百円"),
    ("いっさい", "一切"),
    ("せんだい", "仙台"),
    ("どようび", "土曜日"),
    ("ある", "ある"),
    ("なし", "なし"),
    ("らん", "ラン"),
    ("うえのこうえん", "上野公園"),
    ("ひょうか", "評価"),
    ("ひょうしゃ", "評者"),
    ("にじゅうまる", "二重丸"),
    ("そしきか", "組織化"),
];

fn issue_495_wrong_tops(expected: &[(&str, &str)]) -> Vec<String> {
    expected
        .iter()
        .map(|&(reading, expected)| (reading, expected, top_text(reading)))
        .filter(|(_, expected, top)| top != expected)
        .map(|(reading, expected, top)| format!("{reading}: expected {expected}, got {top}"))
        .collect()
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_495_compounds_survive_first_space_and_enter() {
    assert_initial_conversion_and_commit(&[
        // A bare counter or suffix cannot by itself establish the
        // compound. An explicit complement can change the analysis.
        ("でもぺーじ", "でもページ"),
        ("でもよう", "で模様"),
        ("でもように", "デモ用に"),
        ("せいりてきに", "生理的に"),
        ("じっこうてきな", "実効的な"),
        ("こうじょうてきに", "恒常的に"),
        ("しんしてき", "紳士的"),
        ("ほかんてき", "補完的"),
        ("とくいてきな", "特異的な"),
        ("でもさいと", "デモサイト"),
        ("でももーど", "デモモード"),
        ("でもかんきょうで", "デモ環境で"),
        ("でもあぷりの", "デモアプリの"),
        ("でもばん", "デモ版"),
        ("でもようのしりょう", "デモ用の資料"),
        ("きょうてき", "強敵"),
        ("かがくてき", "科学的"),
        ("けっかをみせてきた", "結果を見せてきた"),
        ("でも", "でも"),
        ("でもきになる", "でも気になる"),
        ("でもばんぐみ", "でも番組"),
        ("でもようすをみる", "でも様子を見る"),
        ("でもどうがんばっても", "でもどう頑張っても"),
        ("ここでもえいぞう", "ここでも映像"),
    ]);

    let service = open_conversion();
    assert_learned_alternative(&service, "でもぺーじ", "デモページ");
    assert_learned_alternative(&service, "でもよう", "デモ用");
    assert_learned_alternative(&service, "でもさいと", "でもサイト");
    assert_learned_alternative(&service, "せいりてきに", "整理的に");

    service.replace_user_dictionary(
        sakura_core::UserDictionary::parse_tsv(concat!(
            "reading\tsurface\tpos\tcomment\n",
            "でもさいと\t展示サイト\tnoun\tfixture\n",
        ))
        .unwrap(),
    );
    let (mut dispatcher, session, shown) =
        start_kana_conversion(&service, Arc::new(LearningService::memory()), "でもさいと");
    assert_eq!(shown.preedit_text(), "展示サイト");
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some("展示サイト")
    );
}

fn assert_learned_alternative(
    service: &Arc<sakura_engine::dictionary::ConversionService>,
    reading: &str,
    alternative: &str,
) {
    let right = service
        .with_candidates(reading, ConversionOptions::default(), |rows| {
            rows.iter()
                .take(9)
                .find(|row| row.text() == alternative)
                .and_then(|row| row.segments().last())
                .map(|s| s.right_id)
        })
        .unwrap()
        .expect("alternative on the first page");
    let learning = Arc::new(LearningService::memory());
    for _ in 0..10 {
        learning.learn(reading, alternative, 0, right);
    }
    let (mut dispatcher, session, shown) = start_kana_conversion(service, learning, reading);
    assert_eq!(shown.preedit_text(), alternative);
    assert_eq!(
        send_key(&mut dispatcher, session, enter_key()).commit_text(),
        Some(alternative)
    );
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_495_a_word_that_owns_the_reading_leads_the_splice() {
    let wrong = issue_495_wrong_tops(ISSUE_495_LEADERS);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_495_neighbouring_readings_keep_their_spelling() {
    let wrong = issue_495_wrong_tops(ISSUE_495_CONTROLS);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_495_numbers_and_everyday_phrases_lead() {
    let wrong = issue_495_wrong_tops(ISSUE_495_PHRASES);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_495_phrases_next_to_the_rules_stay() {
    let wrong = issue_495_wrong_tops(ISSUE_495_PHRASE_CONTROLS);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #454: five reported readings led with a wrong context-free top-1
/// (将暉 over 正気, the 第+全 splice over 大全, 貧弱層 over 貧弱そう, a
/// と+カタカナ splice over トランスクリプト, and 維持+れるように over the
/// missing potential form). The overlay admits or re-prices each owning
/// edge and the IT coherence pass no longer rewards a lone trailing IT
/// suffix; these readings must now lead with the expected spelling, and
/// the reported-as-correct controls must keep theirs.
#[test]
#[ignore = "needs the built system dictionary in artifacts/release"]
fn issue_454_reported_readings_lead_with_the_expected_spelling() {
    let mut wrong = Vec::new();
    for (reading, expected) in [
        ("しょうき", "正気"),
        ("だいぜん", "大全"),
        ("てすとだいぜん", "テスト大全"),
        ("ひんじゃくそう", "貧弱そう"),
        ("とらんすくりぷと", "トランスクリプト"),
        ("とらんすくりぷとかくにんして", "トランスクリプト確認して"),
        ("いじれるように", "いじれるように"),
        ("みぎくりっくでいじれるように", "右クリックでいじれるように"),
        // The same word's other reading lost to a splice for the same reason.
        ("たいぜん", "大全"),
        // The potential paradigm leads kana like いじれない / いじれます do;
        // 弄れる stays a lower candidate (checked below).
        ("いじれる", "いじれる"),
        ("じゆうにいじれる", "自由にいじれる"),
        ("せっていをいじれる", "設定をいじれる"),
        // The そう inflections of 貧弱 and 脆弱 lead そう, not the IT 層 edge.
        ("ひんじゃくそうに", "貧弱そうに"),
        ("ひんじゃくそうな", "貧弱そうな"),
        ("ひんじゃくそうだ", "貧弱そうだ"),
        ("ぜいじゃくそう", "脆弱そう"),
        ("ぜいじゃくそうに", "脆弱そうに"),
        // Real 層 compounds keep their top-1, including compounds where a
        // non-IT suffix (者) sits between the technical head and 層.
        ("ねっとわーくそう", "ネットワーク層"),
        ("ゆーざーそう", "ユーザー層"),
        ("じゃくねんそう", "若年層"),
        ("ふゆうそう", "富裕層"),
        ("ちゅうかんそう", "中間層"),
        ("かいはつしゃそう", "開発者層"),
        ("かいはつしゃそうにうける", "開発者層に受ける"),
        ("りようしゃそうをひろげる", "利用者層を広げる"),
        ("たんとうしゃそう", "担当者層"),
        ("しょゆうしゃそう", "所有者層"),
        ("どくしんしゃそう", "独身者層"),
        // An IT word elsewhere in the sentence must not rescue 層.
        ("さーばーがひんじゃくそう", "サーバーが貧弱そう"),
        ("あぷりのせっけいがぜいじゃくそう", "アプリの設計が脆弱そう"),
        // Reported-correct controls must keep their top-1.
        ("しょうきですか", "正気ですか"),
        ("ひんじゃくそうなんじゃない", "貧弱そうなんじゃない"),
        ("じこ", "自己"),
        ("だいぜんじ", "大善寺"),
    ] {
        let top = top_text(reading);
        if top != expected {
            wrong.push(format!("{reading}: expected {expected}, got {top}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // 弄れる remains on the いじれる page below the kana spelling.
    let candidates = candidates_for("いじれる");
    let kana = candidates.iter().position(|text| text == "いじれる");
    let kanji = candidates.iter().position(|text| text == "弄れる");
    assert!(
        matches!((kana, kanji), (Some(kana), Some(kanji)) if kana < kanji),
        "いじれる: kana must lead 弄れる: {candidates:?}"
    );
}
