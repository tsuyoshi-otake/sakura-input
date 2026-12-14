//! Retrospective counts only. Never feed a future edit or a snapshot match
//! back into the ordering experiment. No assumption of host acknowledgement.
use super::{
    CommitRow, Event, HistoryRow, LearningRow, KEY_BACKSPACE, STATE_COMPOSING, STATE_CONVERTING,
    STATE_IDLE, STATE_PREDICTING,
};
use std::collections::{HashMap, HashSet, VecDeque};

const EDIT_MS: u64 = 10_000;
const ASCII_MS: u64 = 5_000;
type Identity<'a> = (u32, u16, u16, &'a str, &'a str);

#[derive(Default, Debug)]
pub(super) struct Counts {
    partial: usize,
    unique: [usize; 2],
    retained: [usize; 2],
    mixed: [usize; 2],
    erased: [usize; 2],
}

impl Counts {
    pub(super) fn report(&self, mut line: impl FnMut(&str, String)) {
        line("edit-partial", self.partial.to_string());
        for (i, label) in ["immediate", "after-commit"].iter().enumerate() {
            line(
                &format!("edit-{label}"),
                format!("unique {} retained {}", self.unique[i], self.retained[i]),
            );
        }
        for (i, label) in ["direct", "space"].iter().enumerate() {
            line(
                &format!("mixed-ascii-{label}"),
                format!("commits {} erased {}", self.mixed[i], self.erased[i]),
            );
        }
    }
}

struct Span<'a> {
    key: Identity<'a>,
    at: u64,
    left: usize,
    space: bool,
    mixed: bool,
    followed: bool,
    // None until the first erase reaches this commit.
    later: Option<bool>,
}

#[derive(Default)]
struct Session<'a> {
    spans: VecDeque<Span<'a>>,
    converting: bool,
    space: bool,
    last: u64,
}

fn mixed_ascii(c: &CommitRow) -> bool {
    !c.surface.is_empty()
        && c.surface.bytes().all(|b| b.is_ascii_alphabetic())
        && c.reading.bytes().any(|b| b.is_ascii_alphabetic())
        && c.reading
            .chars()
            .any(|ch| matches!(ch,'ぁ'..='ん'|'ァ'..='ヶ'))
}

pub(super) fn measure<'a>(rows: &'a [HistoryRow], learning: &[LearningRow]) -> Counts {
    let mut result = Counts::default();
    let learned: HashSet<_> = learning
        .iter()
        .filter(|l| !l.rejection)
        .map(|l| {
            (
                l.day,
                l.left_context,
                l.right_context,
                l.reading.as_str(),
                l.surface.as_str(),
            )
        })
        .collect();
    let mut occurrences = HashMap::new();
    let mut sessions = HashMap::<u64, Session<'_>>::new();
    let mut partial = Vec::new();
    let mut finish = |s: Span<'a>| {
        if s.space && s.left > 0 {
            if let Some(later) = s.later {
                partial.push((s.key, usize::from(later)));
            }
        }
    };
    for row in rows {
        if matches!(row.event, Event::Engine(_)) {
            for (_, session) in sessions.drain() {
                session.spans.into_iter().for_each(&mut finish);
            }
            continue;
        }
        let session = sessions.entry(row.session).or_default();
        let t = row.timestamp_ms;
        if row.scope != "normal" || matches!(row.event, Event::AiText) || t < session.last {
            session.spans.drain(..).for_each(&mut finish);
            *session = Session::default();
            if row.scope != "normal" {
                continue;
            }
        }
        session.last = t;
        while session.spans.front().is_some_and(|s| t - s.at > EDIT_MS) {
            finish(session.spans.pop_front().unwrap());
        }
        match &row.event {
            Event::Commit(c) => {
                let key = (
                    row.day,
                    c.left_context,
                    c.right_context,
                    c.reading.as_str(),
                    c.surface.as_str(),
                );
                *occurrences.entry(key).or_insert(0usize) += 1;
                let space = std::mem::take(&mut session.space);
                let converted = std::mem::take(&mut session.converting);
                let mixed = (space || !converted) && mixed_ascii(c);
                if mixed {
                    result.mixed[usize::from(space)] += 1;
                }
                let left = c.surface.chars().count();
                if left > 0 {
                    if let Some(previous) = session.spans.back_mut() {
                        previous.followed = true;
                    }
                    session.spans.push_back(Span {
                        key,
                        at: t,
                        left,
                        space,
                        mixed,
                        followed: false,
                        later: None,
                    });
                }
            }
            Event::Key(k) => {
                if k.state_after != STATE_CONVERTING {
                    session.converting = false;
                    session.space = false;
                } else if matches!(k.state_before, STATE_COMPOSING | STATE_PREDICTING) {
                    session.converting = true;
                    session.space = k.key_code == 2 && k.action == "convert";
                }
                if k.state_before == STATE_IDLE
                    && k.state_after == STATE_IDLE
                    && k.key_code == KEY_BACKSPACE
                    && !k.consumed
                    && k.modifiers <= 1
                {
                    if let Some(span) = session.spans.back_mut() {
                        span.later.get_or_insert(span.followed);
                        span.left -= 1;
                        if span.left == 0 {
                            if span.mixed && t - span.at <= ASCII_MS {
                                result.erased[usize::from(span.space)] += 1;
                            }
                            session.spans.pop_back();
                        }
                    }
                } else if (k.state_before == STATE_IDLE && !k.consumed) || k.action == "undo_commit"
                {
                    session.spans.drain(..).for_each(&mut finish);
                }
            }
            _ => {}
        }
    }
    for session in sessions.into_values() {
        session.spans.into_iter().for_each(&mut finish);
    }
    for (key, i) in partial {
        result.partial += 1;
        if occurrences[&key] == 1 {
            result.unique[i] += 1;
            result.retained[i] += usize::from(learned.contains(&key));
        }
    }
    result
}
