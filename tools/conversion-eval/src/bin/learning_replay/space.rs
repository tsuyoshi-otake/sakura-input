//! Counts-only experiment. No writes to the learning model or to user files.
use super::{
    CommitRow, KeyRow, PendingConversion, ReplayLearning, ReplayTrail, KEY_BACKSPACE, MODIFIER_ALT,
    MODIFIER_CTRL, STATE_COMPOSING, STATE_CONVERTING, STATE_IDLE, STATE_PREDICTING,
};
use sakura_core::{ConversionCandidate, Dictionary};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub(super) struct Audit {
    conversions: usize,
    changed: usize,
    nearby: usize,
    replayed: usize,
    reproduced: usize,
    matched: usize,
    changed_matched: usize,
    cold_all_match: usize,
    cold_readings: BTreeSet<String>,
    cold_readings_match: usize,
    cold_words: usize,
    cold_word_readings: BTreeSet<String>,
    cold_word_readings_match: usize,
    cold_match: usize,
    cold_changed: usize,
    cold_match_changed: usize,
    changed_top15: usize,
    matched_top15: usize,
    untrained_matched_top15: usize,
    deep: DeepMisses,
    single_kanji: WordMatches,
    proper_names: WordMatches,
    missed_rank: [usize; 4],
    // Analysis only. Neither these counts nor future commits influence
    // selection. A spelling can be an error here and correct elsewhere.
    cold_spellings: BTreeMap<(String, String), SpellingUse>,
    untrained_all_match: usize,
    untrained_match: usize,
    untrained_match_changed: usize,
    whole: usize,
    partial: usize,
    aligned: usize,
    followups: usize,
    bypass: Comparison,
    promote: Comparison,
}
#[derive(Debug, Default)]
struct SpellingUse {
    committed: bool,
    missed: usize,
}

/// Use the committed dictionary path to fix the cohort, independently of
/// which spelling either policy chose. One-character names count as names.
#[derive(Debug, Default)]
struct WordMatches {
    events: usize,
    cold: usize,
    with_edits: usize,
}

impl WordMatches {
    fn record(&mut self, cold: bool, with_edits: bool) {
        self.events += 1;
        self.cold += usize::from(cold);
        self.with_edits += usize::from(with_edits);
    }
}

/// Decompose a missed rank 3..15 spelling relative to the selected word.
/// The residual includes *all* path adjustments, not just BOS/EOS.
#[derive(Debug, Default)]
struct DeepMisses {
    reversed: usize,
    widened: usize,
    unchanged: usize,
    narrowed: usize,
    unknown: usize,
}

impl DeepMisses {
    fn record(&mut self, lexical_gap: Option<i64>, path_gap: i64) {
        match lexical_gap {
            None => self.unknown += 1,
            Some(gap) if gap < 0 && path_gap >= 0 => self.reversed += 1,
            Some(gap) if gap < path_gap => self.widened += 1,
            Some(gap) if gap > path_gap => self.narrowed += 1,
            Some(_) => self.unchanged += 1,
        }
    }
}

#[derive(Debug, Default)]
struct Comparison {
    scored: usize,
    gain: usize,
    harm: usize,
    both_miss: usize,
}
impl Comparison {
    fn score(&mut self, baseline: bool, alternative: bool) {
        self.scored += 1;
        match (baseline, alternative) {
            (false, true) => self.gain += 1,
            (true, false) => self.harm += 1,
            (false, false) => self.both_miss += 1,
            (true, true) => {}
        }
    }
}
impl Audit {
    fn word_class(&mut self, text: &str, left_id: u16) -> Option<&mut WordMatches> {
        if matches!(left_id, 1920..=1929) {
            Some(&mut self.proper_names)
        } else if text.len() == '字'.len_utf8()
            && text.starts_with(|ch| matches!(ch, '一'..='鿿' | '々'))
        {
            Some(&mut self.single_kanji)
        } else {
            None
        }
    }

