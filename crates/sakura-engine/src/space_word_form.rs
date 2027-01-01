//! Resolve competing grammatical roles on explicit first Space. Use the
//! actual system paths. A rendered segment may contain several words, so
//! the final particle's ID alone does not classify the whole segment.
use super::{kanji_class, ordinary, ranked_character, ConversionCandidate, Dictionary};
use sakura_core::EntryFlags;

fn kanji(c: char) -> bool {
    matches!(c, '一'..='鿿' | '々')
}

/// A final particle or auxiliary can be part of the *reading* of a whole
/// noun. Distinguish a full dictionary entry from a second segmentation
/// before applying the kana guard to the last edge of the first one.
fn whole_word(
    dictionary: &Dictionary<'_>,
    reading: &str,
    first: &ConversionCandidate,
    second: &ConversionCandidate,
    left: u16,
) -> bool {
    let [a] = first.segments() else { return false };
    if !(1..500).contains(&a.right_id) || !first.path_evidence().is_system_only() {
        return false;
    }
    let Some(class @ (1841..=1898 | 1931..=1935)) = kanji_class(second, false) else {
        return false;
    };
    let gap = second.cost.saturating_sub(first.cost);
    if second.text().len() >= reading.len() || !(0..=2_250).contains(&gap) {
        return false;
    }
    if second.text().len() == '字'.len_utf8() {
        // An independent noun can cover a verb stem plus an auxiliary.
        // A one-character change also needs the best character reading.
        return left == 0
            && a.word_count == 2
            && (577..=856).contains(&a.left_id)
            && (29..=267).contains(&a.right_id)
            && (1851..=1898).contains(&class)
            && dictionary
                .single_kanji(reading)
                .next()
                .is_some_and(|ch| second.text().starts_with(ch));
    }
    match a.left_id {
        // A bare adverb is valid within a sentence. In isolation, limit
        // this comparison to a close noun. A split must end in a particle.
        12..=28 if left == 0 => {
            (a.word_count == 1 && gap <= 1_500)
                || (a.word_count == 2 && (268..=433).contains(&a.right_id))
        }
        // A closing particle can be the final mora of a lexical noun.
        2425..=2590 => {
            a.word_count == 2
                && (268..=433).contains(&a.right_id)
                && gap <= 500
                && (left == 0 || (268..=398).contains(&left))
        }
        _ => false,
    }
}

/// A direct spelling of the same stem must preserve the entire ending.
/// Match both edges of the inflection before interpreting the final ID.
fn predicate(first: &ConversionCandidate, second: &ConversionCandidate, left: u16) -> bool {
    let ([a], [b]) = (first.segments(), second.segments()) else {
        return false;
    };
    let gap = second.cost.saturating_sub(first.cost);
    if !(1..500).contains(&a.right_id)
        || !(0..=2_000).contains(&gap)
        || !first.path_evidence().is_system_only()
        || !second.path_evidence().is_system_only()
    {
        return false;
    }
    let text = second.text();
    let split = text.find(|c| !kanji(c)).unwrap_or(text.len());
    let Some(stem) = first.text().strip_suffix(&text[split..]) else {
        return false;
    };
    if split == 0 || stem.len() < split {
        return false;
    }
    let single = a.word_count == 1 && b.word_count == 1;
    let same_width = split == stem.len() && split < text.len();
    if (12..=28).contains(&a.left_id) && a.left_id == b.left_id {
        return single && gap <= 500 && stem.len() > split;
    }
    if left == 0 {
        return false;
    }
    match (a.left_id, b.left_id) {
        // Adverbs fall below the function-word ID cutoff as well.
        (12..=28, 1841 | 1851 | 1909) => {
            let absorbed = a.word_count > b.word_count
                && b.word_count == 2
                && a.right_id == b.right_id
                && (368..=398).contains(&a.right_id)
                && gap <= 1_250;
            (single || absorbed) && first.text().len() >= 3 * 'あ'.len_utf8() && stem.len() > split
        }
        // An independent adjective after a particle, not a negation
        // attached to a verb stem.
        (12..=267, 2425..=2590) => {
            let inflected =
                a.word_count == 2 && b.word_count == 2 && a.right_id == b.right_id && gap <= 1_250;
            (single || inflected) && same_width && (268..=398).contains(&left) && gap <= 1_500
        }
        // A preceding noun can supply the object of a verb in the past
        // tense. Require a shorter stem and the same ending on both paths.
        (857..=1840, 857..=1840) => {
            (1841..=1898).contains(&left)
                && (142..=143).contains(&a.right_id)
                && a.right_id == b.right_id
                && a.word_count == 2
                && b.word_count == 2
                && split < text.len()
                && stem.len() > split
        }
        (2425..=2590, 2425..=2590) => {
            // Preserve colloquial kana before a final or quoting particle
            // unless the alternative resolves a dependent form or absorbs
            // a word. A connective provides evidence for the predicate.
            same_width
                && a.left_id != b.left_id
                && gap <= 1_500
                && (a.left_id >= 2473
                    || b.word_count < a.word_count
                    || matches!(a.right_id, 329..=367)
                    || (matches!(a.right_id, 368..=398) && gap <= 500))
        }
        // Inflected dictionary entries can absorb an auxiliary, so the
        // spelling may use fewer edges while keeping the same ending.
        (577..=856, 577..=856) => {
            // An analysis merging two auxiliaries before the conditional
            // copula changes the parse, not just the script of a verb.
            if a.right_id == 162 && a.word_count != b.word_count {
                return false;
            }
            // An adverb can introduce the independent predicate. With
            // matching edges keep the ending, even for a one-kanji stem.
            if (12..=28).contains(&left)
                && same_width
                && gap <= 1_000
                && a.word_count == b.word_count
                && a.word_count >= 2
                && a.right_id == b.right_id
            {
                return true;
            }
            same_width
                && split >= 2 * '字'.len_utf8()
                && a.left_id != b.left_id
                && a.right_id == b.right_id
                && b.word_count <= a.word_count
                && (b.word_count == 1 || a.word_count >= 3 || (329..=367).contains(&a.right_id))
        }
        _ => false,
    }
}

