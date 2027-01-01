//! First Space next to an intact, separately confirmed word. Return only
//! a position on the current page. No new candidate, carry or learning.
use super::{kanji_class, ordinary, ConversionCandidate, Dictionary, EntryFlags, FixedStr};

const MAX_HEAD: usize = 6;
const MAX_TAIL: usize = 4;
const MAX_ENTRIES: usize = 256;
const FULL_WORD_GAP: i64 = 2_250;

/// Script agreement across a clause boundary is useful for conversational
/// predicates. Require the same inflection and multiple attached endings.
fn preserve_kana(
    previous: &str,
    left: u16,
    reading: &str,
    first: &ConversionCandidate,
    next: &ConversionCandidate,
) -> bool {
    let ([a], [b]) = (first.segments(), next.segments()) else {
        return false;
    };
    if first.text() != reading
        || a.word_count < 3
        || a.word_count != b.word_count
        || a.right_id != b.right_id
    {
        return false;
    }
    let adjective = (2425..=2590).contains(&a.left_id) && (2425..=2590).contains(&b.left_id);
    let adjectival_noun = (1931..=1935).contains(&a.left_id) && a.left_id == b.left_id;
    // Quotations, contrast and conjunctions can introduce a separate
    // clause. Subject and object particles instead support a lexical head.
    if (adjective || adjectival_noun)
        && matches!(left, 378 | 386..=388 | 2593..=2595)
        && matches!(a.right_id, 160..=196 | 329..=367)
    {
        return true;
    }
    let kana = previous.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'));
    if adjective && kana && (277..=287).contains(&left) && (405..=433).contains(&a.right_id) {
        return true;
    }
    adjective
        && kana
        && matches!(a.right_id, 329..=367 | 405..=433)
        && next.cost.saturating_sub(first.cost) > 1_000
        && (previous.chars().count() == 1 || (405..=433).contains(&a.right_id))
}

pub(in crate::initial_selection) fn selection(
    dictionary: &Dictionary<'_>,
    (prior, text): (&str, &str),
    left: u16,
    reading: &str,
    page: &[ConversionCandidate],
    preferred: usize,
) -> Option<usize> {
    let [first, next, ..] = page else { return None };
    if preferred == 1 && preserve_kana(text, left, reading, first, next) {
        return Some(0);
    }
    // Accept a noun continuation only when the readings and the surfaces
    // on both sides of this exact boundary form a system dictionary word.
    let selected = page.get(preferred)?;
    if !matches!(text.chars().next_back(), Some('一'..='鿿'))
        || reading.is_empty()
        || reading.len() > MAX_TAIL * 'あ'.len_utf8()
        || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
        || !matches!(kanji_class(selected, true), Some(1841..=1919 | 1936..=2025))
    {
        return None;
    }
    let eligible = |row: &ConversionCandidate| {
        (0..=FULL_WORD_GAP).contains(&row.cost.saturating_sub(first.cost))
            && matches!(kanji_class(row, false), Some(1841..=1919 | 1936..=2025))
    };
    if !page
        .iter()
        .enumerate()
        .any(|(i, row)| i != preferred && eligible(row))
    {
        return None;
    }
    let mut budget = MAX_ENTRIES;
    // Prefer the longest matching tail of the prior commit. This also
    // handles a quantity before a counter. Never accept a textual suffix
    // without validating its own reading separately.
    let offset = prior
        .char_indices()
        .rev()
        .nth(MAX_HEAD - 1)
        .map_or(0, |p| p.0);
    for (start, _) in prior[offset..].char_indices() {
        let start = offset + start;
        let head = &prior[start..];
        let mut key = FixedStr::<{ (MAX_HEAD + MAX_TAIL) * 4 }>::new();
        key.push_str(head).ok()?;
        key.push_str(reading).ok()?;
        let mut choice = None;
        let mut supported = false;
        let mut complete = true;
        dictionary
            .common_prefix_search(key.as_str(), |hit| {
                if budget == 0 {
                    complete = false;
                    return false;
                }
                budget -= 1;
                if hit.matched_bytes != key.as_str().len() || !ordinary(hit.entry.flags) {
                    return true;
                }
                let mut joined = FixedStr::<128>::new();
                if dictionary.write_surface(hit.entry, &mut joined).is_err() {
                    complete = false;
                    return false;
                }
                for (i, row) in page.iter().enumerate() {
                    let Some(prefix) = joined.as_str().strip_suffix(row.text()) else {
                        continue;
                    };
                    if prefix.is_empty() || !text.ends_with(prefix) {
                        continue;
                    }
                    let evidence = (i, prefix.len());
                    if i == preferred || !eligible(row) || choice.is_some_and(|old| old != evidence)
                    {
                        complete = false;
                        return false;
                    }
                    choice = Some(evidence);
                    // Only a predictive word spanning both entire commits
                    // can overrule a large cost difference. A second POS
                    // entry for the same surface must not erase its support.
                    supported |= row.cost.saturating_sub(first.cost) <= super::MAX_GAP
                        || (start == 0
                            && text == prefix
                            && hit.entry.flags.contains(EntryFlags::PREDICTION));
                }
                true
            })
            .ok()?;
        if !complete {
            return None;
        }
        if let Some((i, bytes)) = choice {
            let prefix = &text[text.len() - bytes..];
            return (supported
                && ((start == 0 && text == prefix)
                    || super::matches_stem(dictionary, head, prefix)))
            .then_some(i);
        }
    }
    None
}
