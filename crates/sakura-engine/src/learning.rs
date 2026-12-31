//! Bounded persistent personalization (DESIGN §5.4).
//!
//! The on-disk log is the source of truth. Each record is length- and CRC32-
//! prefixed; startup truncates only a torn/corrupt tail after the last verified
//! record. The in-memory index is a fixed four-way set-associative table, so
//! both memory and lookup work stay O(1) as history grows. A joined maintenance
//! thread flushes and compacts the source log before its hard disk ceiling.

use std::collections::HashSet;
#[cfg(test)]
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(test)]
use std::io::Write;
#[cfg(all(test, windows))]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sakura_ipc::{debug_trace, MAX_INSTANCES};
use sakura_proto::{EngineTimingSite, FixedStr, CANDIDATE_PAGE_SIZE, MAX_PREEDIT_BYTES};
pub use sakura_store::learning::{
    read_snapshot, LearningRecord, LearningSnapshot, LEARNING_FORMAT_VERSION,
    MAX_LEARNING_LOG_BYTES,
};
use sakura_store::learning::{
    rejection_is_recordable, LearningLog, LogForget, LogMaintenance, OperationReceipt, ReplayEvent,
    ReplayView,
};
#[cfg(test)]
use sakura_store::learning::{
    test_crc32 as crc32, test_encode_record as encode_record, test_header as header,
    test_read_header as read_header, test_read_within_bound as read_within_bound,
    LearningFaultPoint as ForgetFaultPoint, LearningFaultScope as ForgetFaultScope,
    FORMAT_VERSION_1, FORMAT_VERSION_2, HEADER_LEN, RECORD_COMMIT, REPAIR_SUPPRESS_SURFACE,
};

use self::rejection::{RejectionGate, RejectionKey, RejectionTable};
use crate::session::{text_hash, MAX_SESSIONS};
use crate::timing;

const BUCKETS: usize = 32_768;
const WAYS: usize = 3;
const SLOT_COUNT: usize = BUCKETS * WAYS;
pub const MAX_LEARNING_ENTRIES: usize = SLOT_COUNT;
/// Fixed number of exact `(reading, surface)` entries retained for prediction.
///
/// This is a storage and ranking window, not a per-result display limit.  The
/// prediction module independently caps how many retained entries can appear
/// in one suggestion result.
const MAX_PREDICTION_HISTORY_ENTRIES: usize = 128;
const MAX_HISTORY_TEXT_BYTES: usize = 512;
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(5);
/// A learned choice loses half of its effective evidence every 30 days.
///
/// The same decay applies to exact-context and general preferences.  Exact
/// context remains more specific, but an old one-off choice must not override
/// the converter's current grammatical ranking indefinitely.
const LEARNING_HALF_LIFE_DAYS: u32 = 30;
/// Upper bound on commits waiting for their session's next action (#275).
///
/// One service is shared by every data-pipe dispatcher in the process, and a
/// live session stages at most one record, so the bound is the most sessions
/// the process can hold at once (#277). More than this means sessions vanished
/// without a terminal request, so the oldest record that is not awaiting an
/// undo outcome is learned rather than silently dropped, which keeps memory
/// bounded without losing evidence.
const MAX_STAGED_COMMITS: usize = MAX_INSTANCES as usize * MAX_SESSIONS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningPreference {
    pub exact: Option<usize>,
    pub general: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct LearningKey {
    general: bool,
    left_context: u16,
    right_context: u16,
    reading_hash: u64,
    reading_len: u16,
    surface_hash: u64,
    surface_len: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreferenceScope {
    Ordinary,
    FirstSpace,
    // The dispatcher would promote a kanji spelling over an otherwise
    // protected kana row. A prior conversion back to kana must stick.
    PromotedKana,
}

#[derive(Debug, Clone, Copy)]
struct PreferenceQuery {
    general: bool,
    left_context: u16,
    reading_hash: u64,
    reading_len: u16,
    day: u32,
    exact: bool,
    scope: PreferenceScope,
}

struct PreferenceSelection<'a> {
    candidate_index: Option<usize>,
    /// The chosen exact surface and sequence, only when exact spellings conflict.
    exact_conflict: Option<(&'a str, u64)>,
}

/// How much evidence a learned choice has after recency decay.
///
/// Candidate indices are the converter's unpersonalized order, so this is a
/// guardrail rather than another independent score scale.  A weak choice may
/// affect only an already-near candidate; repeated, recent exact-context
/// choices earn a wider influence.  General (context-free) learning is always
/// more conservative because it has less evidence about the current sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LearningStrength {
    Weak,
    Medium,
    Strong,
}

impl LearningStrength {
    fn from_effective_frequency(frequency: u32) -> Option<Self> {
        match frequency {
            0 => None,
            1 => Some(Self::Weak),
            2 => Some(Self::Medium),
            _ => Some(Self::Strong),
        }
    }

    /// Highest zero-based base-candidate index this strength may select.
    ///
    /// Exact context has the previous grammatical connection and the learned
    /// candidate's right connection, so repeated evidence can eventually win.
    /// General learning deliberately remains bounded: it must never transplant
    /// a far-down candidate into an unrelated context solely on global history.
    const fn maximum_candidate_index(self, exact_context: bool) -> usize {
        match (exact_context, self) {
            (true, Self::Weak) => 1,
            (true, Self::Medium) => 3,
            (true, Self::Strong) => usize::MAX,
            (false, Self::Weak) => 0,
            (false, Self::Medium) => 2,
            (false, Self::Strong) => 5,
        }
    }
}

fn effective_learning_frequency(frequency: u32, last_seen_day: u32, day: u32) -> u32 {
    let half_lives = day.saturating_sub(last_seen_day) / LEARNING_HALF_LIFE_DAYS;
    frequency.checked_shr(half_lives).unwrap_or(0)
}

// A single confirmation can recover an ordinary Japanese spelling on the
// first page only with the original reading and both connection IDs. Short
// readings and isolated kanji have too many unrelated uses for this rule.
fn reusable_spelling(reading: &str, surface: &str) -> bool {
    reading.chars().nth(2).is_some()
        && reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
        && surface.chars().nth(1).is_some()
        && surface.chars().any(|c| matches!(c, '一'..='鿿'))
        && surface
            .chars()
            .all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー' | '一'..='鿿' | '々'))
}

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    occupied: bool,
    general: bool,
    left_context: u16,
    right_context: u16,
    reading_len: u16,
    surface_len: u16,
    reading_hash: u64,
    surface_hash: u64,
    frequency: u32,
    last_seen_day: u32,
    sequence: u64,
}