fn surname(page: &[ConversionCandidate], reading: &str, left: u16) -> Option<usize> {
    let [first, second, ..] = page else {
        return None;
    };
    let [a] = first.segments() else { return None };
    if reading.len() < 3 * 'あ'.len_utf8() || !first.path_evidence().is_system_only() {
        return None;
    }
    let name = |i: usize, budget: i64| {
        let row = page.get(i)?;
        (kanji_class(row, false) == Some(1923)
            && row.segments()[0].flags.contains(EntryFlags::PREDICTION)
            && (0..=budget).contains(&row.cost.saturating_sub(first.cost)))
        .then_some(row.text())
    };
    if left != 0 {
        // A determiner can modify the whole surname. Do not reinterpret a
        // genitive following an ordinary noun or a case particle.
        return ((2659..=2667).contains(&left)
            && a.word_count == 2
            && a.right_id == 433
            && first.text().ends_with('の')
            && (1909..=1919).contains(&a.left_id)
            && name(1, 1_500)?.len() >= 2 * '字'.len_utf8())
        .then_some(1);
    }
    if first.text() == reading {
        // Skipping the literal can land on another script (e.g. a
        // company) or a noun with a dangling の. Check the whole name.
        let [b] = second.segments() else { return None };
        let script = a.left_id == 1923
            && a.word_count == 1
            && b.left_id != 1923
            && second
                .text()
                .chars()
                .all(|c| matches!(c, 'ァ'..='ヺ' | 'ー'));
        let particle = b.word_count > 1 && b.right_id == 433 && second.text().ends_with('の');
        if (script || particle)
            && second.path_evidence().is_system_only()
            && name(2, 1_250)?.len() >= 2 * '字'.len_utf8()
        {
            return Some(2);
        }
        return None;
    }
    if first.system_entry_index().is_none() || !ordinary(a.flags) {
        return None;
    }
    let spelling = name(1, 1_000)?;
    let mut chars = first.text().chars();
    if !kanji(chars.next()?) {
        return None;
    }
    // Class 841 can also be the head of a complete past-tense entry
    // (噛んだ, 掘った). Its surface alone cannot establish a bare stem.
    let stem = matches!(a.left_id, 694 | 697 | 701 | 839 | 842)
        && !chars.as_str().is_empty()
        && chars.all(|c| matches!(c, 'ぁ'..='ゖ'))
        && spelling.len() >= 2 * '字'.len_utf8();
    // A general suffix lacks a host. Require an independent given name
    // as well as a surname before changing a one-character default.
    let suffix = a.left_id == 1949
        && first.text().len() == '字'.len_utf8()
        && spelling.len() == first.text().len()
        && kanji_class(page.get(2)?, false) == Some(1922);
    (stem || suffix).then_some(1)
}