    /// Keep grammatical carry on the full sample, but remove learning, cache
    /// and retypes. Count the earliest event per reading separately in each
    /// cohort so frequent repeats cannot hide the breadth of a change.
    pub(super) fn cold_selection(
        &mut self,
        dictionary: &Dictionary<'_>,
        unlearned: &ReplayLearning<'_>,
        trail: &ReplayTrail,
        commit: &CommitRow,
        shown: &str,
        candidates: &[ConversionCandidate],
    ) {
        let choice = unlearned.first_candidate(&commit.reading, commit.left_context, candidates);
        let matched = candidates[choice.index].text() == commit.surface;
        self.cold_all_match += usize::from(matched);
        // Same sample, still no learning/cache. Keep only the observable
        // edits and immediately preceding stem in this session.
        let live = unlearned.first_candidate_with_trail(
            &commit.reading,
            commit.left_context,
            candidates,
            trail,
        );
        let hit = candidates[live.index].text() == commit.surface;
        self.untrained_all_match += usize::from(hit);
        // Same first 15 as the fixed homophone diagnostic, including
        // words following a grammatical cue. No history text is emitted.
        let target = candidates
            .iter()
            .take(15)
            .find(|row| row.text() == commit.surface && row.system_entry_index().is_some());
        if let Some(segment) = target.and_then(|row| row.segments().first()) {
            if let Some(counts) = self.word_class(&commit.surface, segment.left_id) {
                counts.record(matched, hit);
            }
        }
        if self.cold_readings.insert(commit.reading.clone()) {
            self.cold_readings_match += usize::from(matched);
        }

        // Isolated words are defined by the original display, commit and
        // unchanged dictionary paths, independently of our new selection.
        let kanji = |s: &str| !s.is_empty() && s.chars().all(|ch| matches!(ch, '一'..='鿿' | '々'));
        if commit.left_context != 0
            || !kanji(shown)
            || !kanji(&commit.surface)
            || candidates
                .first()
                .is_none_or(|row| row.system_entry_index().is_none())
        {
            return;
        }
        let Some(index) = candidates
            .iter()
            .position(|row| row.text() == commit.surface && row.system_entry_index().is_some())
        else {
            return;
        };
        if self.cold_word_readings.insert(commit.reading.clone()) {
            self.cold_word_readings_match += usize::from(matched);
        }
        let changed = shown != commit.surface;
        self.cold_spellings
            .entry((commit.reading.clone(), commit.surface.clone()))
            .or_default()
            .committed = true;
        if changed && index < 15 {
            self.changed_top15 += 1;
            self.matched_top15 += usize::from(matched);
            self.untrained_matched_top15 += usize::from(hit);
            if !matched && index >= 2 {
                let selected = &candidates[choice.index];
                let target = &candidates[index];
                let cost = |row: &ConversionCandidate| {
                    let id = row.system_entry_index()?;
                    dictionary
                        .entry_at(id as usize)
                        .ok()
                        .map(|e| i64::from(e.word_cost))
                };
                let gap = cost(target).zip(cost(selected)).map(|(a, b)| a - b);
                self.deep
                    .record(gap, target.cost.saturating_sub(selected.cost));
            }
        }
        if changed && !matched {
            let bucket = match index {
                0 => 0,
                1 => 1,
                2..=6 => 2,
                _ => 3,
            };
            self.missed_rank[bucket] += 1;
            self.cold_spellings
                .entry((
                    commit.reading.clone(),
                    candidates[choice.index].text().to_owned(),
                ))
                .or_default()
                .missed += 1;
        }
        self.cold_words += 1;
        self.cold_match += usize::from(matched);
        self.cold_changed += usize::from(changed);
        self.cold_match_changed += usize::from(changed && matched);
        self.untrained_match += usize::from(hit);
        self.untrained_match_changed += usize::from(changed && hit);
    }

    /// Compare the learned selection with both the actual first display
    /// and the immediate commit. Neither is a label for user intent.
    pub(super) fn selection(&mut self, selected: &str, shown: &str, committed: &str) {
        self.replayed += 1;
        self.reproduced += usize::from(selected == shown);
        self.matched += usize::from(selected == committed);
        self.changed_matched += usize::from(shown != committed && selected == committed);
    }

