//! What may start a reading that is converted without a left context (#372).
//!
//! Mozc prices BOS → particle for text that continues an earlier phrase, so
//! `に` + `習慣` undercut the word `二週間`, `た` + `大学` undercut `他大学` and
//! `は` + `超` undercut `波長`. When a common noun covers the whole reading,
//! alone or before one particle, a path that starts with a particle or an
//! auxiliary pays extra. Four limits keep input that
//! really starts with a particle (`を確認`, `が必要`):
//!
//! - no covering noun, no change. Pricing every such start lost 1.8% of
//!   30,442 particle + word readings, against 0.1% with this condition;
//! - before a particle the noun needs three kana: `は国` must not become `泊に`;
//! - a proper noun is not evidence: `に市場` must not become `西条`;
//! - after a commit the connection already knows its left context.
//!
//! The ordinal prefix `第` has the same kind of price: Mozc connects it to any
//! noun, so `第問題` undercut `大問題`. Only a number, a pronoun such as `何` or
//! a letter follows it here without [`ORDINAL_BEFORE_WORD_COST`].
//!
//! The class ids are Mozc's `id.def` at the revision pinned in
//! `data/SOURCES.lock`. The measurements and the rejected variants are in
//! `docs/decisions/issue-372-initial-word.md`.

use std::ops::RangeInclusive;

use sakura_values::CANDIDATE_PAGE_SIZE;

use super::super::{ConversionCandidate, Converter};
use crate::EntryFlags;

/// 助動詞. Almost nothing starts with one (`た`, `な`), so it pays more.
const AUXILIARY_IDS: RangeInclusive<u16> = 29..=267;
/// Every 助詞.
const PARTICLE_IDS: RangeInclusive<u16> = 268..=433;
/// 名詞 サ変接続 through 動詞非自立的, then 形容動詞語幹. 固有名詞 lies between.
const COMMON_NOUN_IDS: [RangeInclusive<u16>; 2] = [1841..=1919, 1931..=1935];
/// Particles that may follow the noun which covers the reading.
const TRAILING_PARTICLES: [&str; 8] = ["を", "が", "に", "は", "の", "で", "と", "も"];
const MIN_NOUN_CHARS_BEFORE_PARTICLE: usize = 3;
const AUXILIARY_START_COST: i64 = 3_000;
/// At 3000 this repaired few more nouns and lost 60% more of the readings
/// that do start with a particle.
const PARTICLE_START_COST: i64 = 1_500;

/// 接頭詞 名詞接続 `第`.
const ORDINAL_PREFIX_ID: u16 = 2628;
/// Pronouns, numbers, number prefixes and letters.
const ORDINAL_FOLLOWER_IDS: [RangeInclusive<u16>; 3] = [1899..=1908, 2043..=2055, 2639..=2643];
const ORDINAL_BEFORE_WORD_COST: i64 = 2_000;

fn contains(ranges: &[RangeInclusive<u16>], id: u16) -> bool {
    ranges.iter().any(|range| range.contains(&id))
}

/// Whether a system word that reads `word`, ends in `right_id` and leaves
/// `tail` over covers the reading. The last class decides: `他大学` starts with
/// a prefix.
pub(in crate::conversion) fn noun_covers_reading(right_id: u16, word: &str, tail: &str) -> bool {
    contains(&COMMON_NOUN_IDS, right_id)
        && (tail.is_empty()
            || (TRAILING_PARTICLES.contains(&tail)
                && word.chars().count() >= MIN_NOUN_CHARS_BEFORE_PARTICLE))
}

/// Extra cost of starting on `left_id` a reading that such a noun covers.
pub(in crate::conversion) fn function_word_start_cost(left_id: u16) -> i64 {
    if AUXILIARY_IDS.contains(&left_id) {
        AUXILIARY_START_COST
    } else if PARTICLE_IDS.contains(&left_id) {
        PARTICLE_START_COST
    } else {
        0
    }
}

/// Extra cost of a dictionary word in `left_id` after `previous_right_id`.
pub(in crate::conversion) fn ordinal_prefix_cost(previous_right_id: u16, left_id: u16) -> i64 {
    if previous_right_id == ORDINAL_PREFIX_ID && !contains(&ORDINAL_FOLLOWER_IDS, left_id) {
        ORDINAL_BEFORE_WORD_COST
    } else {
        0
    }
}

impl Converter {
    /// #495. Move at most one existing first-page row, after sorting and
    /// pruning. Discounting every matching path displaced alternatives.
    pub(in crate::conversion) fn prefer_initial_compound(&mut self, reading: &str) {
        if self.open_end || self.initial_right_id != 0 {
            return;
        }
        let demo = reading.strip_prefix("でも").and_then(demo_noun);
        let gap = match demo {
            Some(("用", _)) => 2_700, // で + 模様
            Some(_) => 2_400,         // で + も or conjunction でも
            None if reading.contains("てき") => 600,
            None => return,
        };
        let len = self.candidates.len().min(CANDIDATE_PAGE_SIZE);
        let page = &mut self.candidates[..len];
        let Some(first) = page.first() else {
            return;
        };
        if !first.path_evidence().is_system_only()
            || page.iter().any(|c| c.path_evidence().user_edges != 0)
        {
            return;
        }
        let best = first.cost;
        let target = page.iter().position(|candidate| {
            candidate.cost <= best.saturating_add(gap)
                && candidate.path_evidence().is_system_only()
                && match demo {
                    Some((noun, particle)) => {
                        candidate
                            .text()
                            .strip_prefix("デモ")
                            .and_then(|s| s.strip_prefix(noun))
                            .is_some_and(|s| s.starts_with(particle))
                            && !displaces_noun_with_suffix(first, candidate)
                    }
                    None => {
                        lexical_teki(reading, candidate)
                            && !displaces_technical_stem(first, candidate)
                    }
                }
        });
        if let Some(index) = target.filter(|&i| i != 0) {
            page[index].cost = best.saturating_sub(1);
            page[..=index].rotate_right(1);
        }
    }
}

