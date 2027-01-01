//! Cold first-Space defaults for kanji homophones. The Viterbi
//! score includes the cost of connecting a word at both ends of a sentence.
//! For close scores, compare the dictionary with an offline language model.
//! Never change lattice costs, candidate order or a subsequent page.
use sakura_core::{ConversionCandidate, Dictionary, EntryFlags};
use sakura_proto::{FixedStr, FixedVec, CANDIDATE_PAGE_SIZE, MAX_PREEDIT_BYTES};

#[path = "space_usage.rs"]
mod usage;

#[path = "space_noun_rank.rs"]
mod noun_rank;

#[path = "space_word_form.rs"]
mod word_form;

#[path = "space_adjacent.rs"]
mod adjacent;

pub(super) use adjacent::selection as adjacent_selection;

pub(super) use noun_rank::isolated_noun;
pub(super) use word_form::selection as word_form;

const MAX_GAP: i64 = 1_000;
const SINGLE_GAP: i64 = 500;
const NUMBER_PREFIX_GAP: i64 = 2_500;
const NODE_BUDGET: usize = 8_192;
const ENTRY_BUDGET: usize = 2_048;

// This is corpus evidence, never a source of candidates. Only the shipped
// lexicon and fixed grammatical frames go into the offline measurement.
type NounVote = (&'static str, &'static str, u8, bool, bool, u8);
static NOUN_VOTES: &[NounVote] = include!("../../../data/space-noun-votes.rs");
static KANJI_READINGS: &[(&str, char, u8, i32)] = include!("../../../data/space-kanji-readings.rs");

fn supported_noun(reading: &str) -> Option<&'static NounVote> {
    let index = NOUN_VOTES
        .binary_search_by_key(&reading, |row| row.0)
        .ok()?;
    Some(&NOUN_VOTES[index])
}

/// Count distinct dictionary readings of the character, and the excess
/// cost of this pronunciation relative to its cheapest one. Absence of
/// a record is never evidence for a unique pronunciation.
fn pronunciation(reading: &str, ch: char) -> Option<(u8, i32)> {
    let index = KANJI_READINGS
        .binary_search_by_key(&(reading, ch), |row| (row.0, row.1))
        .ok()?;
    let (_, _, count, excess) = KANJI_READINGS[index];
    Some((count, excess))
}

fn standalone_character(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    class: u16,
) -> Option<usize> {
    let first = &page[0];
    let ch = first.text().chars().next()?;
    let (count, excess) = pronunciation(reading, ch)?;
    let suffix = matches!(class, 1949..=1998) && excess >= 1_000;
    let polyphonic = matches!(class, 1851..=1898) && count >= 3 && excess >= 100;
    if !suffix && !polyphonic {
        return None;
    }
    // An independent noun can displace an expensive suffix. Between
    // ordinary nouns, look past other secondary readings only when a
    // single-reading character is in the same narrow cost band.
    let (gap, ranks) = if suffix {
        (MAX_GAP, 3)
    } else {
        (SINGLE_GAP, 5)
    };
    for (i, row) in page.iter().enumerate().skip(1) {
        if !(0..=gap).contains(&row.cost.saturating_sub(first.cost))
            || row.text().len() != ch.len_utf8()
            || !matches!(kanji_class(row, false), Some(1851..=1898))
        {
            continue;
        }
        let other = row.text().chars().next()?;
        let Some((readings, cost)) = pronunciation(reading, other) else {
            continue;
        };
        if !dictionary
            .single_kanji(reading)
            .take(ranks)
            .any(|c| c == other)
            || dictionary.single_kanji_variant(other).is_some()
        {
            continue;
        }
        if suffix {
            return (i == 1 && cost <= 100).then_some(i);
        }
        if cost == 0 {
            return (readings == 1).then_some(i);
        }
    }
    None
}