impl Slot {
    fn matches(self, key: LearningKey) -> bool {
        self.occupied
            && self.general == key.general
            && self.left_context == key.left_context
            && self.right_context == key.right_context
            && self.reading_hash == key.reading_hash
            && self.reading_len == key.reading_len
            && self.surface_hash == key.surface_hash
            && self.surface_len == key.surface_len
    }
}

struct Index {
    slots: Box<[Slot]>,
    len: usize,
}

impl core::fmt::Debug for Index {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Index").field("len", &self.len).finish()
    }
}

impl Index {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(SLOT_COUNT);
        slots.resize(SLOT_COUNT, Slot::default());
        Self {
            slots: slots.into_boxed_slice(),
            len: 0,
        }
    }

    fn bucket(key: LearningKey) -> usize {
        let mut hash = key.reading_hash.rotate_left(17) ^ key.surface_hash.rotate_right(11);
        hash ^= u64::from(key.left_context) << 32;
        hash ^= u64::from(key.right_context) << 48;
        hash ^= u64::from(key.general) << 63;
        hash ^= u64::from(key.reading_len) << 16 | u64::from(key.surface_len);
        hash ^= hash >> 33;
        hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
        hash ^= hash >> 33;
        (hash as usize) & (BUCKETS - 1)
    }

    fn learn(
        &mut self,
        left_context: u16,
        right_context: u16,
        reading: &str,
        surface: &str,
        day: u32,
        sequence: u64,
    ) {
        let Ok(reading_len) = u16::try_from(reading.len()) else {
            return;
        };
        let Ok(surface_len) = u16::try_from(surface.len()) else {
            return;
        };
        let reading_hash = text_hash(reading);
        let surface_hash = text_hash(surface);
        self.learn_key(
            false,
            left_context,
            right_context,
            reading_hash,
            reading_len,
            surface_hash,
            surface_len,
            day,
            sequence,
        );
        self.learn_key(
            true,
            0,
            0,
            reading_hash,
            reading_len,
            surface_hash,
            surface_len,
            day,
            sequence,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn learn_key(
        &mut self,
        general: bool,
        left_context: u16,
        right_context: u16,
        reading_hash: u64,
        reading_len: u16,
        surface_hash: u64,
        surface_len: u16,
        day: u32,
        sequence: u64,
    ) {
        let key = LearningKey {
            general,
            left_context,
            right_context,
            reading_hash,
            reading_len,
            surface_hash,
            surface_len,
        };
        let bucket = Self::bucket(key);
        let start = bucket * WAYS;
        let ways = &mut self.slots[start..start + WAYS];
        if let Some(slot) = ways.iter_mut().find(|slot| slot.matches(key)) {
            slot.frequency = slot.frequency.saturating_add(1);
            slot.last_seen_day = day;
            slot.sequence = sequence;
            return;
        }

        let target_index = ways
            .iter()
            .position(|slot| !slot.occupied)
            .unwrap_or_else(|| {
                ways.iter()
                    .enumerate()
                    .min_by_key(|(_, slot)| slot.sequence)
                    .map(|(index, _)| index)
                    .expect("every bucket has at least one way")
            });
        let target = &mut ways[target_index];
        if !target.occupied {
            self.len += 1;
        }
        *target = Slot {
            occupied: true,
            general,
            left_context,
            right_context,
            reading_len,
            surface_len,
            reading_hash,
            surface_hash,
            frequency: 1,
            last_seen_day: day,
            sequence,
        };
    }

    /// Forgets the exact-context evidence of one surface, which a correction
    /// in this context rejected (#305). General evidence is kept.
    fn remove_exact(
        &mut self,
        left_context: u16,
        right_context: u16,
        reading: &str,
        surface: &str,
    ) {
        let (Ok(reading_len), Ok(surface_len)) =
            (u16::try_from(reading.len()), u16::try_from(surface.len()))
        else {
            return;
        };
        let key = LearningKey {
            general: false,
            left_context,
            right_context,
            reading_hash: text_hash(reading),
            reading_len,
            surface_hash: text_hash(surface),
            surface_len,
        };
        let start = Self::bucket(key) * WAYS;
        if let Some(slot) = self.slots[start..start + WAYS]
            .iter_mut()
            .find(|slot| slot.matches(key))
        {
            *slot = Slot::default();
            self.len -= 1;
        }
    }

    /// Rank offered candidates using decayed evidence and strength bounds.
    ///
    /// When at least two distinct non-identity surfaces have positive exact
    /// evidence for this reading and left context (each with its own right ID),
    /// infer "latest conflicting exact choice wins" before the strength gate.
    /// This is not proof that the older spelling was wrong. The newest exact
    /// choice may exceed the usual index bound; competing general evidence
    /// must postdate it. Without that conflict, frequency and bounds are unchanged.
    ///
    /// When the user corrected a surface of this reading in this left context
    /// (#305), `rejections` holds its tombstone: that surface is skipped in
    /// both passes, and exact evidence newer than the context's latest
    /// tombstone wins like a conflict.
    /// Both passes probe only the candidates' fixed buckets, with constant local
    /// state and no additional allocation.
    fn preference<'a>(
        &self,
        reading: &str,
        left_context: u16,
        candidates: impl IntoIterator<Item = (&'a str, u16)> + Clone,
        day: u32,
        rejections: Option<&RejectionTable>,
    ) -> LearningPreference {
        self.select(
            reading,
            left_context,
            candidates,
            day,
            rejections,
            PreferenceScope::Ordinary,
        )
    }

    fn select<'a>(
        &self,
        reading: &str,
        left_context: u16,
        candidates: impl IntoIterator<Item = (&'a str, u16)> + Clone,
        day: u32,
        rejections: Option<&RejectionTable>,
        scope: PreferenceScope,
    ) -> LearningPreference {
        let Ok(reading_len) = u16::try_from(reading.len()) else {
            return LearningPreference {
                exact: None,
                general: None,
            };
        };
        let reading_hash = text_hash(reading);
        let gate = rejections.and_then(|table| table.gate(reading_hash, reading_len, left_context));
        let exact = self.best_candidate(
            PreferenceQuery {
                general: false,
                left_context,
                reading_hash,
                reading_len,
                day,
                exact: true,
                scope,
            },
            reading,
            candidates.clone(),
            None,
            gate,
        );
        let general = self.best_candidate(
            PreferenceQuery {
                general: true,
                left_context: 0,
                reading_hash,
                reading_len,
                day,
                exact: false,
                scope: PreferenceScope::Ordinary,
            },
            reading,
            candidates,
            exact.exact_conflict,
            gate,
        );
        LearningPreference {
            exact: exact.candidate_index,
            general: general.candidate_index,
        }
    }

    fn best_candidate<'a>(
        &self,
        query: PreferenceQuery,
        reading: &str,
        candidates: impl IntoIterator<Item = (&'a str, u16)>,
        superseding_exact: Option<(&str, u64)>,
        gate: Option<RejectionGate<'_>>,
    ) -> PreferenceSelection<'a> {
        let mut best = None::<(usize, u64, u64)>;
        let mut latest_exact = None::<(usize, &'a str, u64)>;
        let mut exact_conflict = false;
        let mut skipped_identity = 0u64;
        for (candidate_index, (surface, right_context)) in candidates.into_iter().enumerate() {
            if surface == reading
                && !(query.scope == PreferenceScope::PromotedKana
                    && candidate_index == 0
                    && right_context != 0)
            {
                skipped_identity = skipped_identity.saturating_add(1);
                continue;
            }
            let Ok(surface_len) = u16::try_from(surface.len()) else {
                continue;
            };
            let surface_hash = text_hash(surface);
            // A surface the user corrected away in this context is neither
            // ranked nor counted as a competing exact spelling (#305).
            if gate.is_some_and(|gate| gate.rejects(surface_hash, surface_len)) {
                continue;
            }
            let key = LearningKey {
                general: query.general,
                left_context: query.left_context,
                right_context: if query.general { 0 } else { right_context },
                reading_hash: query.reading_hash,
                reading_len: query.reading_len,
                surface_hash,
                surface_len,
            };
            let bucket = Self::bucket(key);
            let start = bucket * WAYS;
            let Some(slot) = self.slots[start..start + WAYS]
                .iter()
                .find(|slot| slot.matches(key))
            else {
                continue;
            };
            let effective_frequency =
                effective_learning_frequency(slot.frequency, slot.last_seen_day, query.day);
            let Some(strength) = LearningStrength::from_effective_frequency(effective_frequency)
            else {
                continue;
            };
            // Detect conflict before the index gate. Different right IDs for
            // the same surface are not competing spellings.
            if query.exact {
                if let Some((_, previous_surface, _)) = latest_exact {
                    exact_conflict |= surface != previous_surface;
                }
                if latest_exact.is_none_or(|(_, _, sequence)| slot.sequence > sequence) {
                    latest_exact = Some((candidate_index, surface, slot.sequence));
                }
            }
            if query.general
                && superseding_exact.is_some_and(|(exact_surface, exact_sequence)| {
                    surface != exact_surface && slot.sequence <= exact_sequence
                })
            {
                continue;
            }
            if candidate_index > strength.maximum_candidate_index(query.exact)
                && !(query.scope != PreferenceScope::Ordinary
                    && candidate_index < CANDIDATE_PAGE_SIZE
                    && query.day.saturating_sub(slot.last_seen_day) < LEARNING_HALF_LIFE_DAYS
                    && reusable_spelling(reading, surface))
            {
                continue;
            }

            // Outside the exact-conflict exception, frequency (after decay)
            // wins before recency. A repeated choice is stronger evidence;
            // sequence makes the latest choice deterministic when tied.
            let ranked = (
                candidate_index,
                u64::from(effective_frequency),
                slot.sequence,
            );
            if best.is_none_or(|(_, best_score, best_sequence)| {
                (u64::from(effective_frequency), slot.sequence) > (best_score, best_sequence)
            }) {
                best = Some(ranked);
            }
        }
        // Exact evidence newer than the context's latest tombstone is the
        // choice the user made after a correction, so like a conflict it is
        // not held back by the strength bound (#305).
        let chosen_after_rejection = gate.is_some_and(|gate| {
            latest_exact.is_some_and(|(_, _, sequence)| sequence > gate.marker())
        });
        let selection = match latest_exact.filter(|_| exact_conflict || chosen_after_rejection) {
            Some((candidate_index, surface, sequence)) => PreferenceSelection {
                candidate_index: Some(candidate_index),
                exact_conflict: Some((surface, sequence)),
            },
            None => PreferenceSelection {
                candidate_index: best.map(|(index, _, _)| index),
                exact_conflict: None,
            },
        };
        debug_trace::emit(sakura_ipc::debug_trace::TraceEvent {
            component: "engine",
            instance: 0,
            event: "identity_pref",
            decision: if query.exact { "exact" } else { "general" },
            k0: skipped_identity,
            k1: selection
                .candidate_index
                .map(|index| index as u64 + 1)
                .unwrap_or(0),
            k2: u64::from(query.left_context),
            k3: u64::from(query.general),
        });
        selection
    }
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    occupied: bool,
    reading: FixedStr<MAX_HISTORY_TEXT_BYTES>,
    surface: FixedStr<MAX_HISTORY_TEXT_BYTES>,
    right_context: u16,
    frequency: u32,
    last_seen_day: u32,
    sequence: u64,
}

impl Default for HistoryEntry {
    fn default() -> Self {
        Self {
            occupied: false,
            reading: FixedStr::new(),
            surface: FixedStr::new(),
            right_context: 0,
            frequency: 0,
            last_seen_day: 0,
            sequence: 0,
        }
    }
}

#[derive(Debug)]
struct PredictionHistory {
    entries: Box<[HistoryEntry]>,
}

impl PredictionHistory {
    fn new() -> Self {
        let mut entries = Vec::with_capacity(MAX_PREDICTION_HISTORY_ENTRIES);
        entries.resize_with(MAX_PREDICTION_HISTORY_ENTRIES, HistoryEntry::default);
        Self {
            entries: entries.into_boxed_slice(),
        }
    }

    fn learn(&mut self, reading: &str, surface: &str, right_context: u16, day: u32, sequence: u64) {
        if reading.is_empty()
            || surface.is_empty()
            || reading.len() > MAX_HISTORY_TEXT_BYTES
            || surface.len() > MAX_HISTORY_TEXT_BYTES
        {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.occupied && entry.reading.as_str() == reading && entry.surface.as_str() == surface
        }) {
            entry.right_context = right_context;
            entry.frequency = entry.frequency.saturating_add(1);
            entry.last_seen_day = day;
            entry.sequence = sequence;
            return;
        }

        let target = self
            .entries
            .iter_mut()
            .min_by_key(|entry| (entry.occupied, entry.sequence))
            .expect("history prediction window is non-empty");
        target.reading.clear();
        target.surface.clear();
        let _ = target.reading.push_str(reading);
        let _ = target.surface.push_str(surface);
        target.occupied = true;
        target.right_context = right_context;
        target.frequency = 1;
        target.last_seen_day = day;
        target.sequence = sequence;
    }

    fn visit(
        &self,
        prefix: &str,
        day: u32,
        newest_sequence: u64,
        mut visit: impl FnMut(&str, &str, u16, i64) -> bool,
    ) {
        const MAX_MATCHES: usize = 9;
        let mut matches = [(i64::MAX, usize::MAX); MAX_MATCHES];
        for (index, entry) in self.entries.iter().enumerate() {
            if !entry.occupied || !entry.reading.as_str().starts_with(prefix) {
                continue;
            }
            let half_lives = day.saturating_sub(entry.last_seen_day) / 30;
            let decayed = entry.frequency.checked_shr(half_lives.min(31)).unwrap_or(0);
            let recency = newest_sequence.saturating_sub(entry.sequence).min(1_000) as i64;
            let score = recency.saturating_sub(i64::from(decayed).saturating_mul(100));
            let mut at = MAX_MATCHES - 1;
            if matches[at].0 <= score {
                continue;
            }
            matches[at] = (score, index);
            while at > 0 && matches[at] < matches[at - 1] {
                matches.swap(at, at - 1);
                at -= 1;
            }
        }
        for (score, index) in matches {
            let Some(entry) = self.entries.get(index) else {
                break;
            };
            if !visit(
                entry.reading.as_str(),
                entry.surface.as_str(),
                entry.right_context,
                score,
            ) {
                break;
            }
        }
    }

    fn for_each(&self, mut visit: impl FnMut(&str, &str)) {
        for entry in self.entries.iter() {
            if entry.occupied {
                visit(entry.reading.as_str(), entry.surface.as_str());
            }
        }
    }
}

