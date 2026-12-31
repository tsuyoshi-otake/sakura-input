//! Evidence independent of both Viterbi costs and the generic noun frames.
//! Only consult complete kanji runs in the public glossary's definitions.
//! The table contains no readings and cannot introduce a spelling.
use super::{kanji_class, ordinary, ConversionCandidate, Dictionary, EntryFlags};

static USAGE: &[(&str, u16, u16)] = include!("../../../data/space-usage.rs");

fn counts(text: &str) -> (u16, u16) {
    match USAGE.binary_search_by_key(&text, |row| row.0) {
        Ok(i) => (USAGE[i].1, USAGE[i].2),
        Err(_) => (0, 0),
    }
}

/// Only protect a default in technical prose when the glossary actually
/// favors it. A recent IT commit says nothing about an unrelated pair.
pub(super) fn favors_incumbent(first: &str, challenger: &str) -> bool {
    counts(first).0 > counts(challenger).0
}

/// An explicit Space on a *complete* short suffix can lose to the
/// connection cost of a particle or to an alias used for compound names.
/// Demand independent evidence of attachment as well as character rank.
pub(super) fn suffix(
    dictionary: &Dictionary<'_>,
    reading: &str,
    first: &ConversionCandidate,
    second: &ConversionCandidate,
) -> bool {
    let [word] = first.segments() else {
        return false;
    };
    if first.system_entry_index().is_none()
        || second.text().len() != '字'.len_utf8()
        || kanji_class(second, false) != Some(1949)
    {
        return false;
    }
    let gap = second.cost.saturating_sub(first.cost);
    let (documents, attached) = counts(second.text());
    let ranks = if word.flags.contains(EntryFlags::BOUNDARY_ALIAS)
        && ordinary(EntryFlags::from_bits(
            word.flags.bits() & !EntryFlags::BOUNDARY_ALIAS.bits(),
        ))
        && first.text().len() == '字'.len_utf8()
        && (0..=2_500).contains(&gap)
        && counts(first.text()).0 == 0
    {
        3
    } else if ordinary(word.flags)
        && (268..=433).contains(&word.left_id)
        && first.text() == reading
        && reading.len() == 2 * 'あ'.len_utf8()
        && (0..=3_000).contains(&gap)
    {
        1
    } else {
        return false;
    };
    documents >= 32
        && attached > documents / 2
        && dictionary
            .single_kanji(reading)
            .take(ranks)
            .any(|ch| second.text().starts_with(ch))
}

/// At a fresh start a dependent noun lacks a host. In a near tie,
/// require a rival consistently attested as a general suffix.
pub(super) fn dependent_noun(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
) -> Option<usize> {
    let second = &page[1];
    if !(0..=100).contains(&second.cost.saturating_sub(page[0].cost))
        || second.text().len() != '字'.len_utf8()
        || kanji_class(second, false) != Some(1949)
    {
        return None;
    }
    let (records, attached) = counts(second.text());
    (records >= 8
        && records == attached
        && dictionary
            .single_kanji(reading)
            .take(16)
            .any(|ch| second.text().starts_with(ch)))
    .then_some(1)
}

/// When multiple independent definitions support the incumbent, do not
/// overturn it on generic frame votes alone. For equally inflected nouns
/// the intrinsic entry cost can disagree with the adjusted path cost.
pub(super) fn model_agrees(
    dictionary: &Dictionary<'_>,
    first: &ConversionCandidate,
    other: &ConversionCandidate,
    has_context: bool,
) -> bool {
    let gap = other.cost.saturating_sub(first.cost);
    if !(0..=1_250).contains(&gap) || counts(first.text()).0 > 0 {
        return false;
    }
    let cost = |row: &ConversionCandidate| {
        let i = row.system_entry_index()?;
        dictionary
            .entry_at(i as usize)
            .ok()
            .map(|entry| entry.word_cost)
    };
    (!has_context && gap <= super::SINGLE_GAP)
        || matches!((cost(first), cost(other)), (Some(a), Some(b)) if b < a)
}

/// The dictionary description belongs to this exact entry. A definition
/// containing the surface by itself cannot establish its pronunciation.
/// Restrict this signal to like-for-like verbal nouns, keeping counts,
/// names, alternate readings and changes of grammatical role out.
pub(super) fn verbal_noun(
    dictionary: &Dictionary<'_>,
    page: &[ConversionCandidate],
) -> Option<usize> {
    let first = &page[0];
    let word = &first.segments()[0];
    if word.flags.contains(EntryFlags::IT)
        || counts(first.text()).0 != 0
        || dictionary
            .detail_at(first.system_entry_index()? as usize)
            .ok()?
            .is_some()
    {
        return None;
    }
    let mut choice = None;
    for (index, row) in page.iter().enumerate().skip(1) {
        if row.text().len() != first.text().len()
            || !(0..=1_250).contains(&row.cost.saturating_sub(first.cost))
            || kanji_class(row, false) != Some(1841)
            || row.segments()[0].right_id != word.right_id
            || row.segments()[0].flags.contains(EntryFlags::IT)
            || counts(row.text()).0 < 3
            || dictionary
                .detail_at(row.system_entry_index()? as usize)
                .ok()?
                .is_none()
        {
            continue;
        }
        if choice.replace(index).is_some() {
            return None;
        }
    }
    choice
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_vote_per_glossary_record_and_spelling() {
        assert!(!USAGE.is_empty());
        assert!(USAGE.windows(2).all(|rows| rows[0].0 < rows[1].0));
        for &(text, total, attached) in USAGE {
            assert!(total >= 2 && attached <= total);
            assert_eq!(counts(text), (total, attached));
        }
        assert_eq!(counts(""), (0, 0));
    }
}