/// A compound can license a voiced initial that is rare in isolation.
/// Check for a cheaper unvoiced dictionary entry of the *same* word.
/// Both candidates must be independent words, with no preceding text.
fn voiced_compound(
    dictionary: &Dictionary<'_>,
    reading: &str,
    first: &ConversionCandidate,
    second: &ConversionCandidate,
) -> Option<usize> {
    let initial = reading.chars().next()?;
    // Each of these precomposed hiragana immediately follows its plain
    // counterpart in Unicode. Exclude semi-voiced and combining marks.
    if !"がぎぐげござじずぜぞだぢづでどばびぶべぼ".contains(initial) {
        return None;
    }
    let plain = char::from_u32(initial as u32 - 1)?;
    let mut key = FixedStr::<MAX_PREEDIT_BYTES>::new();
    key.push_str(plain.encode_utf8(&mut [0; 4])).ok()?;
    key.push_str(&reading[initial.len_utf8()..]).ok()?;
    let a = dictionary
        .entry_at(first.system_entry_index()? as usize)
        .ok()?;
    let b = dictionary
        .entry_at(second.system_entry_index()? as usize)
        .ok()?;
    let mut favored = false;
    let mut ambiguous = false;
    let mut seen = 0;
    dictionary
        .common_prefix_search(key.as_str(), |m| {
            seen += 1;
            if seen > 256 {
                return false;
            }
            if m.matched_bytes == reading.len()
                && ordinary(m.entry.flags)
                && noun(m.entry.left_id, false)
            {
                favored |= m.entry.surface_id == a.surface_id
                    && m.entry.word_cost.saturating_add(500) <= a.word_cost;
                ambiguous |= m.entry.surface_id == b.surface_id;
            }
            true
        })
        .ok()?;
    (seen <= 256 && favored && !ambiguous).then_some(1)
}

fn ordinary(flags: EntryFlags) -> bool {
    // In particular, a reading-yield or boundary alias cannot take over.
    flags.bits() & !(EntryFlags::PREDICTION | EntryFlags::IT).bits() == 0
}

fn kanji_class(row: &ConversionCandidate, allow_yield: bool) -> Option<u16> {
    let [word] = row.segments() else { return None };
    row.system_entry_index()?;
    // Grammatical carry can put a glossary alias ahead of its owner.
    // It may yield the lead, but cannot acquire it by this exception.
    let flags = if allow_yield {
        EntryFlags::from_bits(word.flags.bits() & !EntryFlags::READING_YIELD.bits())
    } else {
        word.flags
    };
    (ordinary(flags)
        && row
            .text()
            .chars()
            .all(|ch| matches!(ch, '一'..='鿿' | '々')))
    .then_some(word.left_id)
}

fn noun(class: u16, allow_suffix: bool) -> bool {
    matches!(class, 1841..=1919 | 1931..=1935) || (allow_suffix && matches!(class, 1936..=2025))
}

// Find the best attested one-character spelling for this grammatical
// position. Dictionary cost limits eligibility, never changes page order.
fn ranked_character(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    gap: i64,
    ranks: usize,
    accepts: impl Fn(u16) -> bool,
) -> Option<usize> {
    let first = page.first()?;
    for ch in dictionary.single_kanji(reading).take(ranks) {
        if let Some((index, _)) = page.iter().enumerate().skip(1).find(|(_, row)| {
            row.text().len() == ch.len_utf8()
                && row.text().starts_with(ch)
                && (0..=gap).contains(&row.cost.saturating_sub(first.cost))
                && kanji_class(row, false).is_some_and(&accepts)
        }) {
            return Some(index);
        }
    }
    None
}

/// A range of numbers normally uses the same counter at both ends.
/// Accept a direct counter of the new reading only, never copy text.
pub(super) fn counter(page: &[ConversionCandidate], unit: char) -> Option<usize> {
    let first = page.first()?;
    if !matches!(kanji_class(first, false), Some(1936..=2025)) {
        return None;
    }
    page.iter()
        .position(|row| {
            row.text().len() == unit.len_utf8()
                && row.text().starts_with(unit)
                && (0..=2_000).contains(&row.cost.saturating_sub(first.cost))
                && matches!(kanji_class(row, false), Some(1999..=2025))
        })
        .filter(|&i| i != 0)
}