// A bare suffix is weak evidence for a compound. In particular, a counter
// after a non-number must not displace an independent noun. A following
// particle or complement can establish the role of the suffix separately.
fn displaces_noun_with_suffix(first: &ConversionCandidate, other: &ConversionCandidate) -> bool {
    matches!((first.segments(), other.segments()), ([_, noun], [_, suffix])
        if noun.word_count == 1 && contains(&COMMON_NOUN_IDS, noun.left_id)
            && suffix.word_count == 1 && (1949..=2032).contains(&suffix.left_id))
}

// For a bare 的, keep an attested technical stem + suffix over a competing
// stem found only in a conversion entry. な and に supply further evidence.
fn displaces_technical_stem(first: &ConversionCandidate, other: &ConversionCandidate) -> bool {
    matches!((first.segments(), other.segments()), ([stem, suffix], [whole])
        if stem.flags.contains(EntryFlags::IT)
            && suffix.left_id == 2032 && suffix.word_count == 1
            && whole.word_count == 1 && !whole.flags.contains(EntryFlags::PREDICTION))
}

/// A noun registered together with 的 beats an almost equally priced
/// noun + standalone suffix (整理 + 的 vs 生理的). The displayed segment
/// can also absorb な or に. Never count a split stem as a lexical word.
fn lexical_teki(reading: &str, candidate: &ConversionCandidate) -> bool {
    let Some(head) = candidate.segments().first() else {
        return false;
    };
    if !contains(&COMMON_NOUN_IDS, head.left_id) {
        return false;
    }
    let Some(kana) = reading.get(..usize::from(head.reading_end)) else {
        return false;
    };
    let Some(text) = candidate.text().get(..usize::from(head.text_end)) else {
        return false;
    };
    let suffix = match (head.word_count, head.right_id) {
        (1, 2032) => "",
        (2, 163) => "な",
        (2, 327) => "に",
        _ => return false,
    };
    text.strip_suffix(suffix).is_some_and(|s| s.ends_with('的'))
        && kana
            .strip_suffix(suffix)
            .and_then(|s| s.strip_suffix("てき"))
            .is_some_and(|stem| stem.chars().count() >= 3)
}

/// Require a complete compound head. Prefix matching alone would turn
/// でも番組, でも様子 and でもどう頑張っても into demonstration terms.
fn demo_noun(rest: &str) -> Option<(&'static str, &str)> {
    [
        ("さいと", "サイト"),
        ("あぷり", "アプリ"),
        ("もーど", "モード"),
        ("ぺーじ", "ページ"),
        ("でーた", "データ"),
        ("かんきょう", "環境"),
        ("がめん", "画面"),
        ("どうが", "動画"),
        ("えいぞう", "映像"),
        ("ばん", "版"),
        ("よう", "用"),
    ]
    .into_iter()
    .find_map(|(kana, noun)| {
        let tail = rest.strip_prefix(kana)?;
        if noun == "用" && tail.starts_with('の') {
            return Some((noun, "の"));
        }
        (tail.is_empty() || TRAILING_PARTICLES.contains(&tail)).then_some((noun, tail))
    })
}

#[cfg(test)]
mod tests {
    use super::{function_word_start_cost, noun_covers_reading, ordinal_prefix_cost};

    #[test]
    fn only_a_common_noun_alone_or_before_one_particle_covers_a_reading() {
        for right_id in [1841, 1851, 1909, 1919, 1931, 1935] {
            assert!(noun_covers_reading(right_id, "はちょう", ""), "{right_id}");
            assert!(
                noun_covers_reading(right_id, "はちょう", "が"),
                "{right_id}"
            );
        }
        // A particle, a verb, proper nouns, a suffix, a number and a prefix.
        for right_id in [372, 701, 1920, 1923, 1929, 1949, 2046, 2600] {
            assert!(!noun_covers_reading(right_id, "はちょう", ""), "{right_id}");
        }
        for tail in ["では", "がある", "し", "ん"] {
            assert!(!noun_covers_reading(1851, "はちょう", tail), "{tail}");
        }
        assert!(noun_covers_reading(1851, "はく", ""));
        assert!(!noun_covers_reading(1851, "はく", "に"));
    }

    #[test]
    fn only_particles_and_auxiliaries_pay_at_the_start() {
        // 助動詞 た and both ends of its range.
        for left_id in [29, 146, 267] {
            assert_eq!(function_word_start_cost(left_id), 3_000, "{left_id}");
        }
        // 係助詞 は, 格助詞 に, 連体化 の.
        for left_id in [268, 283, 372, 433] {
            assert_eq!(function_word_start_cost(left_id), 1_500, "{left_id}");
        }
        // BOS, 副詞, a verb ending, 接続詞 and nouns.
        for left_id in [0, 12, 28, 434, 701, 1851, 2593] {
            assert_eq!(function_word_start_cost(left_id), 0, "{left_id}");
        }
    }

    #[test]
    fn the_ordinal_prefix_still_takes_numbers_pronouns_and_letters() {
        for left_id in [1841, 1851, 1923, 1931, 1949, 701] {
            assert_eq!(ordinal_prefix_cost(2628, left_id), 2_000, "{left_id}");
            assert_eq!(ordinal_prefix_cost(2616, left_id), 0, "{left_id}");
        }
        for left_id in [1899, 2044, 2046, 2639, 2643] {
            assert_eq!(ordinal_prefix_cost(2628, left_id), 0, "{left_id}");
        }
    }
}
