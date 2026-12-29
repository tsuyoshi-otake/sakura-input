//! The shipped calibration overlay is data rather than code, so the rules that
//! keep it safe live here. Every one of them decides what the IME offers first,
//! and a row that quietly breaks one would reopen Issue #48: typing はち put the
//! bare digit 8 ahead of 鉢, 蜂 and 八.
//!
//! These checks read only the source TSV, so they run in the default test pass;
//! the ranking claims that need the compiled dictionary stay in the ignored
//! `sakura-engine` tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use dictc_core::{merge_entries, parse_entries, SourceEntry};
use sakura_core::dictionary::EntryFlags;

/// Upstream files every Arabic digit under one numeral class.
const NUMERAL_CLASS: u16 = 2044;
/// Upstream's offset between a word's conversion cost and its prediction cost.
const PREDICTION_OFFSET: i32 = 1_200;
/// The conversion cost above which the Mozc importer stops offering a word to
/// prediction at all. Mirrors `parse_mozc_entries`.
const PREDICTION_COST_LIMIT: i32 = 6_000;

fn overlay_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/conversion-priorities.tsv")
}

fn overlay() -> Vec<SourceEntry> {
    let path = overlay_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    parse_entries("conversion-priorities.tsv", &text)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// A digit row re-prices the numeral edge; a calibration row re-prices a word.
fn is_digit_row(entry: &SourceEntry) -> bool {
    entry.surface.len() == 1 && entry.surface.as_bytes()[0].is_ascii_digit()
}

#[test]
fn the_overlay_parses_and_carries_no_duplicate_edge() {
    let entries = overlay();
    assert!(!entries.is_empty(), "the overlay ships no rows");
    // The merge key is (reading, surface, left_id, right_id). A repeat inside
    // the layer is rejected outright, so this is the strict-duplicate check the
    // dictionary build would fail on.
    let merged = merge_entries(Vec::new(), entries.clone()).expect("no duplicate overlay edge");
    assert_eq!(
        merged.len(),
        entries.len(),
        "merging the overlay onto nothing must keep every row"
    );
}

#[test]
fn every_row_keeps_the_prediction_status_its_own_cost_earns() {
    for entry in overlay() {
        let context = format!("{}\t{}", entry.reading, entry.surface);
        assert!(entry.word_cost >= 0, "negative word_cost: {context}");
        // The overlay replaces an edge rather than adding one, so a row that
        // dropped the prediction flag would remove the original edge from
        // prediction entirely instead of re-pricing it. The importer already
        // withholds prediction above `PREDICTION_COST_LIMIT`, so only a row
        // priced above that line can be non-predictive without hiding a loss:
        // Issue #94 re-prices 対案 and 禁則 to 6078 and 6776, still above the
        // line their upstream edges were already on.
        if matches!(
            (
                entry.reading.as_str(),
                entry.surface.as_str(),
                entry.left_id,
                entry.right_id
            ),
            ("ねんはん", "年半", 2011, 2109)
                | ("ねんはんご", "年半後", 2011, 2006)
                | ("ねんせいよう", "年生用", 2011, 1978)
                | ("たいのよ", "たいのよ", 152, 430)
                | ("にしよう", "にしよう", 372, 12)
                | ("えきにつき", "駅に着き", 1949, 727)
                | ("をかえられ", "を変えられ", 379, 485)
                // #537. Keep context-dependent phrases and counter fragments
                // out of completion. 個, 泣きたい and 立ち入り禁止 also retain
                // the non-predictive status of the exact upstream edge.
                | ("きかいがこしょう", "機械が故障", 1883, 1841)
                | ("もんだいのかいとう", "問題の解答", 1850, 1841)
                | ("ねんうまれ", "年生まれ", 2011, 701)
                | ("こ", "個", 2011, 2011)
                | ("だいのくるま", "台の車", 2011, 1851)
                | ("つぼし", "つ星", 2012, 1949)
                | ("くじから", "九時から", 2046, 368)
                | ("じゅうじから", "十時から", 2046, 368)
                | ("じにおきます", "時に起きます", 2015, 701)
                | ("のあとで", "の後で", 433, 370)
                | ("なきたい", "泣きたい", 727, 727)
                | ("からいきます", "から行きます", 368, 735)
                | ("おいていって", "置いていって", 726, 348)
                | ("たちいりきんし", "立ち入り禁止", 1841, 1841)
                | ("こどもに", "子どもに", 1851, 372)
                | ("ふくろは", "袋は", 1851, 283)
                // #537. The kana spelling of ゆうべ retains the upstream
                // conversion-only status. The rest are bound phrases.
                | ("ゆうべ", "ゆうべ", 1851, 1851)
                | ("かいぎは", "会議は", 1841, 283)
                | ("ことのないよう", "ことのないよう", 2066, 2192)
                | ("のみせっていが", "の未設定が", 433, 369)
                | ("きれいだし", "きれいだし", 1931, 339)
                | ("とよくない", "とよくない", 350, 2456)
                | ("のとりあつかい", "の取り扱い", 433, 1841)
                | ("さんがつまで", "三月まで", 1909, 314)
                // #495. A unit after typed digits is not a word of its own,
                // and a cheap time phrase must not precede 来月 or 十.
                | ("がい", "階", 2018, 2018)
                | ("じかんはん", "時間半", 2011, 1949)
                | ("じかんおき", "時間おき", 2011, 1949)
                | ("しゅうかんおき", "週間おき", 2011, 1949)
                | ("びょうまつ", "秒待つ", 2011, 837)
                | ("ふんまつ", "分待つ", 2011, 837)
                | ("じごろ", "時ごろ", 2015, 2000)
                | ("かげつかん", "ヶ月間", 2011, 1949)
                | ("らいげついこう", "来月以降", 1909, 1909)
                | ("げつよういこう", "月曜以降", 1909, 1909)
                | ("じゅうよじごろ", "十四時ごろ", 2044, 2000)
                | ("にじゅうよじごろ", "二十四時ごろ", 2044, 2000)
        ) {
            // These conversion-only identities must never become predictions.
            assert_eq!(entry.flags, EntryFlags::NONE);
            assert_eq!(entry.prediction_cost, i32::MAX);
        } else if entry.flags.contains(EntryFlags::PREDICTION_EXCLUDED) {
            // A phrase cut at its stem (うまくいっ + た) is not a suggestion.
            // Only an unfinished form may opt out this way.
            assert!(entry.flags.contains(EntryFlags::NON_FINAL), "{context}");
            assert!(!entry.flags.contains(EntryFlags::PREDICTION), "{context}");
            assert_eq!(entry.prediction_cost, i32::MAX, "{context}");
        } else if (
            entry.reading.as_str(),
            entry.surface.as_str(),
            entry.left_id,
            entry.right_id,
        ) == ("ね", "値", 1949, 1949)
        {
            // This bound suffix remains non-predictive like its upstream row.
            // Repricing it to stop お願い値 must not introduce a standalone
            // suggestion. Other 値 readings and noun identities are untouched.
            assert_eq!(entry.flags, EntryFlags::NONE);
            assert_eq!(entry.prediction_cost, i32::MAX);
        } else if (
            entry.reading.as_str(),
            entry.surface.as_str(),
            entry.left_id,
            entry.right_id,
        ) == ("だいぜん", "大全", 1851, 1851)
        {
            // だいぜん is a nonstandard typing alias for 大全 (whose standard
            // reading is たいぜん), admitted for conversion only (Issue #454).
            // A typing alias must not become a prediction entry, so the row
            // stays non-predictive below the cost limit.
            assert_eq!(entry.flags, EntryFlags::NONE);
            assert_eq!(entry.prediction_cost, i32::MAX);
        } else if (
            entry.reading.as_str(),
            entry.surface.as_str(),
            entry.left_id,
            entry.right_id,
        ) == ("とらんすくりぷと", "トランスクリプト", 1851, 1851)
        {
            // Upstream's トランスクリプト edges (1851 and 1920) were priced
            // out of prediction; the re-price keeps that status because a
            // non-prediction edge must not become one (Issue #454).
            assert_eq!(entry.flags, EntryFlags::NONE);
            assert_eq!(entry.prediction_cost, i32::MAX);
        } else if (
            entry.reading.as_str(),
            entry.surface.as_str(),
            entry.left_id,
            entry.right_id,
        ) == ("いと", "意図", 1841, 1841)
        {
            // Issue #334 drops the IT flag of the glossary edge but keeps its
            // price, prediction cost included (word cost + 300), so the term
            // stays on the same prediction page.
            assert!(entry.flags.contains(EntryFlags::PREDICTION), "{context}");
            assert_eq!(entry.prediction_cost, entry.word_cost + 300, "{context}");
        } else if entry.word_cost <= PREDICTION_COST_LIMIT {
            assert!(
                entry.flags.contains(EntryFlags::PREDICTION),
                "row is not offered to prediction: {context}"
            );
            assert_eq!(
                entry.prediction_cost,
                entry.word_cost + PREDICTION_OFFSET,
                "row does not keep upstream's prediction offset: {context}"
            );
        } else {
            assert!(
                !entry.flags.contains(EntryFlags::PREDICTION),
                "row is priced out of prediction yet claims it: {context}"
            );
            assert_eq!(
                entry.prediction_cost,
                i32::MAX,
                "a non-predictive row must carry no prediction cost: {context}"
            );
        }
    }
}

#[test]
fn digit_rows_replace_the_numeral_edge_and_say_nothing_to_the_user() {
    let entries = overlay();
    for entry in &entries {
        if !is_digit_row(entry) {
            // Only a digit belongs in the numeral class. A calibration row that
            // landed there would re-price a numeral edge by accident.
            assert_ne!(
                (entry.left_id, entry.right_id),
                (NUMERAL_CLASS, NUMERAL_CLASS),
                "a non-digit row claims the numeral class: {}\t{}",
                entry.reading,
                entry.surface
            );
            continue;
        }
        let context = format!("{}\t{}", entry.reading, entry.surface);
        assert_eq!(
            (entry.left_id, entry.right_id),
            (NUMERAL_CLASS, NUMERAL_CLASS),
            "digit row leaves the numeral class: {context}"
        );
        // The annotation column is shown to the user as a candidate note.
        // This emptiness is deliberate, not an omission.
        assert!(
            entry.annotation.is_empty(),
            "digit row carries a user-visible note: {context}"
        );
    }
}

#[test]
fn every_arabic_digit_is_calibrated_and_no_reading_is_calibrated_twice() {
    let entries = overlay();
    let mut by_reading: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut digits: BTreeSet<&str> = BTreeSet::new();
    for entry in &entries {
        if !is_digit_row(entry) {
            continue;
        }
        digits.insert(entry.surface.as_str());
        by_reading
            .entry(entry.reading.as_str())
            .or_default()
            .push(entry.surface.as_str());
    }
    let expected: BTreeSet<&str> = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]
        .into_iter()
        .collect();
    assert_eq!(
        digits, expected,
        "a digit reading was left at its upstream price"
    );
    // ぜろ and れい both spell 0, but one reading may not offer two digits: the
    // second would compete with the first for the same top-1 slot.
    for (reading, surfaces) in &by_reading {
        assert_eq!(
            surfaces.len(),
            1,
            "reading {reading} calibrates more than one digit: {surfaces:?}"
        );
    }
}

