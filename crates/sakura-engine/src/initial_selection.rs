//! Choose the initial position within an existing candidate page.
//!
//! Live dispatch and offline replay share preference precedence, kana guards
//! and retype exclusions. Neither the candidate order nor session navigation
//! is owned here.

use sakura_core::{CandidateEvidence, ConversionCandidate};
use sakura_proto::{FixedStr, CANDIDATE_PAGE_SIZE, MAX_PREEDIT_BYTES};

use crate::correction::{CorrectionTrail, RetypeRejections};
use crate::learning::{LearningPreference, LearningService};
use crate::session::text_hash;

#[path = "space_homophone.rs"]
mod space_homophone;

pub(crate) struct InitialPreference {
    pub(crate) learned: LearningPreference,
    pub(crate) dictionary_choice: Option<usize>,
}

pub(crate) fn preferred_candidate_index(
    candidates: &[ConversionCandidate],
    reading: &str,
    requested: i16,
    cached: Option<(u64, u16)>,
    preference: InitialPreference,
    direct_limit: usize,
    rejected: Option<RetypeRejections<'_>>,
) -> usize {
    if candidates.is_empty() {
        return 0;
    }
    if requested == 0 {
        let learned = preference.learned;
        let direct_limit = direct_limit.min(candidates.len());
        let direct = &candidates[..direct_limit];
        // Apply the same initial-selection rule to both learned preferences
        // and the session cache. Explicit navigation and retypes take priority.
        let initial = |index: usize| {
            if index != 0
                && rejected.is_none()
                && direct[index].evidence_class() != CandidateEvidence::ExactUser
                && (!direct[index].was_cross_commit_rescored()
                    || direct[0].was_cross_commit_rescored())
                && direct.first().is_some_and(|first| {
                    protect_final_particle(
                        reading,
                        first.text(),
                        first.segments().last().map(|s| s.right_id),
                        direct[index].text(),
                        direct[index].segments().last().map(|s| s.right_id),
                    )
                })
            {
                0
            } else {
                index
            }
        };
        if let Some(index) = learned
            .exact
            .filter(|index| *index < direct.len())
            .filter(|index| candidate_preference_matches_context(direct, *index))
            .filter(|index| *index == 0 || direct[*index].text() != reading)
            .filter(|index| !rejected.is_some_and(|r| r.contains(direct[*index].text())))
        {
            return initial(index);
        }
        if let Some((surface_hash, surface_len)) = cached {
            if let Some(index) = direct.iter().enumerate().position(|(index, candidate)| {
                u16::try_from(candidate.text().len()).ok() == Some(surface_len)
                    && text_hash(candidate.text()) == surface_hash
                    && candidate.text() != reading
                    && candidate_preference_matches_context(direct, index)
                    && !rejected.is_some_and(|r| r.contains(candidate.text()))
            }) {
                return initial(index);
            }
        }
        if let Some(index) = learned
            .general
            .filter(|index| *index < direct.len())
            .filter(|index| candidate_preference_matches_context(direct, *index))
            .filter(|index| direct[*index].text() != reading)
            .filter(|index| !rejected.is_some_and(|r| r.contains(direct[*index].text())))
        {
            return initial(index);
        }
        if let Some(index) = preference.dictionary_choice {
            return index;
        }
        // #448: keep function words in kana. A fused segment may have
        // inherited its final particle's right ID from a longer phrase.
        if let Some(index) = direct.iter().position(|candidate| {
            candidate.text() != reading && !rejected.is_some_and(|r| r.contains(candidate.text()))
        }) {
            let first = &direct[0];
            if first.text() == reading
                && !rejected.is_some_and(|r| r.contains(reading))
                && (first.segments().iter().all(|segment| {
                    segment.right_id != 0 && segment.right_id < FUNCTION_WORD_RIGHT_ID_MAX
                }) || keep_lexical_kana(first, &direct[index]))
            {
                return 0;
            }
            return index;
        }
    }
    requested.rem_euclid(candidates.len() as i16) as usize
}