/// After deleting a unit, a standalone temporal noun (e.g. 今日)
/// competes with the character attached to the retained digits.
pub(super) fn numeric_suffix(page: &[ConversionCandidate]) -> Option<usize> {
    let first = page.first()?;
    if !matches!(kanji_class(first, false), Some(1909..=1919)) {
        return None;
    }
    page.iter().enumerate().skip(1).find_map(|(i, row)| {
        (row.text().len() == '字'.len_utf8()
            && (0..=2_000).contains(&row.cost.saturating_sub(first.cost))
            && matches!(kanji_class(row, false), Some(1949..=1998 | 2011..=2018)))
        .then_some(i)
    })
}

/// A substring inside the removed text is insufficient. The reading
/// before it must name the whole retained stem in the system dictionary.
pub(super) fn matches_stem(dictionary: &Dictionary<'_>, reading: &str, text: &str) -> bool {
    let mut found = false;
    let mut budget = 256;
    let result = dictionary.common_prefix_search(reading, |hit| {
        if budget == 0 {
            return false;
        }
        budget -= 1;
        if hit.matched_bytes == reading.len() && ordinary(hit.entry.flags) {
            let mut surface = FixedStr::<MAX_PREEDIT_BYTES>::new();
            found = dictionary.write_surface(hit.entry, &mut surface).is_ok()
                && surface.as_str() == text;
        }
        !found
    });
    result.is_ok() && found
}

/// The first erased kanji must itself be a suffix of this reading.
/// Only substitute a prefix for a counter when resuming a compound.
pub(super) fn compound_prefix(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    erased: char,
) -> Option<usize> {
    if !matches!(kanji_class(page.first()?, false), Some(2011..=2018))
        || !page.iter().any(|row| {
            row.text().len() == erased.len_utf8()
                && row.text().starts_with(erased)
                && matches!(kanji_class(row, false), Some(1949..=1998))
        })
    {
        return None;
    }
    let index = ranked_character(dictionary, reading, page, 1_500, 16, |id| {
        matches!(id, 2600..=2639)
    })?;
    (!page[index].text().starts_with(erased)).then_some(index)
}

/// A replacement at the *end* of a compound should not start a new
/// prefix. A kana stem can take an ordinary suffix, while an existing
/// kanji suffix needs a distinct, well-ranked alternative.
pub(super) fn replacement(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
    end: char,
) -> Option<usize> {
    let first = page.first()?;
    let [word] = first.segments() else {
        return None;
    };
    first.system_entry_index()?;
    if !ordinary(word.flags) || !(2600..=2642).contains(&word.left_id) {
        return None;
    }
    if matches!(end, 'ァ'..='ヶ') {
        return ranked_character(dictionary, reading, page, 2_000, 24, |id| id == 1949);
    }
    let erased = page.iter().find(|row| {
        row.text().len() == end.len_utf8()
            && row.text().starts_with(end)
            && matches!(kanji_class(row, false), Some(1949..=1998))
    })?;
    let index = ranked_character(
        dictionary,
        reading,
        page,
        2_000,
        24,
        |id| matches!(id, 1949..=1998 | 2000..=2008),
    )?;
    (page[index].text() != erased.text()).then_some(index)
}

/// When retyping a long name after deleting the whole conversion,
/// prefer a one-character spelling variant to a shorter unrelated name.
pub(super) fn name_variant(page: &[ConversionCandidate]) -> Option<usize> {
    let first = page.first()?;
    let class = kanji_class(first, false)?;
    if !matches!(class, 1920..=1930) || first.text().len() < 3 * '字'.len_utf8() {
        return None;
    }
    page.iter().enumerate().skip(1).find_map(|(i, row)| {
        (row.text().len() == first.text().len()
            && (0..=1_500).contains(&row.cost.saturating_sub(first.cost))
            && kanji_class(row, false) == Some(class)
            && first
                .text()
                .chars()
                .zip(row.text().chars())
                .filter(|(a, b)| a != b)
                .count()
                == 1)
            .then_some(i)
    })
}

