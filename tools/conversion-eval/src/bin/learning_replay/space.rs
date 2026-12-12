//! Counts-only experiment. No writes to the learning model or to user files.
use super::{
    CommitRow, KeyRow, PendingConversion, ReplayLearning, KEY_BACKSPACE, MODIFIER_ALT,
    MODIFIER_CTRL, STATE_COMPOSING, STATE_CONVERTING, STATE_IDLE, STATE_PREDICTING,
};
use sakura_core::ConversionCandidate;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(super) struct Audit {
    conversions: usize,
    changed: usize,
    nearby: usize,
    replayed: usize,
    reproduced: usize,
    matched: usize,
    changed_matched: usize,
    whole: usize,
    partial: usize,
    aligned: usize,
    followups: usize,
    bypass: Comparison,
    promote: Comparison,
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
    pub learning: &'a ReplayLearning,
    pub unlearned: &'a ReplayLearning,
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
        let choose = |model: &ReplayLearning| {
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