/// What applying a staged record does with its own commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedKind {
    /// The commit is learned.
    Learn,
    /// The commit is not learning evidence (a mechanical kana transform, a
    /// raw repair); only its correction's rejections are recorded (#305).
    RejectOnly,
}

/// Surfaces of the same reading that a staged commit replaced after the user
/// erased them (#305), each with the right ID it was committed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedCorrection {
    /// Left context of the first erased commit.
    origin_left: u16,
    rejected: Vec<(Box<str>, u16)>,
}

impl StagedCorrection {
    pub(crate) fn new<'a>(
        origin_left: u16,
        rejected: impl IntoIterator<Item = (&'a str, u16)>,
    ) -> Self {
        Self {
            origin_left,
            rejected: rejected
                .into_iter()
                .map(|(surface, right_context)| (surface.into(), right_context))
                .collect(),
        }
    }
}

/// One commit whose learning waits until the user's next action shows whether
/// the commit survived (#275). It is invisible to ranking and the log.
#[derive(Debug)]
struct StagedCommit {
    owner: u64,
    kind: StagedKind,
    reading: Box<str>,
    surface: Box<str>,
    left_context: u16,
    right_context: u16,
    /// Applied together with the commit, so a correction counts only when
    /// the corrected commit survives (#305).
    correction: Option<StagedCorrection>,
    /// The owner asked the host to undo this commit and is waiting for the
    /// outcome (#277); only the owner can settle the record then.
    awaiting_undo: bool,
}