/// A separately committed stem has no grammatical carry. A general noun
/// suffix can finish it, while a non-independent noun or a boundary alias
/// has lost its usual context. Keep a well-attested suffix in place.
pub(super) fn stem_suffix(
    dictionary: &Dictionary<'_>,
    reading: &str,
    direct: &[ConversionCandidate],
) -> Option<usize> {
    let page = &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)];
    let first = page.first()?;
    let [word] = first.segments() else {
        return None;
    };
    first.system_entry_index()?;
    // A confirmed stem can turn a kana function word into the reading
    // of a suffix. Its ordinary sentence use still keeps the kana.
    if first.text() == reading
        && ordinary(word.flags)
        && (100..=433).contains(&word.left_id)
        && matches!(
            page.get(1).and_then(|row| kanji_class(row, false)),
            Some(1949..=1998)
        )
    {
        return ranked_character(dictionary, reading, &page[..2], 1_500, 2, |id| {
            matches!(id, 1949..=1998)
        });
    }
    if first.text().len() != '字'.len_utf8()
        || !first.text().chars().all(|c| matches!(c, '一'..='鿿'))
        || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
    {
        return None;
    }
    let (gap, ranks) = if word.flags.contains(EntryFlags::BOUNDARY_ALIAS) {
        (NUMBER_PREFIX_GAP, 5)
    } else {
        match kanji_class(first, false)? {
            2057..=2129 => (SINGLE_GAP, 16),
            1950..=1998 => {
                let rank = dictionary
                    .single_kanji(reading)
                    .take(32)
                    .position(|ch| first.text().starts_with(ch))?
                    + 1;
                if rank <= 5 {
                    return None;
                }
                (1_250, 5.min(rank / 2))
            }
            _ => return None,
        }
    };
    ranked_character(dictionary, reading, page, gap, ranks, |class| {
        matches!(class, 1949..=1998)
    })
}

/// A cheap noun spelling may also be the dependent form of the same
/// reading. Look for a close *lexical* competitor without that ambiguity,
/// even when sentence connection costs put another word between them.
fn independent_noun(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
) -> Option<usize> {
    let entry =
        |row: &ConversionCandidate| dictionary.entry_at(row.system_entry_index()? as usize).ok();
    let first = entry(&page[0])?;
    let (index, rival) = page.iter().enumerate().skip(1).find_map(|(i, row)| {
        if row.text().len() != page[0].text().len()
            || !(0..=MAX_GAP).contains(&row.cost.saturating_sub(page[0].cost))
            || !matches!(kanji_class(row, false), Some(1851..=1898))
        {
            return None;
        }
        let other = entry(row)?;
        (first.word_cost.abs_diff(other.word_cost) <= 100).then_some((i, other))
    })?;
    let mut dependent = [false; 2];
    let mut seen = 0;
    dictionary
        .common_prefix_search(reading, |m| {
            seen += 1;
            if seen > 256 {
                return false;
            }
            if m.matched_bytes == reading.len()
                && matches!(m.entry.left_id, 2057..=2195)
                && ordinary(m.entry.flags)
            {
                for (i, noun) in [first, rival].iter().enumerate() {
                    if m.entry.surface_id == noun.surface_id && m.entry.word_cost <= noun.word_cost
                    {
                        dependent[i] = true;
                    }
                }
            }
            true
        })
        .ok()?;
    (seen <= 256 && dependent == [true, false]).then_some(index)
}

pub(super) fn attested_second(
    dictionary: &Dictionary<'_>,
    reading: &str,
    direct: &[ConversionCandidate],
    left_context: u16,
) -> bool {
    let [first, second, ..] = direct else {
        return false;
    };
    if !reading.chars().all(|ch| matches!(ch, 'ぁ'..='ゖ' | 'ー')) {
        return false;
    }
    // A two-kana particle alone lacks a host. An independent noun
    // must also be the very first spelling in the character ordering.
    if left_context == 0
        && reading.len() == 2 * 'あ'.len_utf8()
        && first.text() == reading
        && first.system_entry_index().is_some()
        && matches!(first.segments(), [s] if (268..=433).contains(&s.left_id) && ordinary(s.flags))
        && ranked_character(dictionary, reading, &direct[..2], MAX_GAP, 1, |id| {
            id == 1851
        })
        .is_some()
    {
        return true;
    }
    usage::suffix(dictionary, reading, first, second)
}