#[test]
fn yesterday_keeps_its_standalone_price() {
    let yesterday: Vec<_> = overlay()
        .into_iter()
        .filter(|entry| entry.reading == "きのう" && entry.surface == "昨日")
        .collect();
    assert_eq!(
        yesterday.len(),
        2,
        "昨日 must keep both the noun-connection and standalone edges"
    );
    for entry in &yesterday {
        assert_eq!(entry.word_cost, 1100, "Issue #62 must not retune 昨日");
        assert!(!entry.flags.contains(EntryFlags::IT));
    }
}

#[test]
fn issue_334_rows_reprice_the_edges_that_absorb_function_words() {
    // (reading, surface, left_id, right_id, word_cost)
    let wanted = [
        ("あってる", "合ってる", 825, 1097, 2900),
        ("よう", "用", 1978, 1978, 603),
        ("よう", "用", 2031, 2031, 603),
        ("いと", "意図", 1841, 1841, 3610),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id, word_cost) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface} {left_id}/{right_id}"));
        assert_eq!(entry.word_cost, word_cost, "{reading} -> {surface}");
    }
    // 意図 owes its glossary price but not the IT bonus that beat これぐらいないと.
    let intent = overlay
        .iter()
        .find(|entry| entry.reading == "いと" && entry.surface == "意図")
        .expect("意図 row");
    assert!(
        !intent.flags.contains(EntryFlags::IT),
        "意図 must not be IT"
    );
}

