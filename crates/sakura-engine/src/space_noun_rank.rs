//! Last resort for an isolated noun on first Space. Compare all eligible
//! spellings on the direct page in the same units, including the incumbent.
//! The offline model contains six shared coefficients and dictionary facts,
//! never a preferred spelling keyed by a reading.
use super::{kanji_class, supported_noun, ConversionCandidate, Dictionary, EntryFlags};
use sakura_proto::CANDIDATE_PAGE_SIZE;

include!("../../../data/space-noun-rank.rs");

// Costs and learned coefficients each retain three decimal places.
const CLEAR_MARGIN: i64 = 400_000;
const MIN_MARGIN: i64 = 100_000;
const NEAR_TIE_COST: i32 = 100;

struct Noun {
    cost: i32,
    position: u16,
    excess: u16,
    class: u16,
    flags: EntryFlags,
}

impl Noun {
    fn from_row(
        dictionary: &Dictionary<'_>,
        reading: &str,
        row: &ConversionCandidate,
    ) -> Option<Self> {
        let class @ (1841 | 1851) = kanji_class(row, false)? else {
            return None;
        };
        let entry = dictionary
            .entry_at(row.system_entry_index()? as usize)
            .ok()?;
        let text = row.text();
        let position = PROFILES
            .binary_search_by_key(&text, |p| p.0)
            .map_or(0, |i| PROFILES[i].1);
        let excess = EXCESS
            .binary_search_by_key(&(reading, text), |p| (p.0, p.1))
            .map_or(0, |i| EXCESS[i].2);
        Some(Self {
            cost: entry.word_cost,
            position,
            excess,
            class,
            flags: entry.flags,
        })
    }

    fn score(&self, incumbent: bool) -> i64 {
        // The raw ordering is one feature. Do not charge the BOS and EOS
        // connection costs again on top of the word's own lexicon cost.
        let features = [
            self.cost,
            i32::from(incumbent) * 1000,
            i32::from(self.class == 1841) * 1000,
            i32::from(self.flags.contains(EntryFlags::PREDICTION)) * 1000,
            i32::from(self.excess),
            i32::from(self.position),
        ];
        features
            .into_iter()
            .zip(WEIGHTS)
            .map(|(x, w)| i64::from(x) * i64::from(w))
            .sum()
    }
}

pub(in crate::initial_selection) fn isolated_noun(
    dictionary: &Dictionary<'_>,
    reading: &str,
    direct: &[ConversionCandidate],
    recent_it: bool,
) -> Option<usize> {
    let first = direct.first()?;
    if direct.len() < 2
        || first.text().len() < 2 * '字'.len_utf8()
        || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
    {
        return None;
    }
    let head = Noun::from_row(dictionary, reading, first)?;
    let initial = head.score(true);
    let mut best = initial;
    let mut runner_up = initial;
    let mut winner = None;
    for (i, row) in direct.iter().take(CANDIDATE_PAGE_SIZE).enumerate().skip(1) {
        if row.text().len() != first.text().len()
            || !(0..=3_000).contains(&row.cost.saturating_sub(first.cost))
        {
            continue;
        }
        let Some(noun) = Noun::from_row(dictionary, reading, row) else {
            continue;
        };
        let score = noun.score(false);
        if score > best {
            runner_up = best;
            best = score;
            winner = Some((i, noun));
        } else {
            runner_up = runner_up.max(score);
        }
    }
    // Never skip an unsupported winner to promote a weaker runner-up.
    let (index, noun) = winner?;
    let technical = head.flags.contains(EntryFlags::IT);
    let extra_cost = noun.cost.saturating_sub(head.cost);
    if noun.position == 0
        || noun.excess != 0
        || extra_cost > 1_250
        || (technical && (recent_it || noun.class != head.class))
        || best - runner_up < MIN_MARGIN
        || (recent_it && super::usage::favors_incumbent(first.text(), direct[index].text()))
    {
        return None;
    }
    let support = supported_noun(reading);
    let agrees = support.is_some_and(|v| v.1 == direct[index].text());
    if head.excess == 0 && !agrees && support.is_some() {
        return None;
    }
    // A discounted technical entry in a neutral session and a less usual
    // pronunciation can win on path cost alone. Vocabulary position alone
    // is genre-sensitive. Without corroboration, require a clear margin
    // and a word cost at least competitive with the incumbent.
    (technical
        || head.excess != 0
        || agrees
        || (best - initial >= CLEAR_MARGIN && extra_cost <= NEAR_TIE_COST))
        .then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_inputs_are_unambiguous_and_scaled() {
        assert!(!PROFILES.is_empty() && !EXCESS.is_empty());
        assert!(PROFILES.windows(2).all(|p| p[0].0 < p[1].0));
        assert!(EXCESS
            .windows(2)
            .all(|p| (p[0].0, p[0].1) < (p[1].0, p[1].1)));
        assert!(PROFILES
            .iter()
            .all(|&(t, n)| t.chars().count() >= 2 && (1..=1000).contains(&n)));
        assert!(EXCESS.iter().all(|p| (1..=2500).contains(&p.2)));
        assert!(WEIGHTS[0] < 0 && WEIGHTS[4] < 0 && WEIGHTS[5] > 0);
    }
}