/// A continuative verb can precede an ending inside a phrase. When the
/// reading ends here, compare a different single kanji that can stand
/// for the entire reading. Some stems are also nouns (e.g. 包み).
fn noun_over_stem(
    dictionary: &Dictionary<'_>,
    reading: &str,
    page: &[ConversionCandidate],
) -> Option<usize> {
    let first = &page[0];
    let [word] = first.segments() else {
        return None;
    };
    if !matches!(word.left_id, 701 | 842) || !ordinary(word.flags) {
        return None;
    }
    let mut chars = first.text().chars();
    let initial = chars.next()?;
    if !matches!(initial, '一'..='鿿')
        || chars.as_str().is_empty()
        || !chars.all(|ch| matches!(ch, 'ぁ'..='ゖ'))
    {
        return None;
    }
    let entry = dictionary
        .entry_at(first.system_entry_index()? as usize)
        .ok()?;
    let index = ranked_character(
        dictionary,
        reading,
        &page[..page.len().min(3)],
        MAX_GAP,
        3,
        |id| matches!(id, 1841..=1898 | 1949..=1998),
    )?;
    if page[index].text().starts_with(initial) {
        return None;
    }
    let mut nominal = false;
    let mut seen = 0;
    dictionary
        .common_prefix_search(reading, |m| {
            seen += 1;
            nominal = m.matched_bytes == reading.len()
                && m.entry.surface_id == entry.surface_id
                && matches!(m.entry.left_id, 1841..=1898);
            !nominal && seen <= 256
        })
        .ok()?;
    (!nominal && seen <= 256).then_some(index)
}