#[test]
fn function_compounds_outrank_the_yesterday_split() {
    let wanted = [
        ("きのうかいぜん", "機能改善", 1841, 1841),
        ("きのうかいぞう", "機能改造", 1851, 1851),
        ("きのうかいはつ", "機能開発", 1841, 1841),
        ("きのうかくちょう", "機能拡張", 1841, 1841),
        ("きのうきょうか", "機能強化", 1841, 1841),
        ("きのうこんぽーねんと", "機能コンポーネント", 1851, 1851),
        ("きのうさくじょ", "機能削除", 1851, 1851),
        ("きのうさぶん", "機能差分", 1851, 1851),
        ("きのうじっそう", "機能実装", 1851, 1851),
        ("きのうしょうかい", "機能紹介", 1851, 1851),
        ("きのうじょう", "機能上", 1851, 1851),
        ("きのうしよう", "機能仕様", 1851, 1851),
        ("きのうせいげん", "機能制限", 1841, 1841),
        ("きのうせつめい", "機能説明", 1851, 1851),
        ("きのうていし", "機能停止", 1851, 1851),
        ("きのうてすと", "機能テスト", 1851, 1851),
        ("きのうついか", "機能追加", 1841, 1841),
        ("きのうてき", "機能的", 1841, 2032),
        ("きのうへんこう", "機能変更", 1851, 1851),
        ("きのうひょうか", "機能評価", 1851, 1851),
        ("きのうぶんるい", "機能分類", 1851, 1851),
        ("きのうめい", "機能名", 1851, 1851),
        ("きのうめん", "機能面", 1841, 1949),
        ("きのうようけん", "機能要件", 1841, 1851),
        ("きのうようぼう", "機能要望", 1851, 1851),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface}"));
        assert!(
            entry.flags.contains(EntryFlags::IT),
            "{surface} is not marked IT"
        );
        assert!(
            entry.word_cost <= 3600,
            "{surface} is still too expensive to beat a 昨日 split"
        );
    }
}