// #498. The pinned Mozc right classes distinguish a final particle
// from an ordinary noun. Do not generalize this to arbitrary homophones.
pub(crate) fn protect_final_particle(
    reading: &str,
    first: &str,
    first_right: Option<u16>,
    preferred: &str,
    preferred_right: Option<u16>,
) -> bool {
    let ending = match (first_right, preferred_right) {
        (Some(423), Some(1851)) => 'ね',
        (Some(430), Some(1851)) => 'よ',
        _ => return false,
    };
    reading.ends_with(ending)
        && first.strip_suffix(ending).is_some_and(|stem| {
            !stem.is_empty()
                && preferred.strip_prefix(stem).is_some_and(|tail| {
                    matches!(tail.chars().next(), Some('一'..='鿿')) && tail.len() == 3
                })
        })
}

/// Connection classes below this bound hold the system dictionary's
/// particles, auxiliaries, and conjunction endings. Verified on the 2.0.32
/// image: ばかり 310, だけ 296, から 330, ながら 355, ので 359, のに 360, and
/// the split edges of になって (372/348) all land under it, while verb and
/// noun kana spellings (してる 1097, カタカナ noun rows at 1851+) stay above.
/// Class 0 belongs to BOS / unset edges and must not count as function word.
const FUNCTION_WORD_RIGHT_ID_MAX: u16 = 500;