/// A Space on a complete reading can mean the independent noun rather
/// than a continuative stem. Require the top single-kanji entry even when
/// the literal and its okurigana spelling occupy the first two places.
fn character(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    left: u16,
) -> Option<usize> {
    let first = &page[0];
    let second = &page[1];
    let [a] = first.segments() else { return None };
    let literal = first.text() == reading;
    let gap = second.cost.saturating_sub(first.cost);
    if !first.path_evidence().is_system_only() || !ordinary(a.flags) {
        return None;
    }
    if matches!(a.left_id, 694 | 697 | 701 | 702 | 727 | 839 | 841 | 842)
        && a.left_id == a.right_id
        && (literal || matches!(left, 1841 | 1851))
    {
        return ranked_character(
            dictionary,
            reading,
            &page[..page.len().min(3)],
            1_750,
            1,
            |id| matches!(id, 1851..=1898),
        );
    }
    if literal
        && left == 0
        && matches!(a.left_id, 1949 | 2600..=2642)
        && matches!(kanji_class(second, false), Some(2000..=2008 | 2011..=2018))
    {
        // An adverbial or counting suffix is not attached to a quantity.
        let other = page.get(2)?;
        if other.text().len() == '字'.len_utf8()
            && kanji_class(other, false) == Some(1949)
            && (0..=500).contains(&other.cost.saturating_sub(second.cost))
            && (0..=2_000).contains(&gap)
        {
            return Some(2);
        }
    }
    if !(0..=2_000).contains(&gap) || second.text().len() != '字'.len_utf8() {
        return None;
    }
    let id = kanji_class(second, false)?;
    // A one-mora irrealis verb is incomplete on its own. Require both
    // close path costs and a large independent character-rank advantage.
    if left == 0
        && reading.len() == 'あ'.len_utf8()
        && matches!(a.left_id, 694 | 839)
        && first.text().len() == '字'.len_utf8()
        && matches!(id, 1851..=1898)
        && gap <= 500
        && !dictionary
            .single_kanji(reading)
            .take(32)
            .any(|c| first.text().starts_with(c))
    {
        return ranked_character(dictionary, reading, &page[..2], gap, 16, |_| true);
    }
    let ranks = match (a.left_id, id) {
        (1922, 1851..=1898)
            if left != 1923
                && gap <= 500
                && first
                    .text()
                    .chars()
                    .all(|c| matches!(c, 'ァ'..='ヺ' | 'ー')) =>
        {
            10
        }
        (268..=433, 1851..=1898) if literal && gap <= 500 => 3,
        (268..=433, 1949)
            if literal && reading.len() == 'あ'.len_utf8() && matches!(left, 1841..=1898) =>
        {
            10
        }
        (268..=433 | 1851..=1898, 2102..=2129) if left != 0 && gap <= 1_500 => 1,
        (2600..=2642, 1949) if left != 0 => 5,
        _ => return None,
    };
    ranked_character(dictionary, reading, &page[..2], gap, ranks, |_| true)
}

pub(in crate::initial_selection) fn selection(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    left: u16,
) -> Option<usize> {
    let [first, second, ..] = page else {
        return None;
    };
    if !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー')) {
        return None;
    }
    if first.text() == reading {
        if whole_word(dictionary, reading, first, second, left) || predicate(first, second, left) {
            return Some(1);
        }
        // A given name in kana can be a complete spelling after a surname.
        if left == 1923
            && first.system_entry_index().is_some()
            && first.segments()[0].left_id == 1922
            && kanji_class(second, false) == Some(1922)
        {
            return Some(0);
        }
    }
    if let Some(i) = surname(page, reading, left) {
        return Some(i);
    }
    // A run of continuative fragments does not establish a complete
    // word. Only inspect the first competing full entry, without passing
    // another independent word to reach a name or a character.
    if (268..=398).contains(&left) && reading.len() <= 4 * 'あ'.len_utf8() {
        let fragment = |row: &ConversionCandidate| {
            matches!(row.segments(), [s] if (577..=856).contains(&s.left_id)
                && s.left_id == s.right_id && s.flags == EntryFlags::PREDICTION_EXCLUDED)
                && row.system_entry_index().is_some()
        };
        if fragment(first) {
            let (index, other) = page
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, row)| !fragment(row))?;
            if (0..=1_750).contains(&other.cost.saturating_sub(first.cost)) {
                match kanji_class(other, false) {
                    Some(1923)
                        if other.text().len() >= 2 * '字'.len_utf8()
                            && other.segments()[0].flags.contains(EntryFlags::PREDICTION) =>
                    {
                        return Some(index)
                    }
                    Some(1851..=1898)
                        if other.text().len() == '字'.len_utf8()
                            && dictionary
                                .single_kanji(reading)
                                .next()
                                .is_some_and(|ch| other.text().starts_with(ch)) =>
                    {
                        return Some(index)
                    }
                    _ => {}
                }
            }
        }
    }
    if reading.len() <= 4 * 'あ'.len_utf8() {
        return character(dictionary, reading, page, left);
    }
    None
}