pub(super) fn selection(
    dictionary: &Dictionary<'_>,
    reading: &str,
    direct: &[ConversionCandidate],
    left_context: u16,
) -> Option<usize> {
    let page = &direct[..direct.len().min(CANDIDATE_PAGE_SIZE)];
    let first = page.first()?;
    let width = first.text().len();
    if page.len() < 2 || !reading.chars().all(|ch| matches!(ch, 'ぁ'..='ゖ' | 'ー')) {
        return None;
    }
    let single = width == '字'.len_utf8();
    let long = reading.chars().count() >= 6;
    let has_left_context = left_context != 0;
    let gap = page[1].cost.saturating_sub(first.cost);
    let same_role = matches!((first.segments(), page[1].segments()), ([a],[b])
        if a.left_id == b.left_id && a.right_id == b.right_id);
    // A nominal stem can also license less common suffixes.
    if single
        && noun(left_context, false)
        && matches!(first.segments(), [s] if s.flags.contains(EntryFlags::BOUNDARY_ALIAS))
    {
        return stem_suffix(dictionary, reading, page);
    }
    if has_left_context && (single || (!long && !same_role)) {
        return None;
    }
    if !single && !has_left_context {
        if let Some(index) = noun_over_stem(dictionary, reading, page) {
            return Some(index);
        }
    }
    // Compare a single initial kanji followed by kana against a compact
    // noun with the same initial. Preserve okurigana inside compounds.
    if same_role
        && (0..=100).contains(&gap)
        && first.system_entry_index().is_some()
        && ordinary(first.segments()[0].flags)
        && matches!(kanji_class(&page[1], false), Some(1841 | 1851))
        && page[1].text().len() >= 2 * '字'.len_utf8()
        && width > page[1].text().len()
        && first.text().starts_with(page[1].text().chars().next()?)
        && first
            .text()
            .chars()
            .skip(1)
            .all(|c| matches!(c, 'ぁ'..='ゖ'))
    {
        return Some(1);
    }
    let one_mora = reading.len() == 'あ'.len_utf8();
    if !has_left_context && reading.len() == 2 * 'あ'.len_utf8() && first.text() == reading {
        // An explicit Space on a short standalone reading may mean its
        // counter/suffix spelling. Keep #448 for phrases and for carry.
        return stem_suffix(dictionary, reading, page);
    }
    if one_mora
        && first.text() == reading
        && first.system_entry_index().is_some()
        && matches!(first.segments(), [s] if (268..=433).contains(&s.left_id) && ordinary(s.flags))
    {
        // A single isolated Space can request the kanji spelling of a
        // particle sound. Do not touch phrases or grammatical carry.
        return ranked_character(dictionary, reading, page, 2_000, 10, |id| {
            matches!(id, 1949..=1998)
        });
    }
    let class = kanji_class(first, has_left_context)?;
    if single && !has_left_context && matches!(class, 2057..=2129) {
        return usage::dependent_noun(dictionary, reading, page);
    }
    let model = supported_noun(reading);
    if !single
        && matches!(class, 1841 | 1851)
        && ordinary(first.segments()[0].flags)
        && !first.segments()[0].flags.contains(EntryFlags::IT)
    {
        if let Some(&(_, spelling, _, true, ..)) = model {
            if let Some((i, _)) = page.iter().enumerate().skip(1).find(|(_, row)| {
                row.text() == spelling
                    && spelling.len() == width
                    && kanji_class(row, false) == Some(class)
                    && first.segments()[0].right_id == row.segments()[0].right_id
                    && usage::model_agrees(dictionary, first, row, has_left_context)
            }) {
                return Some(i);
            }
        }
    }
    if !single && class == 1841 && ordinary(first.segments()[0].flags) {
        if let Some(index) = usage::verbal_noun(dictionary, page) {
            return Some(index);
        }
    }
    if single {
        if let Some(index) = standalone_character(dictionary, reading, page, class) {
            return Some(index);
        }
    }
    // Bare ichidan continuative forms and prefixes need another word.
    // Challenge them only if the character table strongly disagrees.
    if single && ((one_mora && matches!(class, 701..=707)) || matches!(class, 2600..=2642)) {
        let rank = dictionary
            .single_kanji(reading)
            .take(64)
            .position(|ch| first.text().starts_with(ch));
        if matches!(class, 701..=707) && rank.is_some_and(|p| p >= 16) {
            return ranked_character(dictionary, reading, page, 1_250, 8, |id| {
                matches!(id, 1841..=1898)
            });
        }
        if matches!(class, 2600..=2642) && rank.is_some_and(|p| p >= 10) {
            if let Some(index) = ranked_character(
                dictionary,
                reading,
                page,
                1_250,
                5,
                |id| matches!(id, 1841..=1898 | 1949..=1998),
            ) {
                return Some(index);
            }
        }
    }
    // A prefix cannot complete its usual construction on its own. For a
    // number prefix (Mozc 接頭詞,数接続), the missing number is especially
    // clear evidence. Only an independent noun may replace a prefix.
    let prefix = single && (2600..=2642).contains(&class);
    if !prefix && !noun(class, single) {
        return None;
    }
    if !has_left_context && !single && matches!(class, 1851..=1898) {
        if (0..=2_500).contains(&gap)
            && page[1].text().len() == width
            && matches!(kanji_class(&page[1], false), Some(1851..=1898))
            && voiced_compound(dictionary, reading, first, &page[1]).is_some()
        {
            return Some(1);
        }
        if let Some(index) = independent_noun(dictionary, reading, page) {
            return Some(index);
        }
    }
    // Cross-class comparisons require the immediate runner-up.
    let evidence = model.filter(|(_, word, ..)| {
        !single
            && word.len() == width
            && *word == page[1].text()
            && !matches!(class, 1899..=1919)
            && matches!(
                kanji_class(&page[1], false),
                Some(1841..=1898 | 1931..=1935)
            )
    });
    // Separate the nominal frames from the bare model winner. A verbal
    // noun can dominate in isolation yet lose every noun construction.
    // The current runner-up must itself be an ordinary general noun.
    if let Some(&(_, _, votes, bare, all_nouns, _)) = evidence {
        let strong = match class {
            1841 => all_nouns && votes >= 8,
            1851 => (bare || all_nouns) && votes >= 10,
            _ => false,
        };
        let cap = if class == 1851 && votes == 11 {
            1_250
        } else {
            SINGLE_GAP
        };
        if !has_left_context
            && strong
            && (0..=cap).contains(&gap)
            && !first.segments()[0].flags.contains(EntryFlags::IT)
            && matches!(kanji_class(&page[1], false), Some(1851))
        {
            return Some(1);
        }
    }
    let support = evidence.filter(|row| row.5 <= 2);
    let technical = support.is_some()
        && (!has_left_context || same_role)
        && page[1].segments()[0].flags.contains(EntryFlags::IT)
        && !first.segments()[0].flags.contains(EntryFlags::IT);
    let consensus =
        matches!(support, Some((_, _, 9.., true, ..))) && (0..=SINGLE_GAP).contains(&gap);
    // Identical left and right IDs give identical connection costs.
    // Preserve lexical evidence even after another word was committed.
    if has_left_context && (long || !same_role) {
        // Only unanimous evidence can challenge a larger connection cost.
        let unanimous =
            matches!(support, Some((_, _, 11, true, ..))) && (0..=MAX_GAP).contains(&gap);
        return (consensus || unanimous).then_some(1);
    }
    if long && consensus {
        return Some(1);
    }
    // If an earlier ranking pass has already adjusted the lexical gap,
    // do not undo its decision with generic continuation counts. The IT
    // exception below separately requires model and dictionary agreement.
    if has_left_context && !technical {
        let cost = |row: &ConversionCandidate| {
            dictionary
                .entry_at(row.system_entry_index()? as usize)
                .ok()
                .map(|e| i64::from(e.word_cost))
        };
        if gap != cost(&page[1])? - cost(first)? {
            return None;
        }
    }
    let limit = if single && (2639..=2642).contains(&class) {
        NUMBER_PREFIX_GAP
    } else if single {
        SINGLE_GAP
    } else {
        MAX_GAP
    };
    let mut contenders = FixedVec::<usize, CANDIDATE_PAGE_SIZE>::new();
    contenders.push(0).ok()?;
    // Only the first two rows have been proved equivalent under carry.
    let compared = if has_left_context { &page[..2] } else { page };
    for (index, row) in compared.iter().enumerate().skip(1) {
        let cap = if technical && index == 1 {
            1_250
        } else {
            limit
        };
        if (0..=cap).contains(&row.cost.saturating_sub(first.cost))
            && row.text().len() == width
            && kanji_class(row, false).is_some_and(|id| noun(id, single && !prefix))
        {
            contenders.push(index).ok()?;
        }
    }
    let alternatives = &contenders.as_slice()[1..];
    if alternatives.is_empty() {
        return None;
    }
    if single {
        // A counter normally needs a number. In a near tie prefer a
        // general suffix, unless the character table endorses the counter.
        if (2011..=2018).contains(&class)
            && alternatives[0] == 1
            && matches!(kanji_class(&page[1], false), Some(1949..=1998))
            && page[1].cost - first.cost <= 100
            && !dictionary
                .single_kanji(reading)
                .take(5)
                .any(|ch| first.text().starts_with(ch))
        {
            return Some(1);
        }
        // A common character may lose to a cheaper suffix class. Require
        // a clear preference in the separate, ordered single-kanji table.
        let mut best = None;
        for (position, ch) in dictionary.single_kanji(reading).take(32).enumerate() {
            if first.text().starts_with(ch) {
                let (index, rank) = best?;
                return (position >= 5 && position + 1 >= 2 * rank).then_some(index);
            }
            if position < 5 && best.is_none() {
                if let Some(&index) = alternatives
                    .iter()
                    .find(|&&i| page[i].text().starts_with(ch))
                {
                    best = Some((index, position + 1));
                }
            }
        }
        return None;
    }

    let mut evidence: [Continuations; CANDIDATE_PAGE_SIZE] = Default::default();
    let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
    let complete = dictionary
        .scan_descendant_entries(reading, NODE_BUDGET, ENTRY_BUDGET, |entry| {
            if !ordinary(entry.flags) {
                return true;
            }
            text.clear();
            if dictionary.write_surface(entry, &mut text).is_err() {
                return false;
            }
            for &i in contenders.as_slice() {
                if let Some(next) = text
                    .as_str()
                    .strip_prefix(page[i].text())
                    .and_then(|s| s.chars().next())
                {
                    evidence[i].record(entry.surface_id, next);
                    break;
                }
            }
            true
        })
        .ok()?;
    if !complete {
        return None;
    }
    let mut best = None;
    let mut margin = 0;
    for &i in alternatives {
        let bonus = evidence[i].bonus_over(&evidence[0]);
        // With grammatical carry, do not let a single extra family of
        // compounds flip the choice. Require at least two doublings.
        if has_left_context && bonus < 2 * CONTINUATION_DOUBLING {
            continue;
        }
        let gain = bonus - (page[i].cost - first.cost);
        if gain > margin {
            best = Some(i);
            margin = gain;
        }
    }
    if best.is_some() || alternatives[0] != 1 {
        return best;
    }
    // On a short reading keep the established default when the two
    // sources disagree. A technical noun needs both broad dictionary
    // support and a win across frames even to challenge the usual gap.
    let unsupported = evidence[0].surfaces.is_empty() && evidence[1].surfaces.is_empty();
    let broader = evidence[1].broader_than(&evidence[0]);
    ((technical && broader) || (consensus && unsupported)).then_some(1)
}

