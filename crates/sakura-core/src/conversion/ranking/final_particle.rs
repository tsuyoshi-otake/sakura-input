//! How a sentence-final `ね` / `よ` attaches to the case particle before it
//! (#488).
//!
//! The connection costs come from written text, where `をね` is rare, so a
//! one-kana content word such as `寝` after `を` is far cheaper than the
//! particle the user typed. Only the connection into the last word of the
//! reading is capped, and only after the four case particles below: after
//! `が`, `の`, `で` and `と` a sentence does end in a content word
//! (`現在の値`). The measurement and the rejected wider rules are in
//! `docs/decisions/issue-488-final-particle.md`.
//!
//! The class ids are Mozc's `id.def` at the revision pinned in
//! `data/SOURCES.lock`; the `を ね` rows of `corpus/accuracy` fail if a
//! dictionary update moves them.

/// 格助詞 `に`, `へ`, `より`, `を`.
const CASE_PARTICLE_RIGHT_IDS: [u16; 4] = [372, 375, 378, 379];
/// 終助詞 `ね`, `よ`.
const FINAL_PARTICLE_LEFT_IDS: [u16; 2] = [423, 430];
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
        && FINAL_PARTICLE_LEFT_IDS.contains(&final_left_id)
    {
        connection.min(FINAL_PARTICLE_CONNECTION_CEILING)
    } else {
        connection
    }
}

#[cfg(test)]
mod tests {
    use super::{final_particle_connection, FINAL_PARTICLE_CONNECTION_CEILING};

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