// Compare two analyses of a single bunsetsu, preserving the ending and
// number of dictionary edges. Costs are on the pinned system-dictionary
// scale. Same-class variants need a closer match to change a kana default.
fn has_fused_kanji_spelling(first: &ConversionCandidate, other: &ConversionCandidate) -> bool {
    const MAX_COST_GAP: i64 = 1_500;
    const SAME_HEAD_COST_GAP: i64 = 500;
    const ADVERBIAL_NOUN_GAP: i64 = 800;
    let ([kana], [alt]) = (first.segments(), other.segments()) else {
        return false;
    };
    let gap = other.cost.saturating_sub(first.cost);
    if kana.word_count < 2
        || kana.word_count != alt.word_count
        || kana.right_id != alt.right_id
        || !(0..=2_500).contains(&gap)
        // Protect pronouns and interjections even when the last edge
        // has hidden the head's right ID (そこへね, おはようございます).
        || matches!(kana.left_id, 1899..=1908 | 2591..)
        // A dependent verb followed by polite auxiliaries is a grammatical
        // expression. Its independent lexical sense need not be written.
        || ((857..=1840).contains(&kana.left_id)
            && (857..=1840).contains(&alt.left_id)
            && (169..=196).contains(&kana.right_id))
        || !first.path_evidence().is_system_only()
        || !other.path_evidence().is_system_only()
        || !first
            .text()
            .chars()
            .all(|ch| matches!(ch, 'ぁ'..='ゖ' | 'ー'))
    {
        return false;
    }
    let is_kanji = |ch: char| matches!(ch, '一'..='鿿' | '々');
    let Some(start) = other.text().find(is_kanji) else {
        return false;
    };
    let (prefix, tail) = other.text().split_at(start);
    let Some(end) = tail.find(|ch| !is_kanji(ch)) else {
        return false;
    };
    let Some(replaced) = first
        .text()
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(&tail[end..]))
    else {
        return false;
    };
    let kana_count = replaced.chars().count();
    let kanji_count = tail[..end].chars().count();
    if kana_count < kanji_count {
        return false;
    }
    // A verb followed by an auxiliary and a phrase-ending particle has
    // two matching attachments. Allow a wider gap only for the same
    // stem width, with no other words before or after those attachments.
    if kana.word_count == 3
        && matches!(kana.right_id, 326..=327 | 405..=432)
        && matches!(kana.left_id, 577..=856)
        && matches!(alt.left_id, 577..=856)
        && kana.left_id != alt.left_id
        && prefix.is_empty()
        && kana_count == kanji_count
    {
        return true;
    }
    if gap > 2_000 {
        return false;
    }
    // A single kanji can replace one kana in an inflected verb or
    // adjective. Do not require a two-character contraction when the
    // dictionary also agrees on the grammatical role of the stem.
    if kana.word_count == 2 && !matches!(kana.right_id, 405..=433) {
        let same_noun = kana.left_id == alt.left_id
            && matches!(kana.left_id, 1841..=1898 | 1931..=1935)
            && kana_count > kanji_count;
        let adverbial_noun = matches!(kana.left_id, 2130..=2155)
            && matches!(alt.left_id, 2158..=2189)
            && kana_count > kanji_count
            && gap <= ADVERBIAL_NOUN_GAP;
        // The non-independent noun series has separate kana and kanji
        // IDs. Require the same following case particle, never a final
        // particle or a different segmentation.
        let dependent_noun = matches!(kana.left_id, 2057..=2094)
            && matches!(alt.left_id, 2102..=2129)
            && matches!(kana.right_id, 368..=398)
            && prefix.is_empty()
            && kana_count > kanji_count
            && gap <= SAME_HEAD_COST_GAP;
        let verb = matches!(kana.left_id, 577..=856)
            && matches!(alt.left_id, 577..=856)
            && (kana_count >= kanji_count + 2
                || (kana.left_id != alt.left_id && gap <= MAX_COST_GAP)
                || (kana.left_id == alt.left_id
                    && (matches!(kana.right_id, 325 | 329..=343 | 391)
                        || ((288..=324).contains(&kana.right_id) && gap <= SAME_HEAD_COST_GAP))
                    && kanji_count == 1
                    && kana_count == 1));
        let adjective = matches!(kana.left_id, 2425..=2590)
            && matches!(alt.left_id, 2425..=2590)
            && kana.left_id != alt.left_id
            && matches!(kana.right_id, 277..=325 | 329..=343);
        if dependent_noun
            || ((same_noun || adverbial_noun) && gap <= MAX_COST_GAP)
            || (prefix.is_empty() && (verb || adjective))
        {
            return true;
        }
    }
    if gap > MAX_COST_GAP || (kana.word_count == 2 && kana_count < kanji_count + 2) {
        return false;
    }
    // With a common kana prefix the embedded word must consume at least
    // two kana. Otherwise require a content-word analysis at both heads.
    if !prefix.is_empty() {
        kana_count >= 2
    } else {
        kana.left_id >= FUNCTION_WORD_RIGHT_ID_MAX
            && alt.left_id >= FUNCTION_WORD_RIGHT_ID_MAX
            && (kana.left_id != alt.left_id || gap < SAME_HEAD_COST_GAP)
    }
}