#[test]
fn business_compounds_outrank_homophone_splits() {
    let wanted = [
        ("いどうとどけ", "異動届", 1851, 1851),
        ("けっさいしゃ", "決裁者", 1841, 1986),
        ("けっさいしょ", "決裁書", 1851, 1851),
        ("けんしゅうかんりょう", "検収完了", 1851, 1851),
        ("けんしゅうしけん", "検収試験", 1851, 1851),
        ("けんしゅうしょ", "検収書", 1851, 1851),
        ("こうつうひせいさん", "交通費精算", 1851, 1851),
        ("しゃないきてい", "社内規程", 1851, 1841),
        ("しゅうぎょうきてい", "就業規程", 1851, 1851),
        ("しょうひょうしょるい", "証憑書類", 1851, 1851),
        ("はいふきんじゅん", "配賦基準", 1851, 1851),
        ("ふくむきてい", "服務規程", 1851, 1851),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface}"));
        assert!(
            entry.word_cost <= 3600,
            "{surface} is still too expensive to beat a homophone split"
        );
    }
}

/// Issue #336: the noun-homophone rows as they ship, in file order. A cost is a
/// measured lattice decision: moving one reopens the sentence it was priced for
/// (see the ranking tests named `issue_336_*`).
const NOUN_HOMOPHONE_ROWS: &str = concat!(
    "# license: LicenseRef-Sakura-InHouse\n",
    "reading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n",
    "あん\t案\t1851\t1851\t4780\t5980\tpredict\t\n",
    "いちじていし\t一時停止\t1841\t1841\t6500\t-\tit\t\n",
    "いんしぜい\t印紙税\t1851\t1851\t8000\t-\t\t\n",
    "かた\t型\t1851\t1851\t3000\t4200\tpredict\t\n",
    "きのうふらぐ\t機能フラグ\t1851\t1851\t3600\t4800\tit,predict\t\n",
    "けんさくきのう\t検索機能\t1841\t1841\t4300\t5500\tit,predict\t\n",
    "さいしゅうばん\t最終版\t1851\t1851\t6200\t-\t\t\n",
    "しょうたい\t招待\t1841\t1841\t4110\t5310\tpredict\t\n",
    "ふどうしょうすうてん\t浮動小数点\t1851\t1851\t11600\t-\tit\t\n",
);