impl StagedCommit {
    /// Strips the forgotten pair from the record: it must be neither learned
    /// nor rejected later. `false` when nothing is left to apply.
    fn forget(&mut self, reading: &str, surface: &str) -> bool {
        if *self.reading != *reading {
            return true;
        }
        if let Some(correction) = &mut self.correction {
            correction
                .rejected
                .retain(|(rejected, _)| **rejected != *surface);
            if correction.rejected.is_empty() {
                self.correction = None;
            }
        }
        if *self.surface == *surface {
            self.kind = StagedKind::RejectOnly;
        }
        self.kind == StagedKind::Learn || self.correction.is_some()
    }
}

#[derive(Debug)]
struct State {
    index: Index,
    prediction_history: PredictionHistory,
    /// Readings for which the user rejected automatic repair by resizing
    /// segments. Durable via CRC-framed suppress markers in the learning log.
    repair_suppress: HashSet<u64>,
    /// Surfaces the user corrected away, per reading and left context (#305).
    rejections: RejectionTable,
    log: LearningLog,
    path: Option<PathBuf>,
    sequence: u64,
    /// At most one record per owner, oldest first.
    staged: Vec<StagedCommit>,
}

impl State {
    /// Applies one learned commit to ranking and the log; `false` when the
    /// log append failed and the commit lives only in memory.
    fn learn(
        &mut self,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        day: u32,
    ) -> bool {
        self.sequence = self.sequence.saturating_add(1);
        let sequence = self.sequence;
        self.index
            .learn(left_context, right_context, reading, surface, day, sequence);
        reinstate(&mut self.rejections, reading, surface, left_context);
        self.prediction_history
            .learn(reading, surface, right_context, day, sequence);
        self.log
            .append(reading, surface, left_context, right_context, day)
            .is_ok()
    }

    /// Records that the user corrected `surface` of `reading` away in
    /// `left_context` (#305); `false` when the log append failed and the
    /// rejection lives only in memory. A pair the log could not replay
    /// exactly is not applied at all.
    fn reject(
        &mut self,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        day: u32,
    ) -> bool {
        if !rejection_is_recordable(reading, surface) {
            return true;
        }
        self.sequence = self.sequence.saturating_add(1);
        apply_rejection(
            &mut self.index,
            &mut self.rejections,
            reading,
            surface,
            left_context,
            right_context,
            self.sequence,
        );
        self.log
            .append_rejection(reading, surface, left_context, right_context, day)
            .is_ok()
    }

    fn take_staged(&mut self, owner: u64) -> Option<StagedCommit> {
        let index = self
            .staged
            .iter()
            .position(|staged| staged.owner == owner)?;
        Some(self.staged.remove(index))
    }
}

/// A choice of `surface` in `left_context` ends its tombstone there; the
/// context's marker stays, so the choice still outranks the strength bound.
fn reinstate(rejections: &mut RejectionTable, reading: &str, surface: &str, left_context: u16) {
    if let Some(key) = RejectionKey::of(reading, left_context, surface) {
        rejections.reinstate(key);
    }
}

/// The one rejection step shared by live learning and log replay, so both
/// reach the same ranking state (#305).
fn apply_rejection(
    index: &mut Index,
    rejections: &mut RejectionTable,
    reading: &str,
    surface: &str,
    left_context: u16,
    right_context: u16,
    sequence: u64,
) {
    index.remove_exact(left_context, right_context, reading, surface);
    if let Some(key) = RejectionKey::of(reading, left_context, surface) {
        rejections.reject(key, sequence);
    }
}

struct PreparedLearning {
    index: Index,
    prediction_history: PredictionHistory,
    repair_suppress: HashSet<u64>,
    rejections: RejectionTable,
    sequence: u64,
}