// #505, #508. Only compare the actual skip target, after learning, cache
// and retype exclusions. Class IDs refer to the pinned Mozc id.def.
fn keep_lexical_kana(first: &ConversionCandidate, other: &ConversionCandidate) -> bool {
    const I_ADJECTIVE: u16 = 2425;
    const INTERJECTION: u16 = 2591;
    const PARTICLE_NI: u16 = 372;
    const NARU_TE: u16 = 781;
    const W_VERB_TE: u16 = 825;
    const DETERMINER: u16 = 2659;
    const SONNA: u16 = 2665;
    const KOTO: u16 = 2066;
    const HAZU: u16 = 2082;
    const WAKE: u16 = 2093;
    if other.evidence_class() == CandidateEvidence::ExactUser {
        return false;
    }
    match first.segments() {
        // #488. The cheapest よ after a particle can be the kana stem
        // (2395), not the final particle (430). Skipping the reading then
        // replaces only that stem with 良. Keep unrelated changes eligible.
        [.., particle, last]
            if (268..=432).contains(&particle.right_id)
                && last.right_id == 2395
                && first.text().get(usize::from(last.text_start)..) == Some("よ")
                && other.text().strip_suffix('良') == first.text().strip_suffix('よ') =>
        {
            true
        }
        [s] if first.system_entry_index().is_some() && s.right_id == I_ADJECTIVE => {
            // しぶとい vs し + 太い. Keep skipping to a whole word like 凄い.
            other.segments().len() > 1 || other.segments().iter().any(|s| s.word_count > 1)
        }
        [s] if first.system_entry_index().is_some() && s.right_id == INTERJECTION => {
            // A greeting with just a change of script, not a kanji spelling.
            let mut katakana = FixedStr::<MAX_PREEDIT_BYTES>::new();
            other.system_entry_index().is_some()
                && matches!(other.segments(), [alt] if alt.right_id == INTERJECTION)
                && sakura_core::editing::write_katakana(first.text(), &mut katakana).is_ok()
                && katakana.as_str() == other.text()
        }
        [ni, verb, ..] if ni.right_id == PARTICLE_NI && verb.left_id == NARU_TE => {
            // Do not absorb the leading case particle into 担って.
            other
                .segments()
                .first()
                .is_some_and(|alt| alt.left_id == W_VERB_TE && alt.reading_end > ni.reading_end)
        }
        segments => {
            // A determiner followed by a dependent noun (そんな + はず,
            // そういう + わけ). Preserve an unrelated conversion elsewhere.
            let common_bytes = first
                .text()
                .bytes()
                .zip(other.text().bytes())
                .take_while(|(a, b)| a == b)
                .count();
            segments.windows(2).any(|pair| {
                matches!(pair[0].right_id, DETERMINER | SONNA)
                    && matches!(pair[1].left_id, KOTO | HAZU | WAKE)
                    && (usize::from(pair[0].text_start)..usize::from(pair[1].text_end))
                        .contains(&common_bytes)
                    && first
                        .text()
                        .get(usize::from(pair[1].text_end)..)
                        .is_some_and(|tail| other.text().ends_with(tail))
            })
        }
    }
}

pub(crate) fn has_authoritative_candidate_preference(
    candidates: &[ConversionCandidate],
    reading: &str,
    requested: i16,
    cached: Option<(u64, u16)>,
    learned: LearningPreference,
    direct_limit: usize,
    rejected: Option<RetypeRejections<'_>>,
) -> bool {
    if requested != 0 {
        return true;
    }
    let direct_limit = direct_limit.min(candidates.len());
    let direct = &candidates[..direct_limit];
    if learned.exact.is_some_and(|index| {
        index < direct.len()
            && candidate_preference_matches_context(direct, index)
            && (index == 0 || direct[index].text() != reading)
            && !rejected.is_some_and(|r| r.contains(direct[index].text()))
    }) || learned.general.is_some_and(|index| {
        index < direct.len()
            && candidate_preference_matches_context(direct, index)
            && direct[index].text() != reading
            && !rejected.is_some_and(|r| r.contains(direct[index].text()))
    }) {
        return true;
    }
    cached.is_some_and(|(surface_hash, surface_len)| {
        direct.iter().enumerate().any(|(index, candidate)| {
            u16::try_from(candidate.text().len()).ok() == Some(surface_len)
                && text_hash(candidate.text()) == surface_hash
                && candidate.text() != reading
                && candidate_preference_matches_context(direct, index)
                && !rejected.is_some_and(|r| r.contains(candidate.text()))
        })
    })
}

fn ordinary_page(direct: &[ConversionCandidate]) -> bool {
    !direct
        .iter()
        .take(CANDIDATE_PAGE_SIZE)
        .any(|row| row.path_evidence().user_edges != 0 || row.was_cross_commit_rescored())
}