#[test]
fn noun_homophone_rows_keep_their_measured_prices() {
    let expected =
        parse_entries("noun-homophone-rows.tsv", NOUN_HOMOPHONE_ROWS).expect("valid expected rows");
    assert_eq!(expected.len(), 9);
    let overlay = overlay();
    for want in &expected {
        let rows: Vec<_> = overlay
            .iter()
            .filter(|entry| {
                entry.reading == want.reading
                    && entry.surface == want.surface
                    && entry.left_id == want.left_id
                    && entry.right_id == want.right_id
            })
            .collect();
        assert_eq!(
            rows.len(),
            1,
            "{}\t{} must be one row",
            want.reading,
            want.surface
        );
        let row = rows[0];
        assert_eq!(
            (row.word_cost, row.prediction_cost, row.flags),
            (want.word_cost, want.prediction_cost, want.flags),
            "{}\t{} drifted from its measured price",
            want.reading,
            want.surface
        );
    }
}

/// Every reviewed detail source that can describe an edge this layer replaces.
fn reviewed_detail_rows() -> Vec<SourceEntry> {
    let mut rows = Vec::new();
    for name in [
        "curated-phrases.tsv",
        "curated-general-details.tsv",
        "curated-homophone-details.tsv",
        "curated-general-meaning-details.tsv",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        rows.extend(
            parse_entries(name, &text)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display())),
        );
    }
    rows
}

#[test]
fn reviewed_details_describe_the_edge_a_row_here_replaces() {
    // dictc fails the build when a reviewed detail source and the final entry
    // disagree on cost or flags; this reports the disagreement without a build.
    let overlay = overlay();
    let mut agreed = BTreeSet::new();
    for reviewed in reviewed_detail_rows() {
        let replacing = overlay.iter().find(|entry| {
            entry.reading == reviewed.reading
                && entry.surface == reviewed.surface
                && entry.left_id == reviewed.left_id
                && entry.right_id == reviewed.right_id
        });
        if let Some(row) = replacing {
            assert_eq!(
                (row.word_cost, row.prediction_cost, row.flags),
                (reviewed.word_cost, reviewed.prediction_cost, reviewed.flags),
                "reviewed detail and overlay row disagree: {}\t{}",
                row.reading,
                row.surface
            );
            agreed.insert((row.reading.clone(), row.surface.clone()));
        }
    }
    assert!(
        agreed.contains(&("しょうたい".to_owned(), "招待".to_owned())),
        "招待 must be priced in both its overlay row and its reviewed detail"
    );
}

#[test]
fn overlay_rows_say_nothing_to_the_user() {
    for entry in overlay() {
        let context = format!("{}\t{}", entry.reading, entry.surface);
        assert!(
            entry.annotation.is_empty(),
            "overlay row carries a user-visible note: {context}"
        );
    }
}

/// Issue #337: `(reading, kanji, left_id, right_id, kana edge cost)`. Mozc
/// prices the kana spelling of each reading below the kanji one the user
/// means (the kana edges are Mozc's, at the pinned revision, not rows of this
/// overlay). Each kanji row has to sit one homophone margin under that edge.
#[test]
fn kanji_spellings_land_below_the_kana_edge_they_must_lead() {
    const MARGIN: i32 = 60;
    let wanted = [
        (
            "よろしくおねがいします",
            "よろしくお願いします",
            12,
            240,
            5256,
        ),
        ("たしかに", "確かに", 12, 12, 3359),
        ("おまかせ", "お任せ", 1841, 1841, 4932),
        ("あけまして", "明けまして", 2591, 2591, 2832),
        ("いか", "行か", 733, 733, 299),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id, kana_cost) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface}"));
        assert_eq!(
            entry.word_cost,
            kana_cost - MARGIN,
            "{surface} must sit {MARGIN} below the kana edge of {reading}"
        );
        // The kana spelling stays a candidate: the overlay never re-prices it.
        assert!(
            !overlay
                .iter()
                .any(|other| other.reading == reading && other.surface == reading),
            "the kana edge of {reading} must keep Mozc's price"
        );
    }
}

