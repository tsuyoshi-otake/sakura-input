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