    pub(super) fn report(&self, mut line: impl FnMut(&str, String)) {
        for (key, count) in [
            ("space-conversions", self.conversions),
            ("space-changed", self.changed),
            ("space-changed-rank-2-5", self.nearby),
            ("space-replayed", self.replayed),
            ("space-reproduced", self.reproduced),
            ("space-match-commit", self.matched),
            ("space-match-changed-commit", self.changed_matched),
            ("space-cold-all-match", self.cold_all_match),
            ("space-single-kanji", self.single_kanji.events),
            ("space-cold-single-kanji-match", self.single_kanji.cold),
            (
                "space-untrained-single-kanji-match",
                self.single_kanji.with_edits,
            ),
            ("space-proper-names", self.proper_names.events),
            ("space-cold-proper-names-match", self.proper_names.cold),
            (
                "space-untrained-proper-names-match",
                self.proper_names.with_edits,
            ),
            ("space-cold-readings", self.cold_readings.len()),
            ("space-cold-readings-match", self.cold_readings_match),
            ("space-cold-word-readings", self.cold_word_readings.len()),
            (
                "space-cold-word-readings-match",
                self.cold_word_readings_match,
            ),
            ("space-cold-words", self.cold_words),
            ("space-cold-match", self.cold_match),
            ("space-cold-changed", self.cold_changed),
            ("space-cold-match-changed", self.cold_match_changed),
            ("space-cold-changed-top15", self.changed_top15),
            ("space-cold-match-changed-top15", self.matched_top15),
            (
                "space-untrained-match-changed-top15",
                self.untrained_matched_top15,
            ),
            ("space-cold-miss-3-15-reversed", self.deep.reversed),
            ("space-cold-miss-3-15-widened", self.deep.widened),
            ("space-cold-miss-3-15-unchanged", self.deep.unchanged),
            ("space-cold-miss-3-15-narrowed", self.deep.narrowed),
            ("space-cold-miss-3-15-unknown", self.deep.unknown),
            ("space-cold-miss-rank-1", self.missed_rank[0]),
            ("space-cold-miss-rank-2", self.missed_rank[1]),
            ("space-cold-miss-rank-3-7", self.missed_rank[2]),
            ("space-cold-miss-rank-8-plus", self.missed_rank[3]),
            (
                "space-cold-miss-used-elsewhere",
                self.cold_spellings
                    .values()
                    .filter(|usage| usage.committed)
                    .map(|usage| usage.missed)
                    .sum(),
            ),
            ("space-untrained-all-match", self.untrained_all_match),
            ("space-untrained-match", self.untrained_match),
            (
                "space-untrained-match-changed",
                self.untrained_match_changed,
            ),
            ("space-whole-retypes", self.whole),
            ("space-partial-retypes", self.partial),
            ("partial-aligned", self.aligned),
            ("partial-followups", self.followups),
        ] {
            line(key, count.to_string());
        }
        for (key, c) in [
            ("partial-bypass", &self.bypass),
            ("partial-promote", &self.promote),
        ] {
            line(
                key,
                format!(
                    "scored {} gain {} harm {} both-miss {}",
                    c.scored, c.gain, c.harm, c.both_miss
                ),
            );
        }
    }
}

pub(super) struct Observation<'a> {
    pub time: u64,
    pub commit: &'a CommitRow,
    pub pending: Option<&'a PendingConversion>,
    pub candidates: &'a [ConversionCandidate],
    pub retyping: bool,
    pub learning: &'a ReplayLearning<'a>,
    pub unlearned: &'a ReplayLearning<'a>,
}

#[derive(Debug)]
struct Original {
    at: u64,
    commit: CommitRow,
    erased: usize,
    boundaries: Vec<(usize, usize)>,
}
type Context = (String, u16);
#[derive(Debug)]
struct Trial {
    old: String,
    replacement: String,
    explicit: bool,
}
#[derive(Debug)]
enum Edit {
    Whole,
    Partial(Option<(Context, Trial)>),
}

#[derive(Debug, Default)]
pub(super) struct Session {
    converting: bool,
    previous: Option<Original>,
    staged: Option<Edit>,
    trials: BTreeMap<Context, Trial>,
}

impl Session {
    pub(super) fn converting(&self) -> bool {
        self.converting
    }

    pub(super) fn key(&mut self, key: &KeyRow, now: u64) {
        if key.state_after != STATE_CONVERTING {
            self.converting = false;
        } else if matches!(key.state_before, STATE_COMPOSING | STATE_PREDICTING) {
            self.converting = key.action == "convert";
        }
        if key.action == "undo_commit" {
            *self = Self::default();
        } else if key.action == "cancel" {
            self.previous = None;
            self.staged = None;
        } else if key.state_before == STATE_IDLE && key.state_after == STATE_IDLE {
            self.staged = None;
            if key.key_code == KEY_BACKSPACE
                && !key.consumed
                && !key.repeat
                && key.modifiers & (MODIFIER_CTRL | MODIFIER_ALT) == 0
            {
                self.previous = self
                    .previous
                    .take()
                    .filter(|p| p.erased > 0 || now.checked_sub(p.at).is_some_and(|dt| dt <= 3000));
                if let Some(p) = &mut self.previous {
                    p.erased += 1;
                }
            } else {
                self.previous = None;
            }
        }
    }