fn prepare_learning(events: ReplayView<'_>) -> PreparedLearning {
    let mut prepared = PreparedLearning {
        index: Index::new(),
        prediction_history: PredictionHistory::new(),
        repair_suppress: HashSet::new(),
        rejections: RejectionTable::new(),
        sequence: 0,
    };
    for event in events {
        prepared.sequence = prepared.sequence.saturating_add(1);
        match event {
            ReplayEvent::Commit {
                day,
                left_context,
                right_context,
                reading,
                surface,
            } => {
                prepared.index.learn(
                    left_context,
                    right_context,
                    reading,
                    surface,
                    day,
                    prepared.sequence,
                );
                reinstate(&mut prepared.rejections, reading, surface, left_context);
                prepared.prediction_history.learn(
                    reading,
                    surface,
                    right_context,
                    day,
                    prepared.sequence,
                );
            }
            ReplayEvent::RepairSuppress { reading, .. } => {
                prepared.repair_suppress.insert(text_hash(reading));
            }
            ReplayEvent::Reject {
                left_context,
                right_context,
                reading,
                surface,
                ..
            } => apply_rejection(
                &mut prepared.index,
                &mut prepared.rejections,
                reading,
                surface,
                left_context,
                right_context,
                prepared.sequence,
            ),
        }
    }
    prepared
}

/// Process-shared learning index and log writer.
#[derive(Debug)]
pub struct LearningService {
    state: Mutex<State>,
    /// Changes after every in-memory ranking mutation. Pipe dispatchers use
    /// this process-wide epoch to invalidate suggestions cached by a different
    /// connection without putting a shared lock on the keystroke fast path.
    generation: AtomicU64,
    /// Successful explicit clears also invalidate session-local choices.
    /// Ordinary learning must leave those choices alone.
    clear_epoch: AtomicU64,
    /// Removing even one learned prediction revokes existing prediction
    /// pages. It does not clear the session-local conversion choice ring.
    forget_epoch: AtomicU64,
    /// Mirror of `State::staged.len()`, so the keys that settle a stage skip
    /// the shared lock when nothing is waiting.
    staged_commits: AtomicUsize,
    skipped_writes: AtomicU64,
    recovered_tail_bytes: AtomicU64,
    maintenance_failures: AtomicU64,
    /// The day an offline replay has reached (#305); 0 reads the clock.
    #[cfg(feature = "replay-eval")]
    replay_day: std::sync::atomic::AtomicU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceOutcome {
    Idle,
    Busy,
    Flushed,
    Compacted,
}

/// Terminal outcome of removing one learned prediction pair.
///
/// Only [`Self::Removed`] mutates durable or in-memory state. `Unavailable`
/// is the deliberate outcome for an in-memory service, which has no durable
/// source of truth to rewrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForgetPredictionOutcome {
    Removed,
    NotFound,
    Unavailable,
}