const CONTINUATION_DOUBLING: i64 = 400;

// Count distinct spellings, not dictionary rows. Multiple inflections of
// one phrase also need evidence from different following characters. Both
// counts saturate symmetrically, so saturation can only weaken a challenge.
#[derive(Default)]
struct Continuations {
    surfaces: FixedVec<u32, 32>,
    followers: FixedVec<char, 16>,
}

impl Continuations {
    fn broader_than(&self, other: &Self) -> bool {
        self.followers.len() >= 3
            && self.followers.len() > other.followers.len()
            && self.surfaces.len() >= 4
            && self.surfaces.len() > other.surfaces.len()
    }

    fn record(&mut self, surface_id: u32, next: char) {
        if !self.surfaces.as_slice().contains(&surface_id) {
            let _ = self.surfaces.push(surface_id);
        }
        if !self.followers.as_slice().contains(&next) {
            let _ = self.followers.push(next);
        }
    }

    fn bonus_over(&self, incumbent: &Self) -> i64 {
        let count = self.surfaces.len();
        let base = incumbent.surfaces.len();
        if count <= base || self.followers.len() <= incumbent.followers.len() {
            return 0;
        }
        // A single continuation can only break a near tie. Otherwise
        // require breadth and discount each doubling on the dictionary scale.
        if count < 4 || self.followers.len() < 3 {
            return if base == 0 { 100 } else { 0 };
        }
        (CONTINUATION_DOUBLING * i64::from((count / base.max(1)).ilog2())).min(MAX_GAP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_votes_are_strictly_sorted_and_bounded() {
        assert!(!NOUN_VOTES.is_empty());
        assert!(NOUN_VOTES.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for row @ &(reading, _, count, bare, noun, rank) in NOUN_VOTES {
            assert!((8..=11).contains(&count));
            assert!(bare || count < 11);
            assert!((1..=3).contains(&rank) && (rank < 3 || noun));
            assert_eq!(supported_noun(reading), Some(row));
        }
        assert_eq!(supported_noun(""), None);
    }

    #[test]
    fn character_costs_are_unique_and_relative_to_each_spelling() {
        assert!(!KANJI_READINGS.is_empty());
        assert!(KANJI_READINGS
            .windows(2)
            .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)));
        for &(r, ch, count, cost) in KANJI_READINGS {
            assert!(count > 0 && cost >= 0 && (count > 1 || cost == 0));
            assert_eq!(pronunciation(r, ch), Some((count, cost)));
        }
        assert!(pronunciation("", '字').is_none());
    }
}