#[test]
fn issue_371_phrase_edges_and_reprices_keep_their_calibrated_prices() {
    const MARGIN: i32 = 60;
    // Whole-phrase edges: left id of the first word, right id of the last.
    // Prices were calibrated as lattice totals (60 below the old leader) on
    // the 2.0.18 dictionary; the ignored engine tests hold the ranking claim.
    let wanted = [
        ("しつれいのないように", "失礼のないように", 1841, 327, 8966),
        ("ごかいのないように", "誤解のないように", 1841, 327, 8252),
        ("せいどがたかい", "精度が高い", 1851, 2425, 7684),
        ("せいどがひくい", "精度が低い", 1851, 2425, 8374),
        ("せいどのたかい", "精度の高い", 1851, 2425, 8080),
        ("せいどのひくい", "精度の低い", 1851, 2425, 8770),
        ("せいどもたかい", "精度も高い", 1851, 2425, 8690),
        ("せいどもひくい", "精度も低い", 1851, 2425, 9380),
        ("けいせいがぎゃくてん", "形勢が逆転", 1851, 1841, 10907),
        // 60 below Mozc's 成り金 (6279), the only spelling under the trim ceiling.
        ("なりきん", "成金", 1851, 1851, 6279 - MARGIN),
        // 60 below the kana adverb edge まるまる (16/16, 4038).
        ("まるまる", "丸々", 16, 16, 4038 - MARGIN),
        ("まるまる", "〇〇", 1851, 1851, 5708),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id, word_cost) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface}"));
        assert_eq!(entry.word_cost, word_cost, "{reading} -> {surface}");
    }
    // Only the listed set phrases: a bare のないように edge would also take
    // メールの内容に誤りが, and the bare readings せいど / けいせい keep 制度 / 形成.
    for reading in ["のないように", "ないように", "せいど", "けいせい"] {
        assert!(
            !overlay.iter().any(|entry| entry.reading == reading),
            "{reading} must not be re-priced by the overlay"
        );
    }
}

/// Issue #454: five reported readings led with a wrong context-free top-1.
/// The overlay admits three missing edges (the kana and kanji potential
/// forms of いじれる, 大全 under だいぜん) and re-prices three losing edges
/// (正気, たいぜん/大全, トランスクリプト). 貧弱そう / 脆弱そう are owned by
/// the engine's IT coherence pass, not this file. Prices are the measured
/// lattice calibrations on the tree-built dictionary; the ignored engine
/// test holds the ranking claim.
#[test]
fn issue_454_rows_keep_their_calibrated_prices() {
    let wanted = [
        ("いじれる", "いじれる", 680, 680, 4100),
        ("いじれる", "弄れる", 680, 680, 5000),
        ("だいぜん", "大全", 1851, 1851, 5796),
        ("しょうき", "正気", 1931, 1931, 4722),
        ("たいぜん", "大全", 1851, 1851, 5666),
        ("とらんすくりぷと", "トランスクリプト", 1851, 1851, 4748),
    ];
    let overlay = overlay();
    for (reading, surface, left_id, right_id, word_cost) in wanted {
        let entry = overlay
            .iter()
            .find(|entry| {
                entry.reading == reading
                    && entry.surface == surface
                    && entry.left_id == left_id
                    && entry.right_id == right_id
            })
            .unwrap_or_else(|| panic!("missing {reading} -> {surface}"));
        assert_eq!(entry.word_cost, word_cost, "{reading} -> {surface}");
    }
    // The kana edge leads and 弄れる stays a lower candidate, matching the
    // potential paradigm where いじれない / いじれます / いじれた lead kana.
    let kana = overlay
        .iter()
        .find(|entry| entry.reading == "いじれる" && entry.surface == "いじれる")
        .expect("kana row");
    let kanji = overlay
        .iter()
        .find(|entry| entry.reading == "いじれる" && entry.surface == "弄れる")
        .expect("kanji row");
    assert!(
        kana.word_cost < kanji.word_cost,
        "the kana potential form must lead its kanji spelling"
    );
    // The shared prefixes and the そう-inflected readings keep their own
    // edges: だい, いじ, ひんじゃくそう and ぜいじゃくそう stay untouched.
    for reading in ["だい", "いじ", "ひんじゃく", "ぜいじゃく"] {
        assert!(
            !overlay.iter().any(|entry| entry.reading == reading),
            "{reading} must not be re-priced by the overlay"
        );
    }
    for reading in ["ひんじゃくそう", "ぜいじゃくそう"] {
        assert!(
            !overlay.iter().any(|entry| entry.reading == reading),
            "{reading} belongs to the engine fix, not a phrase row"
        );
    }
}