pub(crate) fn contextual_suffix(
    dictionary: &sakura_core::Dictionary<'_>,
    trail: &CorrectionTrail,
    reading: &str,
    direct: &[ConversionCandidate],
    left_context: u16,
    preferred: usize,
) -> Option<usize> {
    if !ordinary_page(direct) {
        return None;
    }
    let page = &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)];
    if left_context != 0 {
        let (prior, text) = trail.adjacent_commit(left_context)?;
        return space_homophone::adjacent_selection(
            dictionary,
            (prior, text),
            left_context,
            reading,
            page,
            preferred,
        );
    }
    let index = if let Some(unit) = trail.repeated_unit() {
        space_homophone::counter(page, unit)
    } else if trail.edited_number() {
        space_homophone::numeric_suffix(page)
    } else if let Some(start) = trail.edited_compound_start(reading, |r, t| {
        space_homophone::matches_stem(dictionary, r, t)
    }) {
        space_homophone::compound_prefix(dictionary, reading, page, start)
    } else if let Some(end) = trail.edited_ending(reading) {
        space_homophone::replacement(dictionary, reading, page, end)
    } else if preferred == 0 && trail.follows_literal_stem() {
        space_homophone::stem_suffix(dictionary, reading, page)
    } else {
        None
    };
    index.filter(|&i| i != preferred)
}

/// A separately confirmed kana ending can obscure a spelling correction.
/// For this extension require the erased word and a distinct kanji spelling
/// on the normal page. A repair, a name suggestion or a kana fallback alone
/// does not establish an alternative homophone.
pub(crate) fn initial_rejections<'a>(
    trail: &'a CorrectionTrail,
    reading: &str,
    direct: &[ConversionCandidate],
    first_space: bool,
) -> Option<RetypeRejections<'a>> {
    let rejected = trail.retype_rejections(reading).or_else(|| {
        if !first_space {
            return None;
        }
        let reject = trail.retype_before_kana(reading)?;
        let page = &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)];
        if !ordinary_page(page) || !page.iter().any(|row| reject.contains(row.text())) {
            return None;
        }
        let other = page
            .iter()
            .find(|row| row.text() != reading && !reject.contains(row.text()))?;
        (other.system_entry_index().is_some()
            && other
                .text()
                .chars()
                .all(|c| matches!(c, '一'..='鿿' | '々')))
        .then_some(reject)
    });
    usable_retype_rejections(direct, reading, direct.len(), rejected)
}

/// R1 is inactive if it cannot leave a non-identity direct candidate.
pub(crate) fn usable_retype_rejections<'a>(
    candidates: &[ConversionCandidate],
    reading: &str,
    direct_limit: usize,
    rejected: Option<RetypeRejections<'a>>,
) -> Option<RetypeRejections<'a>> {
    rejected.filter(|r| {
        candidates[..direct_limit.min(candidates.len())]
            .iter()
            .any(|candidate| candidate.text() != reading && !r.contains(candidate.text()))
    })
}

pub(crate) fn protect_retype_selection(
    candidates: &[ConversionCandidate],
    selected: usize,
    preferred: usize,
    rejected: Option<RetypeRejections<'_>>,
) -> usize {
    if rejected.is_some_and(|r| r.contains(candidates[selected].text())) {
        preferred
    } else {
        selected
    }
}

/// A preference learned or cached without the retained lexical tail must not
/// jump from outside a successfully reanalysed cross-commit continuation into
/// the selected position. This is intentionally evidence-based rather than a
/// surface exception: when no direct candidate received bridge evidence, all
/// ordinary preference behavior remains unchanged.
fn candidate_preference_matches_context(
    direct: &[ConversionCandidate],
    candidate_index: usize,
) -> bool {
    !direct
        .iter()
        .any(ConversionCandidate::was_cross_commit_rescored)
        || direct
            .get(candidate_index)
            .is_some_and(ConversionCandidate::was_cross_commit_rescored)
}

pub(crate) fn candidate_learning_key(candidate: &ConversionCandidate) -> (&str, u16) {
    (
        candidate.text(),
        candidate
            .segments()
            .last()
            .map_or(0, |segment| segment.right_id),
    )
}