impl LearningService {
    /// Takes the store's mutex, recording how long the wait was.
    ///
    /// Every public entry point on this service goes through here so the wait
    /// is measured once, in one place, rather than at nine call sites that
    /// would drift apart. The measurement matters because the holder can be
    /// doing something very long — `compact_state` keeps the lock across a
    /// full log replay and rewrite — and a caller blocked behind that is
    /// indistinguishable, from the outside, from a conversion that was simply
    /// slow. #148 has to be able to tell those apart before it can attribute a
    /// stalled keystroke to anything.
    ///
    /// A poisoned mutex is recovered rather than propagated, which is what
    /// every call site here already did: the learned data behind it is a cache
    /// that can be rebuilt, and refusing to convert because an unrelated
    /// thread panicked would turn a degraded feature into a dead IME.
    fn lock_state(&self) -> MutexGuard<'_, State> {
        let started = Instant::now();
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        timing::observe(EngineTimingSite::LearningLockWait, started.elapsed());
        guard
    }

    pub fn memory() -> Self {
        Self {
            state: Mutex::new(State {
                index: Index::new(),
                prediction_history: PredictionHistory::new(),
                repair_suppress: HashSet::new(),
                rejections: RejectionTable::new(),
                log: LearningLog::memory(),
                path: None,
                sequence: 0,
                staged: Vec::new(),
            }),
            generation: AtomicU64::new(0),
            clear_epoch: AtomicU64::new(0),
            forget_epoch: AtomicU64::new(0),
            staged_commits: AtomicUsize::new(0),
            skipped_writes: AtomicU64::new(0),
            recovered_tail_bytes: AtomicU64::new(0),
            maintenance_failures: AtomicU64::new(0),
            #[cfg(feature = "replay-eval")]
            replay_day: std::sync::atomic::AtomicU32::new(0),
        }
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let (log, prepared, receipt) =
            LearningLog::open(path, prepare_learning).map_err(|error| error.source)?;
        Ok(Self {
            state: Mutex::new(State {
                index: prepared.index,
                prediction_history: prepared.prediction_history,
                repair_suppress: prepared.repair_suppress,
                rejections: prepared.rejections,
                log,
                path: Some(path.to_owned()),
                sequence: prepared.sequence,
                staged: Vec::new(),
            }),
            generation: AtomicU64::new(0),
            clear_epoch: AtomicU64::new(0),
            forget_epoch: AtomicU64::new(0),
            staged_commits: AtomicUsize::new(0),
            skipped_writes: AtomicU64::new(0),
            recovered_tail_bytes: AtomicU64::new(receipt.recovered_tail_bytes),
            maintenance_failures: AtomicU64::new(receipt.maintenance_failure_delta),
            #[cfg(feature = "replay-eval")]
            replay_day: std::sync::atomic::AtomicU32::new(0),
        })
    }

    /// The day learning is recorded and decayed at: the clock, or the day an
    /// offline replay has reached.
    fn today(&self) -> u32 {
        #[cfg(feature = "replay-eval")]
        {
            let day = self.replay_day.load(Ordering::Acquire);
            if day != 0 {
                return day;
            }
        }
        unix_day()
    }

    /// Moves an offline replay to `day` (#305); 0 returns to the clock.
    #[cfg(feature = "replay-eval")]
    pub(crate) fn set_replay_day(&self, day: u32) {
        self.replay_day.store(day, Ordering::Release);
    }

    /// Applies one exported tombstone directly, as replaying the log would.
    #[cfg(feature = "replay-eval")]
    pub(crate) fn replay_rejection(
        &self,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
    ) {
        let mut state = self.lock_state();
        if !state.reject(reading, surface, left_context, right_context, self.today()) {
            self.skipped_writes.fetch_add(1, Ordering::Relaxed);
        }
        drop(state);
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn learn(&self, reading: &str, surface: &str, left_context: u16, right_context: u16) {
        if reading.is_empty() || surface.is_empty() {
            return;
        }
        let mut state = self.lock_state();
        self.learn_locked(&mut state, reading, surface, left_context, right_context);
        drop(state);
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn learn_locked(
        &self,
        state: &mut State,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
    ) {
        if !state.learn(reading, surface, left_context, right_context, self.today()) {
            self.skipped_writes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Applies one staged record whole. Rejections come first, so the
    /// commit learned after them is newer than their tombstones (#305).
    fn learn_staged(&self, state: &mut State, staged: &StagedCommit) {
        if let Some(correction) = &staged.correction {
            for (surface, right_context) in &correction.rejected {
                if !state.reject(
                    &staged.reading,
                    surface,
                    correction.origin_left,
                    *right_context,
                    self.today(),
                ) {
                    self.skipped_writes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if staged.kind == StagedKind::RejectOnly {
            return;
        }
        self.learn_locked(
            state,
            &staged.reading,
            &staged.surface,
            staged.left_context,
            staged.right_context,
        );
        // Retyping moved the caret's left context; the choice also belongs
        // where the rejected commit was made.
        if let Some(origin_left) = staged
            .correction
            .as_ref()
            .map(|correction| correction.origin_left)
            .filter(|origin_left| *origin_left != staged.left_context)
        {
            self.learn_locked(
                state,
                &staged.reading,
                &staged.surface,
                origin_left,
                staged.right_context,
            );
        }
    }

    /// Holds one commit's learning until the owner's next action shows
    /// whether the user kept it (#275). A commit erased or undone right away
    /// is not evidence of preference, and learning it would let the wrong
    /// surface keep winning the next conversion.
    ///
    /// A newer commit from the same owner proves the previous one survived,
    /// so that record is learned first. `owner` is a process-unique session
    /// identity; the record stays invisible to ranking until it is confirmed.
    /// A `correction` (#305) is applied with the commit, never without it.
    pub(crate) fn stage(
        &self,
        owner: u64,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        correction: Option<StagedCorrection>,
    ) {
        self.stage_record(
            owner,
            StagedKind::Learn,
            reading,
            surface,
            left_context,
            right_context,
            correction,
        );
    }

    /// Stages a commit that is not learning evidence but corrected earlier
    /// commits (#305): only the rejections are recorded once it survives.
    /// The owner's previous record is learned, as `confirm_staged` would.
    pub(crate) fn stage_reject_only(
        &self,
        owner: u64,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        correction: StagedCorrection,
    ) {
        self.stage_record(
            owner,
            StagedKind::RejectOnly,
            reading,
            surface,
            left_context,
            right_context,
            Some(correction),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_record(
        &self,
        owner: u64,
        kind: StagedKind,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        correction: Option<StagedCorrection>,
    ) {
        let mut state = self.lock_state();
        let mut learned = false;
        if let Some(previous) = state.take_staged(owner) {
            self.learn_staged(&mut state, &previous);
            learned = true;
        }
        if !reading.is_empty() && !surface.is_empty() {
            if state.staged.len() >= MAX_STAGED_COMMITS {
                // The host may already have deleted a commit awaiting its undo
                // outcome, so it is never evicted into learning. Were only
                // such records left, the oldest is dropped as an unknown
                // outcome would drop it.
                match state.staged.iter().position(|staged| !staged.awaiting_undo) {
                    Some(index) => {
                        let oldest = state.staged.remove(index);
                        self.learn_staged(&mut state, &oldest);
                        learned = true;
                    }
                    None => {
                        state.staged.remove(0);
                    }
                }
            }
            state.staged.push(StagedCommit {
                owner,
                kind,
                reading: reading.into(),
                surface: surface.into(),
                left_context,
                right_context,
                correction,
                awaiting_undo: false,
            });
        }
        self.staged_commits
            .store(state.staged.len(), Ordering::Release);
        drop(state);
        if learned {
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Learns the owner's staged commit, if any: the user's next action kept
    /// it in the document.
    pub(crate) fn confirm_staged(&self, owner: u64) {
        if self.staged_commits.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut state = self.lock_state();
        let Some(staged) = state.take_staged(owner) else {
            return;
        };
        self.learn_staged(&mut state, &staged);
        self.staged_commits
            .store(state.staged.len(), Ordering::Release);
        drop(state);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Drops the owner's staged commit without learning it: the user erased
    /// or undid the commit before doing anything else.
    pub(crate) fn discard_staged(&self, owner: u64) {
        if self.staged_commits.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut state = self.lock_state();
        if state.take_staged(owner).is_some() {
            self.staged_commits
                .store(state.staged.len(), Ordering::Release);
        }
    }

    /// Marks the owner's staged commit as awaiting the host's undo outcome
    /// (#277). The host may delete the commit at any moment until the outcome
    /// arrives, so bulk confirmation and eviction leave the record alone. The
    /// owner's own requests are refused while its undo is pending, so only
    /// [`Self::discard_staged`] or [`Self::release_staged`] settles it.
    pub(crate) fn hold_staged(&self, owner: u64) {
        self.set_awaiting_undo(owner, true);
    }

    /// Returns a held commit to an ordinary staged record: the host rejected
    /// the undo, so the commit is still in the document and the owner's next
    /// action decides it as before (#277).
    pub(crate) fn release_staged(&self, owner: u64) {
        self.set_awaiting_undo(owner, false);
    }

    fn set_awaiting_undo(&self, owner: u64, awaiting_undo: bool) {
        if self.staged_commits.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut state = self.lock_state();
        if let Some(staged) = state.staged.iter_mut().find(|staged| staged.owner == owner) {
            staged.awaiting_undo = awaiting_undo;
        }
    }

    /// Learns every staged commit except those awaiting an undo outcome. A
    /// conversion is about to rank candidates, so commits that survived until
    /// now, in any session, must count; a commit the host may be deleting
    /// right now has not survived yet (#277).
    pub(crate) fn confirm_all_staged(&self) {
        if self.staged_commits.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut state = self.lock_state();
        let (held, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut state.staged)
            .into_iter()
            .partition(|staged| staged.awaiting_undo);
        state.staged = held;
        for commit in &kept {
            self.learn_staged(&mut state, commit);
        }
        self.staged_commits
            .store(state.staged.len(), Ordering::Release);
        drop(state);
        if !kept.is_empty() {
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Process-wide personalization epoch used for lock-free cache coherence.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn clear_epoch(&self) -> u64 {
        self.clear_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn forget_epoch(&self) -> u64 {
        self.forget_epoch.load(Ordering::Acquire)
    }

    pub fn preference<'a>(
        &self,
        reading: &str,
        left_context: u16,
        candidates: impl IntoIterator<Item = (&'a str, u16)> + Clone,
    ) -> LearningPreference {
        let state = self.lock_state();
        state.index.preference(
            reading,
            left_context,
            candidates,
            self.today(),
            Some(&state.rejections),
        )
    }

    pub(crate) fn first_space_preference<'a>(
        &self,
        reading: &str,
        left_context: u16,
        candidates: impl IntoIterator<Item = (&'a str, u16)> + Clone,
        promote_kana: bool,
    ) -> LearningPreference {
        let state = self.lock_state();
        state.index.select(
            reading,
            left_context,
            candidates,
            self.today(),
            Some(&state.rejections),
            if promote_kana {
                PreferenceScope::PromotedKana
            } else {
                PreferenceScope::FirstSpace
            },
        )
    }

    /// Whether a tombstone of `surface` holds for `reading` in `left_context`
    /// (#305), or `None` when no tombstone of that context survives at all.
    #[cfg(test)]
    pub(crate) fn test_rejection(
        &self,
        reading: &str,
        left_context: u16,
        surface: &str,
    ) -> Option<bool> {
        let state = self.lock_state();
        let gate = state.rejections.gate(
            text_hash(reading),
            u16::try_from(reading.len()).ok()?,
            left_context,
        )?;
        Some(gate.rejects(text_hash(surface), u16::try_from(surface.len()).ok()?))
    }

    /// Remembers that the user rejected automatic repair for this exact reading
    /// by resizing segments. Future conversions of the same reading skip repair.
    pub fn suppress_repair_reading(&self, reading: &str) {
        if reading.is_empty() {
            return;
        }
        let day = self.today();
        let mut state = self.lock_state();
        let hash = text_hash(reading);
        if !state.repair_suppress.insert(hash) {
            return;
        }
        if state.log.append_repair_suppress(reading, day).is_err() {
            self.skipped_writes.fetch_add(1, Ordering::Relaxed);
        }
        drop(state);
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn is_repair_suppressed(&self, reading: &str) -> bool {
        if reading.is_empty() {
            return false;
        }
        let state = self.lock_state();
        state.repair_suppress.contains(&text_hash(reading))
    }

    /// Collects dictionary readings suggested by commit history for a typed
    /// typo. Only an already-known repair variant is used here; reverse
    /// dictionary lookup is deliberately not performed on the synchronous key
    /// path.
    pub fn collect_commit_repair_readings(
        &self,
        typed: &str,
        support: sakura_core::InputSupport,
    ) -> Vec<FixedStr<MAX_PREEDIT_BYTES>> {
        let mut out = Vec::new();
        if !support.is_active() || !support.commit_based || typed.is_empty() {
            return out;
        }
        let variants =
            sakura_core::collect_repair_variants(typed, support, sakura_core::MAX_REPAIR_VARIANTS);
        if variants.is_empty() {
            // A normal reading has no plausible typo-repair target. In
            // particular, do not reverse-convert every exact history entry
            // on the synchronous Space path just to discover that it maps
            // back to the same reading. That lookup can exceed the TSF
            // keystroke budget even though ordinary conversion is cheap.
            return out;
        }
        let state = self.lock_state();
        state.prediction_history.for_each(|reading, _surface| {
            if out.len() >= 8 {
                return;
            }
            if variants
                .iter()
                // A prior commit is evidence for named input rules, not for
                // broad edit-distance guesses. Otherwise merely committing
                // "い" makes "う" -> "い" a history-authorized repair.
                .any(|variant| {
                    variant.kind == sakura_core::RepairKind::Rule
                        && variant.repaired.as_str() == reading
                })
                && !out.iter().any(|existing| existing.as_str() == reading)
            {
                let mut text = FixedStr::new();
                if text.push_str(reading).is_ok() {
                    out.push(text);
                }
            }
        });
        out
    }

    pub(crate) fn visit_prediction_history(
        &self,
        prefix: &str,
        visit: impl FnMut(&str, &str, u16, i64) -> bool,
    ) {
        let state = self.lock_state();
        state
            .prediction_history
            .visit(prefix, self.today(), state.sequence, visit);
    }

    /// Durably forgets every learned event for the exact `(reading, surface)`
    /// pair. This is an explicit, infrequent command, so it may rewrite the
    /// bounded log in O(N); ordinary learning and prediction lookup remain
    /// O(1). The old log and live indexes remain authoritative until the
    /// filtered replacement has been published with its append owner ready.
    pub(crate) fn forget_prediction_exact(
        &self,
        reading: &str,
        surface: &str,
    ) -> io::Result<ForgetPredictionOutcome> {
        if reading.is_empty() || surface.is_empty() {
            return Ok(ForgetPredictionOutcome::NotFound);
        }
        let mut state = self.lock_state();
        // A staged copy of the pair would bring it back once confirmed, and a
        // staged correction would reject it again (#305).
        state
            .staged
            .retain_mut(|staged| staged.forget(reading, surface));
        self.staged_commits
            .store(state.staged.len(), Ordering::Release);
        let transaction = {
            let State {
                index,
                prediction_history,
                repair_suppress,
                rejections,
                log,
                sequence,
                ..
            } = &mut *state;
            log.forget_exact(reading, surface, prepare_learning, |prepared| {
                *index = prepared.index;
                *prediction_history = prepared.prediction_history;
                *repair_suppress = prepared.repair_suppress;
                *rejections = prepared.rejections;
                *sequence = prepared.sequence;
            })
        };
        match transaction {
            Ok((outcome, receipt)) => {
                self.apply_receipt(receipt);
                match outcome {
                    LogForget::NotFound => Ok(ForgetPredictionOutcome::NotFound),
                    LogForget::Unavailable => Ok(ForgetPredictionOutcome::Unavailable),
                    LogForget::Removed { removed: _ } => {
                        self.forget_epoch.fetch_add(1, Ordering::Release);
                        self.generation.fetch_add(1, Ordering::Release);
                        Ok(ForgetPredictionOutcome::Removed)
                    }
                }
            }
            Err(error) => {
                let receipt = error.receipt;
                let source = error.source;
                self.apply_receipt(receipt);
                Err(source)
            }
        }
    }

    fn apply_receipt(&self, receipt: OperationReceipt) {
        self.recovered_tail_bytes
            .fetch_add(receipt.recovered_tail_bytes, Ordering::Relaxed);
        self.maintenance_failures
            .fetch_add(receipt.maintenance_failure_delta, Ordering::Relaxed);
    }

    pub fn skipped_writes(&self) -> u64 {
        self.skipped_writes.load(Ordering::Relaxed)
    }

    pub fn recovered_tail_bytes(&self) -> u64 {
        self.recovered_tail_bytes.load(Ordering::Relaxed)
    }

    pub fn maintenance_failures(&self) -> u64 {
        self.maintenance_failures.load(Ordering::Relaxed)
    }

    /// Flushes pending records and compacts a large log. The non-blocking
    /// lock makes a busy commit/conversion the owner of the moment; the
    /// maintenance thread simply tries again on its next bounded interval.
    pub fn maintain(&self) -> io::Result<MaintenanceOutcome> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Ok(MaintenanceOutcome::Busy),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        match state.log.maintain(prepare_learning) {
            Ok((outcome, receipt)) => {
                self.apply_receipt(receipt);
                match outcome {
                    LogMaintenance::NotDue => Ok(MaintenanceOutcome::Idle),
                    LogMaintenance::Flushed => Ok(MaintenanceOutcome::Flushed),
                    LogMaintenance::Compacted(prepared) => {
                        state.index = prepared.index;
                        state.prediction_history = prepared.prediction_history;
                        state.repair_suppress = prepared.repair_suppress;
                        state.rejections = prepared.rejections;
                        state.sequence = prepared.sequence;
                        Ok(MaintenanceOutcome::Compacted)
                    }
                }
            }
            Err(error) => {
                let receipt = error.receipt;
                let source = error.source;
                self.apply_receipt(receipt);
                Err(source)
            }
        }
    }

    /// Clears both the live personalization indexes and their durable log
    /// under the same mutex used by commits and maintenance. A publish
    /// failure restores the old writer with the old log untouched. If the
    /// writer reopen fails after the empty log was published, the clear still
    /// took effect durably: the indexes are cleared with it, the log mirrors
    /// the disk with `file: None`, and the failure is reported through
    /// `maintenance_failures()` until `maintain` reopens the writer
    /// (#360 A4).
    pub fn clear(&self) -> io::Result<u64> {
        let mut state = self.lock_state();
        // A commit staged before the request must not repopulate the store
        // the user just asked to empty, whether or not the log clear succeeds.
        state.staged.clear();
        self.staged_commits.store(0, Ordering::Release);
        match state.log.clear(prepare_learning) {
            Ok((cleared_records, prepared, receipt)) => {
                self.apply_receipt(receipt);
                state.index = prepared.index;
                state.prediction_history = prepared.prediction_history;
                state.repair_suppress = prepared.repair_suppress;
                state.rejections = prepared.rejections;
                state.sequence = prepared.sequence;
                // Publish the reset before the general cache invalidation.
                self.clear_epoch.fetch_add(1, Ordering::Release);
                self.generation.fetch_add(1, Ordering::Release);
                Ok(cleared_records)
            }
            Err(error) => {
                let receipt = error.receipt;
                let source = error.source;
                self.apply_receipt(receipt);
                Err(source)
            }
        }
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.lock_state().path.clone()
    }
}

/// Owns the one periodic flush/compaction thread for a learning service.
#[derive(Debug)]
pub struct LearningMaintenance {
    stop: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl LearningMaintenance {
    pub fn start(service: Arc<LearningService>) -> io::Result<Self> {
        Self::start_with_interval(service, MAINTENANCE_INTERVAL)
    }

    fn start_with_interval(service: Arc<LearningService>, interval: Duration) -> io::Result<Self> {
        let (stop, stopped) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("sakura-learning-maintenance".to_owned())
            .spawn(move || maintenance_loop(&service, stopped, interval))?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) -> thread::Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> thread::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.try_send(());
        }
        match self.thread.take() {
            Some(thread) => thread.join(),
            None => Ok(()),
        }
    }
}

impl Drop for LearningMaintenance {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

fn maintenance_loop(service: &LearningService, stop: Receiver<()>, interval: Duration) {
    loop {
        match stop.recv_timeout(interval) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                // Orderly shutdown: every commit still staged survived to the
                // end of its session, so it is learned before the final flush.
                // One still awaiting its undo outcome is dropped, as an
                // unknown outcome would drop it (#277).
                service.confirm_all_staged();
                let _ = service.maintain();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                let _ = service.maintain();
            }
        }
    }
}

pub fn default_path() -> io::Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "LOCALAPPDATA is unavailable for the per-user learning store",
        )
    })?;
    Ok(PathBuf::from(local)
        .join("SakuraInput")
        .join("learning")
        .join("log.bin"))
}

/// Test-only cross-layer fault for the state where the old canonical log has
/// moved to recovery, publication observation fails, and immediate restoration
/// also fails. Keeping the precise sequence here prevents production callers
/// and sibling tests from depending on the internal publication fault queue.
#[cfg(test)]
pub(crate) struct ForgetPredictionDeepRecoveryFault {
    _scope: ForgetFaultScope,
}

#[cfg(test)]
impl ForgetPredictionDeepRecoveryFault {
    pub(crate) fn install() -> Self {
        Self {
            _scope: ForgetFaultScope::new(&[
                ForgetFaultPoint::PublishMovesOldToRecovery,
                ForgetFaultPoint::PublishObservation,
                ForgetFaultPoint::RecoveryRestore,
            ]),
        }
    }
}

/// Test-only cross-layer fault after the replacement rename is confirmed but
/// both publication and subsequent observation report errors.
#[cfg(all(test, feature = "dev-fixtures"))]
pub(crate) struct ForgetPredictionCommittedObservationFault {
    _scope: ForgetFaultScope,
}

#[cfg(all(test, feature = "dev-fixtures"))]
impl ForgetPredictionCommittedObservationFault {
    pub(crate) fn install() -> Self {
        Self {
            _scope: ForgetFaultScope::new(&[
                ForgetFaultPoint::PublishCommitsThenErrors,
                ForgetFaultPoint::PublishObservation,
            ]),
        }
    }
}

fn unix_day() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u32::try_from(elapsed.as_secs() / 86_400).unwrap_or(u32::MAX)
        })
}

#[cfg(test)]
fn compact_state(state: &mut State, target_bytes: usize, target_records: u64) -> io::Result<()> {
    let prepared = state
        .log
        .test_compact(target_bytes, target_records, prepare_learning)
        .map_err(|error| error.source)?;
    state.index = prepared.index;
    state.prediction_history = prepared.prediction_history;
    state.repair_suppress = prepared.repair_suppress;
    state.rejections = prepared.rejections;
    state.sequence = prepared.sequence;
    Ok(())
}

#[cfg(test)]
fn forget_temporary_path(path: &Path) -> PathBuf {
    path.with_extension("forget.tmp")
}

#[cfg(test)]
fn forget_recovery_path(path: &Path) -> PathBuf {
    path.with_extension("forget.recovery")
}

#[cfg(test)]
fn open_append(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;
        OpenOptions::new()
            .append(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        OpenOptions::new().append(true).open(path)
    }
}

#[cfg(test)]
#[path = "learning_tests.rs"]
mod tests;

#[path = "learning_rejection.rs"]
mod rejection;
