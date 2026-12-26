//! How a sentence-final `ね` / `よ` attaches to the particle before it (#488).
//!
//! The connection costs come from written text, where `をね` is rare, so a
//! one-kana content word such as `寝` after `を` is far cheaper than the
//! particle the user typed. Two rules correct that, both only on the
//! connection into the last word of the reading:
//!
//! - after the four case particles below, the connection into the final
//!   particle is capped;
//! - after any particle except 連体化 `の`, a one-kana content word read `ね` or
//!   `よ` attaches no more cheaply than the final particle does (`今から夜`,
//!   `先生と音`). Nothing becomes cheaper, so a reading that already ended in
//!   the right word cannot lose it to a new particle path.
//!
//! #537 also handles a demonstrative plus `のね` and a connective ending
//! in `でよ`. Ordinary nouns before `の` stay out (`虫の音`). The
//! measurements and the rejected wider rules are in
//! `docs/decisions/issue-488-final-particle.md`.
//!
//! The class ids are Mozc's `id.def` at the revision pinned in
//! `data/SOURCES.lock`; the `を ね` and `と ね` rows of `corpus/accuracy` fail
//! if a dictionary update moves them.

use std::ops::RangeInclusive;

/// 終助詞 `ね`.
const FINAL_NE: u16 = 423;
/// 終助詞 `よ`.
const FINAL_YO: u16 = 430;
/// 格助詞 `に`, `へ`, `より`, `を`.
const CASE_PARTICLE_RIGHT_IDS: [u16; 4] = [372, 375, 378, 379];
/// Every particle class except 連体化 `の` (433).
const PARTICLE_RIGHT_IDS: RangeInclusive<u16> = 268..=432;
/// Particles, auxiliaries and endings sit below this class, content words at
/// or above it.
const CONTENT_LEFT_ID_MIN: u16 = 500;
/// Largest value that removed at least 90% of the broken endings in the
/// measurement (2000 to 3500 were measured).
const FINAL_PARTICLE_CONNECTION_CEILING: i64 = 3500;

/// `connection` between a word ending in `previous_right_id` and the word
/// that closes the reading, whose first class is `final_left_id`.
pub(in crate::conversion) fn final_particle_connection(
    connection: i64,
    previous_right_id: u16,
    final_left_id: u16,
) -> i64 {
    if CASE_PARTICLE_RIGHT_IDS.contains(&previous_right_id)
        && [FINAL_NE, FINAL_YO].contains(&final_left_id)
    {
        connection.min(FINAL_PARTICLE_CONNECTION_CEILING)
    } else {
        connection
    }
}

/// Inspect the reading once per lattice. The final edge still has to match
/// the preceding class, and only the existing one-kana system word competes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::conversion) enum ClosingParticle {
    Ne,
    Yo,
    DemonstrativeNoNe,
    ConnectiveDeYo,
}

impl ClosingParticle {
    pub(in crate::conversion) fn for_reading(reading: &str) -> Option<Self> {
        match reading.chars().next_back()? {
            'ね' if matches!(
                reading.strip_suffix("のね"),
                Some("これ" | "それ" | "あれ" | "どれ")
            ) =>
            {
                Some(Self::DemonstrativeNoNe)
            }
            'ね' => Some(Self::Ne),
            'よ' if reading.ends_with("でよ") => Some(Self::ConnectiveDeYo),
            'よ' => Some(Self::Yo),
            _ => None,
        }
    }

    pub(in crate::conversion) fn left_id(self) -> u16 {
        match self {
            Self::Ne | Self::DemonstrativeNoNe => FINAL_NE,
            Self::Yo | Self::ConnectiveDeYo => FINAL_YO,
        }
    }

    pub(in crate::conversion) fn competes_with(self, previous: u16, last: u16) -> bool {
        // 433 is 連体化の. 12 and 2593 are the adverb and conjunction
        // classes used by 後で and それで respectively.
        last >= CONTENT_LEFT_ID_MIN
            && (PARTICLE_RIGHT_IDS.contains(&previous)
                || matches!(
                    (self, previous),
                    (Self::DemonstrativeNoNe, 433) | (Self::ConnectiveDeYo, 12 | 2593)
                ))
    }
}

#[cfg(test)]
mod tests {
    use super::{final_particle_connection, ClosingParticle, FINAL_PARTICLE_CONNECTION_CEILING};

    #[test]
    fn only_a_reading_that_ends_in_ne_or_yo_has_a_closing_particle() {
        let closing_particle =
            |s: &str| ClosingParticle::for_reading(s).map(ClosingParticle::left_id);
        assert_eq!(closing_particle("あとね"), Some(423));
        assert_eq!(closing_particle("いまからよ"), Some(430));
        for reading in ["", "ねこ", "よる", "あとネ", "あとな"] {
            assert_eq!(closing_particle(reading), None, "{reading}");
        }
    }

    #[test]
    fn ordinary_endings_exclude_the_genitive_particle() {
        let yields_to_closing_particle =
            |previous, last| ClosingParticle::Ne.competes_with(previous, last);
        // は, から, が, で, と, and both ends of the range.
        for previous in [268, 283, 368, 369, 370, 371, 432] {
            assert!(yields_to_closing_particle(previous, 701), "{previous}");
            assert!(yields_to_closing_particle(previous, 500), "{previous}");
            assert!(!yields_to_closing_particle(previous, 499), "{previous}");
            assert!(!yields_to_closing_particle(previous, 423), "{previous}");
        }
        // BOS, 副詞, an auxiliary, 連体化 `の`, and a noun.
        for previous in [0, 12, 267, 433, 1851] {
            assert!(!yields_to_closing_particle(previous, 701), "{previous}");
        }
    }

    #[test]
    fn only_the_matching_predecessor_extends_the_one_kana_rule() {
        let ending = |text: &str| ClosingParticle::for_reading(text).unwrap();
        for text in ["これのね", "それのね", "あれのね", "どれのね"] {
            assert!(ending(text).competes_with(433, 1895));
            assert!(!ending(text).competes_with(12, 1895));
            assert!(!ending(text).competes_with(433, 423));
        }
        for text in ["むしのね", "おそれのね", "これのよ"] {
            assert!(!ending(text).competes_with(433, 1895));
        }
        for previous in [12, 2593] {
            assert!(ending("あとでよ").competes_with(previous, 1909));
            assert!(!ending("あとでね").competes_with(previous, 1895));
            assert!(!ending("すぐよ").competes_with(previous, 1909));
        }
        assert!(!ending("それでよ").competes_with(1851, 1909));
    }

    #[test]
    fn only_a_case_particle_before_a_final_particle_is_capped() {
        for previous in [372, 375, 378, 379] {
            for last in [423, 430] {
                assert_eq!(
                    final_particle_connection(5199, previous, last),
                    FINAL_PARTICLE_CONNECTION_CEILING,
                    "{previous} -> {last}"
                );
                assert_eq!(final_particle_connection(100, previous, last), 100);
            }
            // の as 終助詞 (424) and a verb stem (701) keep their cost.
            for last in [424, 701] {
                assert_eq!(final_particle_connection(5199, previous, last), 5199);
            }
        }
        // が, で, と, の (格助詞 and 連体化), は, and a noun.
        for previous in [369, 370, 371, 433, 283, 1851] {
            assert_eq!(final_particle_connection(5199, previous, 423), 5199);
        }
    }
}