#[derive(Clone, Copy)]
pub(crate) struct FirstSpace<'a> {
    pub(crate) dictionary: &'a sakura_core::Dictionary<'a>,
    pub(crate) recent_it: bool,
}

/// Production and history replay must apply the same first-Space bounds.
pub(crate) fn initial_preference(
    service: Option<&LearningService>,
    reading: &str,
    left_context: u16,
    direct: &[ConversionCandidate],
    rejected: Option<RetypeRejections<'_>>,
    first_space: Option<FirstSpace<'_>>,
    cached: Option<(u64, u16)>,
) -> InitialPreference {
    let ordinary = first_space.is_some() && ordinary_page(direct);
    let eligible = ordinary && rejected.is_none();
    let fused = eligible
        && matches!(direct, [first, next, ..] if first.text() == reading
            && matches!(first.segments(), [s] if (1..FUNCTION_WORD_RIGHT_ID_MAX).contains(&s.right_id))
            && has_fused_kanji_spelling(first, next));
    let second = eligible
        && first_space.is_some_and(|context| {
            space_homophone::attested_second(context.dictionary, reading, direct, left_context)
        });
    let form = first_space
        .filter(|_| eligible && !fused && !second && cached.is_none())
        .and_then(|context| {
            space_homophone::word_form(
                context.dictionary,
                reading,
                &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)],
                left_context,
            )
        });
    let promote_kana = fused || ((second || form.is_some()) && direct[0].text() == reading);
    let learned = if let Some(service) = service {
        let keys = direct
            .iter()
            .map(|candidate| retype_learning_key(candidate, reading, rejected));
        // The cache normally ignores the unchanged reading. After a user
        // switches back to kana, still compare that exact confirmation with
        // older kanji choices. An unconverted Enter alone has no right ID.
        let cached_kana = promote_kana
            && cached.is_some_and(|(hash, len)| {
                usize::from(len) == reading.len() && hash == text_hash(reading)
            });
        if eligible && (cached.is_none() || cached_kana) {
            service.first_space_preference(reading, left_context, keys, promote_kana)
        } else {
            service.preference(reading, left_context, keys)
        }
    } else {
        LearningPreference {
            exact: None,
            general: None,
        }
    };
    let dictionary_choice = first_space.and_then(|context| {
        let dictionary = context.dictionary;
        if !ordinary || (cached.is_some() && rejected.is_none()) {
            return None;
        }
        if fused {
            return (!keep_lexical_kana(&direct[0], &direct[1])).then_some(1);
        }
        if learned.exact.is_some() || learned.general.is_some() {
            return None;
        }
        if second {
            return Some(1);
        }
        if let Some(reject) = rejected {
            let page = &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)];
            if page.first().is_some_and(|row| reject.contains(row.text())) {
                if let Some(i) = space_homophone::name_variant(page)
                    .filter(|&i| !reject.contains(page[i].text()))
                {
                    return Some(i);
                }
            }
        }
        space_homophone::selection(dictionary, reading, direct, left_context)
            .or(form)
            .or_else(|| {
                if left_context != 0 || rejected.is_some() {
                    return None;
                }
                space_homophone::isolated_noun(dictionary, reading, direct, context.recent_it)
            })
            .filter(|&i| !rejected.is_some_and(|r| r.contains(direct[i].text())))
    });
    InitialPreference {
        learned,
        dictionary_choice,
    }
}

/// Preserve candidate indexes and learning's index gates while excluding R1 surfaces.
fn retype_learning_key<'a>(
    candidate: &'a ConversionCandidate,
    reading: &'a str,
    rejected: Option<RetypeRejections<'_>>,
) -> (&'a str, u16) {
    if rejected.is_some_and(|r| r.contains(candidate.text())) {
        (reading, 0)
    } else {
        candidate_learning_key(candidate)
    }
}