    pub(super) fn commit(&mut self, audit: &mut Audit, obs: Observation<'_>) {
        // Confirm only after a subsequent commit. Discard edits followed
        // by a further erase or undo, and never flush an incomplete trace.
        match self.staged.take() {
            Some(Edit::Whole) => audit.whole += 1,
            Some(Edit::Partial(trial)) => {
                audit.partial += 1;
                if let Some((context, trial)) = trial {
                    audit.aligned += 1;
                    self.trials.insert(context, trial);
                }
            }
            None => {}
        }
        let c = obs.commit;
        let valid = std::mem::take(&mut self.converting);
        let pending = obs.pending.filter(|_| valid);
        if let Some(previous) = self.previous.take() {
            self.staged = previous.replacement(c, obs.time, pending.is_some_and(|p| p.moved));
        }
        let Some(pending) = pending else { return };
        audit.conversions += 1;
        if pending.first_candidate != c.surface {
            audit.changed += 1;
            if matches!(
                obs.candidates.iter().position(|v| v.text() == c.surface),
                Some(1..=4)
            ) {
                audit.nearby += 1;
            }
        }
        if obs.retyping {
            return;
        }
        let context = (c.reading.clone(), c.left_context);
        if let Some(trial) = self.trials.remove(&context) {
            audit.followups += 1;
            if pending.moved && !obs.candidates.is_empty() {
                trial.compare(audit, &obs, &pending.first_candidate);
            }
        }
        if !pending.moved && pending.first_candidate == c.surface {
            let boundaries = obs
                .candidates
                .iter()
                .find(|v| v.text() == c.surface)
                .map(|v| {
                    v.segments()
                        .iter()
                        .skip(1)
                        .map(|s| (usize::from(s.reading_start), usize::from(s.text_start)))
                        .collect()
                })
                .unwrap_or_default();
            self.previous = Some(Original {
                at: obs.time,
                commit: c.clone(),
                erased: 0,
                boundaries,
            });
        }
    }
}

impl Original {
    fn replacement(self, current: &CommitRow, now: u64, explicit: bool) -> Option<Edit> {
        let old = self.commit;
        if self.erased == 0 || now.checked_sub(self.at)? > 15000 || current.reading.is_empty() {
            return None;
        }
        let retained = old.surface.chars().count().checked_sub(self.erased)?;
        let prefix = old.reading.strip_suffix(&current.reading)?;
        if retained == 0 {
            return (prefix.is_empty() && old.surface != current.surface).then_some(Edit::Whole);
        }
        let (end, _) = old.surface.char_indices().nth(retained)?;
        if prefix.is_empty() || old.surface[end..] == current.surface {
            return None;
        }
        // Never infer a reading boundary from a surface character count alone.
        let aligned = self.boundaries.contains(&(prefix.len(), end));
        Some(Edit::Partial(aligned.then(|| {
            let replacement = format!("{}{}", &old.surface[..end], current.surface);
            (
                (old.reading, old.left_context),
                Trial {
                    old: old.surface,
                    replacement,
                    explicit,
                },
            )
        })))
    }
}

impl Trial {
    fn compare(&self, audit: &mut Audit, obs: &Observation<'_>, shown: &str) {
        let c = obs.commit;
        let choose = |model: &ReplayLearning<'_>| {
            model.first_candidate(&c.reading, c.left_context, obs.candidates)
        };
        let baseline = choose(obs.learning);
        if !baseline.learned
            || obs.candidates[baseline.index].text() != shown
            || shown != self.old
            || obs
                .candidates
                .iter()
                .filter(|v| v.text() == self.replacement)
                .count()
                != 1
        {
            return;
        }
        let kept = shown == c.surface;
        audit.bypass.score(
            kept,
            obs.candidates[choose(obs.unlearned).index].text() == c.surface,
        );
        if self.explicit {
            audit.promote.score(kept, self.replacement == c.surface);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Audit, DeepMisses};

    #[test]
    fn one_character_name_belongs_to_only_one_cohort() {
        let mut audit = Audit::default();
        audit.word_class("林", 1923).unwrap().record(false, true);
        audit.word_class("林", 1851).unwrap().record(true, true);
        assert!(audit.word_class("林業", 1851).is_none());
        assert!(audit.word_class("の", 433).is_none());
        assert_eq!(audit.proper_names.events, 1);
        assert_eq!(audit.proper_names.cold, 0);
        assert_eq!(audit.proper_names.with_edits, 1);
        assert_eq!(audit.single_kanji.events, 1);
        assert_eq!(audit.single_kanji.cold, 1);
    }

    #[test]
    fn each_cost_comparison_has_one_outcome() {
        let mut counts = DeepMisses::default();
        for lexical in [Some(-1), Some(0), Some(10), Some(11), None] {
            counts.record(lexical, 10);
        }
        assert_eq!(
            [
                counts.reversed,
                counts.widened,
                counts.unchanged,
                counts.narrowed,
                counts.unknown
            ],
            [1; 5]
        );
    }
}
