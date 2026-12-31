//! Per-editing-session state (DESIGN 5, DESIGN 7).
//!
//! One [`Session`] exists per TSF context the DLL has told the engine about
//! (roughly: per focused editable control), and a connection's whole set of
//! them lives in a [`SessionTable`]. Both are pure data plus the small
//! amount of pure logic needed to answer "what state is this session in" —
//! everything that decides what a *keystroke* does to that state lives one
//! layer up, in [`crate::dispatch`], which is what keeps this module
//! testable without a keymap, a romaji table, or a normalizer in scope.
//!
//! # M0 scope
//!
//! Phase 1 has no conversion (DESIGN's later phases add the dictionary and
//! candidate list): a session only ever accumulates a romaji-derived or
//! keyboard-layout kana reading and commits or discards it whole. That means the
//! [`sakura_core::keymap::State`] a session reports is always either
//! [`State::Idle`] or [`State::Composing`] — never `Converting` or
//! `Predicting` — which is deliberate, not a placeholder still to be wired
//! up: those two states do not exist yet because nothing produces them yet.
//!
//! `Mode::Katakana` and `Mode::HalfKatakana` are tracked here (a session can
//! be *in* either mode) but M0 has no glyph-level hiragana → katakana
//! transform anywhere in the workspace (`sakura_core` ships none), so a
//! session in either mode uses either the hiragana-only romaji FSM or the
//! configured direct-layout path. Callers should not read a session reporting
//! `Mode::Katakana` as a promise that its preedit text is katakana yet — see
//! `crate::dispatch`'s module docs for how the dispatcher handles this seam.

use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::candidate_projection::PredictionOrder;
use crate::correction::{Correction, CorrectionTrail};

use sakura_core::conversion::{
    ConversionInputClass, CrossCommitBridge, LiteralPolicy, RightContextId,
    MAX_CROSS_COMMIT_TAIL_BYTES, MAX_CROSS_COMMIT_TAIL_SURFACE_BYTES, MIN_CROSS_COMMIT_TAIL_CHARS,
};
use sakura_core::keymap::State;
use sakura_core::romaji;
use sakura_core::{
    resolve_context_preferences, AppProfile, ContextPreferences, ConversionMethod,
    ConversionSegment, InputMethod, InputSupport, Normalizer, Preferences, SegmentTransform,
    ShiftSpaceBehavior, SpaceWidth, SuggestAccept, UserDictionary,
};
use sakura_proto::types::CandidatePresentation;
use sakura_proto::{
    FixedStr, FixedVec, InputScope, Mode, SessionId, CANDIDATE_PAGE_SIZE, MAX_COMMIT_BYTES,
    MAX_PREEDIT_BYTES, MAX_SEGMENTS,
};

/// The most sessions one connection may have live at once.
///
/// A connection is one host application's TSF thread, so this is a per-app
/// bound: it is generous enough that no real application should ever hit it
/// (one session per focused field, and applications do not have hundreds of
/// simultaneously live editable controls), while still keeping the table's
/// footprint — `MAX_SESSIONS * size_of::<Session>()` — a compile-time
/// constant instead of an unbounded allocation a misbehaving or malicious
/// client could grow without limit.
pub const MAX_SESSIONS: usize = 64;

/// The capacity, in UTF-8 bytes, of [`Session::process_name`].
///
/// A host process name (DESIGN's per-app profile key) is a Win32 module file
/// name, not user text — real values are a few dozen bytes at most — so this
/// is sized generously and anything longer is truncated rather than
/// rejected (see [`Session::new`]): a session that cannot be identified
/// precisely is still far more useful than one `CreateSession` refuses to
/// create.
pub const MAX_PROCESS_NAME_BYTES: usize = 128;

/// The renderer owns a UI-only Pad surface.  Its process name is a host
/// identity, not an input scope, so the privacy boundary is fixed when the
/// session is created and cannot be relaxed by a later scope publication.
pub const SAKURA_RENDERER_PROCESS_NAME: &str = "sakura_renderer.exe";

/// Host-level privacy policy fixed at session creation.
///
/// `InputScope` describes the focused field and may legitimately transition
/// back to `Normal`.  This policy describes who owns the session instead and
/// therefore must not be recomputed from, or cleared by, scope transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPolicy {
    /// Ordinary application host. Existing scope-based privacy rules apply.
    Ordinary,
    /// Sakura renderer-owned UI, including Sakura Pad. Text may be converted
    /// locally but must not enter durable history/learning or an AI/network
    /// text path.
    PrivateRendererUi,
}

impl HostPolicy {
    /// Classifies an exact host executable basename. Windows process names are
    /// case-insensitive, while path components and suffixes are not accepted.
    pub fn from_process_name(process_name: &str) -> Self {
        if process_name.eq_ignore_ascii_case(SAKURA_RENDERER_PROCESS_NAME) {
            Self::PrivateRendererUi
        } else {
            Self::Ordinary
        }
    }

    pub const fn is_private_renderer_ui(self) -> bool {
        matches!(self, Self::PrivateRendererUi)
    }

    /// Whether a session may reach a durable personal-data sink.
    pub const fn allows_persistence(self) -> bool {
        matches!(self, Self::Ordinary)
    }

    /// Whether a session may use bounded local conversion/ranking workers.
    ///
    /// Prediction and long-conversion workers stay inside the local engine
    /// contract: the former ranks local dictionary data, and the latter sends
    /// only a bounded candidate snapshot to the local neural child. Neither
    /// is an AI/network text path, so Pad keeps these workers for normal IME
    /// quality.
    pub const fn allows_local_worker(self) -> bool {
        true
    }

    /// Whether a session may start, apply, or record AI text.
    pub const fn allows_ai_text(self) -> bool {
        matches!(self, Self::Ordinary)
    }
}

/// Volatile recency window described by DESIGN §5.8.
pub const COMMIT_CACHE_CAPACITY: usize = 8;
/// Source of [`Session::process_unique_id`]; it only ever counts up.
static NEXT_PROCESS_UNIQUE_ID: AtomicU64 = AtomicU64::new(1);
/// Admission state for raw-key provenance.  This is deliberately smaller than
/// a key log: it records only whether the current composition still proves an
/// append-only Romaji path.  Any edit or context ambiguity moves it to
/// `Suppressed` until the next composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RawProvenanceState {
    #[default]
    Unset,
    AppendOnly,
    /// After cancelling mixed input, the literal is still proven but the
    /// rejected structural correction must not be offered all over again.
    LiteralOnly,
    Suppressed,
}

/// The selected repair is kept separately from admission state so F6-F8 can
/// still transform the corrected reading after the raw-repair tier itself has
/// been invalidated. F9/F10 intentionally continue to use the original raw
/// keystrokes and do not consult this snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionRawRepairSelection {
    pub(crate) plan_id: u8,
    pub(crate) corrected: FixedStr<MAX_PREEDIT_BYTES>,
    pub(crate) segment_ends: [u16; MAX_SEGMENTS],
    pub(crate) segment_count: u8,
}

/// Extra rows belong only to the initial whole reading. Keep the underlying
/// segment selection so editing a boundary never reuses a display index.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SpaceRows {
    pub(crate) answers: std::sync::Arc<[String]>,
    pub(crate) insert_at: usize,
    pub(crate) local: i16,
}

impl std::fmt::Debug for SpaceRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpaceRows")
            .field("count", &self.answers.len())
            .finish()
    }
}

/// A whole-reading path may contain a bunsetsu that an isolated, bounded
/// search does not rediscover. Keep only those missing rows, packed into
/// the same byte budget as the original candidate. A zero end is vacant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct RetainedSegment {
    start: u16,
    end: u16,
    pub(crate) right_id: u16,
    pub(crate) it_words: u8,
    pub(crate) total_words: u8,
}

/// Raw repairs are rendered as a single whole-reading list. Only direct
/// paths use the per-segment lists. Sharing this storage keeps session
/// clones allocation-free and within the worker stack budget.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // Boxing would allocate on the input and Probe paths.
enum ConversionSnapshot {
    Repair(SessionRawRepairSelection),
    Segments {
        text: FixedStr<MAX_PREEDIT_BYTES>,
        rows: [RetainedSegment; MAX_SEGMENTS],
    },
}

/// Whether a host scope requires direct pass-through and a cleared personal
/// context. This predicate is shared by real scope publication, Probe's
/// throwaway transition, and the persistence guard.
pub(crate) const fn scope_is_sensitive(scope: InputScope) -> bool {
    matches!(
        scope,
        InputScope::Password | InputScope::Url | InputScope::Email | InputScope::Digits
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CommitCacheEntry {
    reading_hash: u64,
    reading_len: u16,
    surface_hash: u64,
    surface_len: u16,
    it_words: u8,
    total_words: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UndoRecord {
    reading: FixedStr<MAX_PREEDIT_BYTES>,
    raw_input: FixedStr<MAX_PREEDIT_BYTES>,
    shifted_ascii: bool,
    /// The exact committed surface that must be verified at the host caret
    /// before the frontend may delete it for undo.
    surface: FixedStr<MAX_COMMIT_BYTES>,
    previous_right_id: u16,
    previous_had_carry: bool,
    previous_ascii_space_latch: bool,
    /// A literal or repaired commit may have no recency entry to undo.
    cache_slot: Option<u8>,
    /// Carry state that was visible after the commit. It is retained so a
    /// host-side rejection can put the engine back at the exact pre-undo
    /// terminal state without spending the one undo record.
    post_commit_right_id: u16,
    post_commit_had_carry: bool,
}

impl Default for UndoRecord {
    fn default() -> Self {
        Self {
            reading: FixedStr::new(),
            raw_input: FixedStr::new(),
            shifted_ascii: false,
            surface: FixedStr::new(),
            previous_right_id: 0,
            previous_had_carry: false,
            previous_ascii_space_latch: false,
            cache_slot: None,
            post_commit_right_id: 0,
            post_commit_had_carry: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoSelection {
    Retype,
    Collocation,
}

/// Volatile lexical tail retained only until the next document-context
/// boundary. It is fixed-size so Probe can clone a session without allocating
/// or sharing mutable history with the live Apply path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionCrossCommitBridge {
    tail_reading: FixedStr<MAX_CROSS_COMMIT_TAIL_BYTES>,
    tail_surface: FixedStr<MAX_CROSS_COMMIT_TAIL_SURFACE_BYTES>,
    evidence: BridgeEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BridgeEvidence {
    Edge {
        prefix_right_id: u16,
        prefix_cost: i64,
    },
    // A noun and its particle have no single-edge cost. Only an exact
    // dictionary continuation can use them, never the lattice cost bridge.
    Collocation,
}

impl SessionCrossCommitBridge {
    pub(crate) fn new(
        tail_reading: &str,
        tail_surface: &str,
        prefix_right_id: u16,
        prefix_cost: i64,
    ) -> Option<Self> {
        if tail_reading.is_empty()
            || tail_surface.is_empty()
            || tail_reading.chars().count() < MIN_CROSS_COMMIT_TAIL_CHARS
            || prefix_cost < 0
            || prefix_cost == i64::MAX
        {
            return None;
        }
        let mut bridge = Self {
            tail_reading: FixedStr::new(),
            tail_surface: FixedStr::new(),
            evidence: BridgeEvidence::Edge {
                prefix_right_id,
                prefix_cost,
            },
        };
        bridge.tail_reading.push_str(tail_reading).ok()?;
        bridge.tail_surface.push_str(tail_surface).ok()?;
        Some(bridge)
    }

    // Particle classes of the pinned system dictionary, including 係助詞
    // and the adnominal の. No class by itself justifies changing a row.
    pub(crate) fn is_particle(right_id: u16) -> bool {
        matches!(right_id, 268..=433)
    }

    /// Keep at most one system-dictionary phrase in the existing slot.
    /// The particle may have been committed together with the noun or
    /// immediately after it. A particle by itself is never evidence.
    pub(crate) fn with_particle(
        reading: &str,
        surface: &str,
        particle: &str,
        right_id: u16,
    ) -> Option<Self> {
        if !Self::is_particle(right_id)
            || !matches!(particle.chars().next(), Some('ぁ'..='ゖ'))
            || particle.len() != 'あ'.len_utf8()
            || reading.is_empty()
            || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
            || !surface
                .chars()
                .any(|c| matches!(c, '一'..='鿿' | 'ァ'..='ヺ'))
        {
            return None;
        }
        let mut bridge = Self {
            tail_reading: FixedStr::new(),
            tail_surface: FixedStr::new(),
            evidence: BridgeEvidence::Collocation,
        };
        bridge.tail_reading.push_str(reading).ok()?;
        bridge.tail_reading.push_str(particle).ok()?;
        bridge.tail_surface.push_str(surface).ok()?;
        bridge.tail_surface.push_str(particle).ok()?;
        Some(bridge)
    }

    fn as_core(&self) -> Option<CrossCommitBridge<'_>> {
        let BridgeEvidence::Edge {
            prefix_right_id,
            prefix_cost,
        } = self.evidence
        else {
            return None;
        };
        Some(CrossCommitBridge {
            tail_reading: self.tail_reading.as_str(),
            tail_surface: self.tail_surface.as_str(),
            prefix_right_id: RightContextId::new(prefix_right_id),
            prefix_cost,
        })
    }
}

#[cfg(test)]
#[path = "continuation_session_tests.rs"]
mod continuation_session_tests;

/// Equality follows the identity of the immutable dictionary generation.
#[derive(Clone)]
struct PinnedUserDictionary(Arc<UserDictionary>);

impl std::fmt::Debug for PinnedUserDictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedUserDictionary")
            .finish_non_exhaustive()
    }
}

impl PartialEq for PinnedUserDictionary {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PinnedUserDictionary {}

/// One editing session's state: what mode it is in, what input scope the
/// focused field reported, and the composition (if any) in progress.
///
/// Cloning does fixed-size, allocation-free work, including sharing a live
/// conversion's dictionary. This lets [`crate::dispatch`] answer a `test_only`
/// key event by running the real logic against a clone and discarding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    continuation_active: bool,
    continuation_left: sakura_rerank_proto::continuation::Left,
    process_name: FixedStr<MAX_PROCESS_NAME_BYTES>,
    /// Fixed at creation from the exact host basename. Unlike `scope`, this
    /// value is never changed by `SetInputScope` or runtime preferences.
    host_policy: HostPolicy,
    /// The IME mode new keystrokes are interpreted under.
    pub(crate) mode: Mode,
    /// Effective width and punctuation policy for this session's visible rows.
    pub(crate) normalizer: Normalizer,
    /// A conversion's row numbers refer to its original normalized surfaces.
    /// Install the latest changed policy only when that conversion ends.
    deferred_normalizer: Option<Normalizer>,
    /// Space-key policy resolved once from the host profile.
    pub(crate) space_width: SpaceWidth,
    pub(crate) shift_space_behavior: ShiftSpaceBehavior,
    /// Ordinary kana input path resolved once from the host profile.
    pub(crate) input_method: InputMethod,
    /// Whether conversion may produce several bunsetsu segments.
    pub(crate) conversion_method: ConversionMethod,
    /// Prediction policy resolved once from the host profile.
    pub(crate) prediction_enabled: bool,
    pub(crate) suggest_accept: SuggestAccept,
    /// Whether conversion may carry the previous grammatical connection into
    /// the next segment. This is the bounded L1 associative-conversion switch.
    pub(crate) association_enabled: bool,
    /// ATOK-style input assistance resolved once from the host profile.
    pub(crate) input_support: InputSupport,
    /// The input scope of the field this session belongs to (DESIGN 9).
    pub(crate) scope: InputScope,
    /// `true` only after TSF has positively classified the scope. A default
    /// `Normal` value is not enough to permit developer-history persistence.
    pub(crate) scope_classified: bool,
    /// Stable identity used to correlate records across pipe connections.
    history_session_id: SessionId,
    /// Process-wide identity of this session, never reused. Pipe-local
    /// `SessionId`s repeat across dispatchers, so state shared between pipe
    /// workers, such as the staged learning record (#275), keys on this.
    process_unique_id: u64,
    /// The user-selected mode to restore after a sensitive field stops being
    /// focused. Sensitive scopes temporarily force direct pass-through, but a
    /// later scope-read failure or normal field must not strand the session in
    /// direct mode.
    sensitive_mode_restore: Option<Mode>,
    /// The mode to put back when the composition recovered by reconversion
    /// reaches any terminal state.
    ///
    /// Reconversion forces [`Mode::Hiragana`] because the reading it
    /// recovers is hiragana and the width normalizer reads `mode` at commit
    /// — a Katakana session would katakana-ise the recovered okurigana. That
    /// substitution belongs to the recovered composition, not to the user,
    /// so it is staged here and restored by [`Session::reset`], the one
    /// point every terminal path already passes through. Restoring it only
    /// where a request happened to fail is how a successful reconversion
    /// used to leave a Katakana typist in Hiragana.
    reconversion_mode_restore: Option<Mode>,
    /// Set when [`Session::reset`] actually restored a staged mode, and
    /// cleared by the dispatcher once it has published the session's final
    /// mode. Without it a mode the engine changed on its own would never
    /// reach the host, whose cached mode would then disagree with the one
    /// keystrokes are interpreted under.
    mode_restored: bool,
    /// Romaji typed but not yet resolved to kana (the FSM's own state).
    pub(crate) romaji: romaji::Input,
    /// Kana (and any unmapped passthrough characters) resolved so far,
    /// *before* the width normalizer runs. `crate::dispatch` normalizes a
    /// copy of this into the wire response; it is never normalized in
    /// place, so that normalizing twice (impossible today, but a change
    /// that made it possible tomorrow) could never double-widen anything.
    pub(crate) preedit: FixedStr<MAX_PREEDIT_BYTES>,
    /// Physical romaji retained for explicit F9/F10 transforms.
    pub(crate) raw_input: FixedStr<MAX_PREEDIT_BYTES>,
    /// True only for a composition that started with a Shift+ASCII letter and
    /// has contained only ASCII characters since. The initial Shift latches
    /// the English composition through its subsequent unshifted ASCII keys.
    /// This is the narrow signal used to try an English dictionary reading;
    /// ordinary romaji remains on the kana path.
    pub(crate) shifted_ascii: bool,
    /// Classification fixed at conversion admission.  Rendering, explicit
    /// candidate selection, cancellation, and commit all reuse this staged
    /// policy instead of reclassifying a lowercased lookup reading.
    conversion_input_class: ConversionInputClass,
    literal_policy: LiteralPolicy,
    /// Exact surface captured before Shift-Latin lookup normalization.
    conversion_exact_surface: FixedStr<MAX_PREEDIT_BYTES>,
    /// An unresolved trailing consonant was flushed for lookup. On cancel
    /// it can still combine with the next typed vowel (git + a → ぎた).
    conversion_pending: Option<(u16, romaji::Input)>,
    /// Small admission state for raw-key structural completion.
    raw_provenance: RawProvenanceState,
    /// A one-bit admission hint set from the already-performed live replay.
    /// Ordinary append-only Romaji has no raw passthrough and therefore does
    /// not need the bounded completion planner at conversion time. This is
    /// only a hint; the planner still validates the full raw/preedit snapshot
    /// before producing a repair plan.
    raw_repair_candidate_possible: bool,
    conversion_snapshot: Option<ConversionSnapshot>,
    /// After an ASCII-letter commit, idle Space stays a half-width word
    /// separator even in Hiragana. Japanese idle Space remains ideographic
    /// until such a commit, and a non-ASCII commit turns this back off.
    ascii_space_latch: bool,
    /// Character cursor in the visible composition. For a Shift-started
    /// English buffer that is `raw_input`; otherwise it is `preedit`, and
    /// pending romaji sits at this point.
    pub(crate) cursor: u16,
    /// Whether the reading has entered dictionary conversion.
    pub(crate) converting: bool,
    /// Every segment's selection belongs to this dictionary generation,
    /// including when the user resizes or moves between segments.
    conversion_user_dictionary: Option<PinnedUserDictionary>,
    /// Candidate indices are meaningful only under the repair policy that
    /// produced them. A peer's resize affects the next conversion (#514).
    pub(crate) conversion_repair_suppressed: bool,
    /// Conversion starts compact unless it continues an open prediction
    /// page. Explicit navigation or CandidateExpand also exposes the page.
    /// This belongs to the session rather than the renderer so output survives
    /// UI reconnection and every conversion terminal path can reset it.
    conversion_presentation: CandidatePresentation,
    /// Bound to a single full-reading segment, like its visible selection.
    pub(crate) prediction_order: PredictionOrder,
    pub(crate) space_rows: Option<SpaceRows>,
    /// Conversion candidates are visible as soon as conversion starts, but
    /// their numbered shortcuts are inactive until an explicit candidate
    /// navigation/expand/page action focuses the list. This is independent
    /// of `conversion_presentation`: compact is a rendering choice, while
    /// this flag is keyboard ownership.
    conversion_focused: bool,
    /// Size of the last successfully published list for the focused segment.
    pub(crate) conversion_rows: usize,
    /// Monotonic identity for the preedit text used by the prediction worker.
    pub(crate) prediction_generation: u64,
    /// Suggestions may be visible without owning keyboard focus.
    pub(crate) suggestions_visible: bool,
    /// `true` only after Tab/Shift+Tab enters the suggest list.
    pub(crate) suggestion_focused: bool,
    /// Signed so reverse cycling from the first entry wraps naturally.
    pub(crate) suggestion_selection: i16,
    /// Signed until rendering so `CandidatePrev` from zero can mean the last
    /// item without knowing the current candidate count in the key handler.
    /// Conversion selections are in visible-projection space; the renderer
    /// and commit paths map them to the first raw representative only after
    /// rebuilding the same candidate projection.
    pub(crate) selected_candidate: i16,
    /// UTF-8 reading end offsets for every pinned conversion segment.
    segment_ends: FixedVec<u16, MAX_SEGMENTS>,
    /// Candidate selection is independent for each segment. Values are
    /// visible candidate indices, never raw converter indices.
    segment_selections: [i16; MAX_SEGMENTS],
    /// The left context used for the last successfully rendered candidate
    /// window. A number or click must address that same ordering.
    pub(crate) focused_left_context: u16,
    segment_transforms: [SegmentTransform; MAX_SEGMENTS],
    segment_transform_cycles: [u8; MAX_SEGMENTS],
    focused_segment: u8,
    /// Grammatical right context carried across commit boundaries.
    carry_right_id: u16,
    has_carry: bool,
    cross_commit_bridge: Option<SessionCrossCommitBridge>,
    /// Compact, volatile hashes avoid retaining another eight copies of user
    /// text while still giving exact candidate matching with length guards.
    commit_cache: [CommitCacheEntry; COMMIT_CACHE_CAPACITY],
    commit_cache_len: u8,
    commit_cache_next: u8,
    undo_record: UndoRecord,
    undo_armed: bool,
    /// The frontend has an exact-text undo output in flight. While this is
    /// set, key dispatch must not advance the session until the frontend
    /// acknowledges whether the host document deletion was applied.
    undo_pending: bool,
    /// Recent commits and erasures, to notice a commit the user erased and
    /// retyped with another spelling (#305).
    correction_trail: CorrectionTrail,
    /// A retype (#487) or phrase chosen by the engine. Only a real change
    /// of selection, segments or transforms cancels this marker.
    auto_selection: Option<(u64, usize, AutoSelection)>,
    /// Which request variant is currently being dispatched (Issue #465). The
    /// dispatcher stamps it before every session-scoped request so a commit
    /// record can name the path that produced it — a commit whose origin is
    /// not `SendKey` had no key record to begin with.
    commit_origin: u8,
}

impl Session {
    /// Creates a fresh, idle session for `process_name`, starting in
    /// [`Mode::Hiragana`] with [`InputScope::Normal`] and no composition.
    ///
    /// `process_name` is truncated at a UTF-8 character boundary rather
    /// than rejected if it does not fit in [`MAX_PROCESS_NAME_BYTES`]. A
    /// `CreateSession` request comes from the DLL reporting its own host
    /// process's module name, never from untrusted remote input, so an
    /// oversized value is a defensive bound rather than an attack to refuse
    /// outright — refusing to create the session over a field that is only
    /// used for per-app profile lookup and diagnostics would cost far more
    /// (a host application the IME silently does not work in) than it buys.
    pub fn new(process_name: &str) -> Self {
        let mut name = FixedStr::new();
        // `truncate_to_fit` always returns a prefix within capacity on a
        // char boundary, so this push can never overflow.
        let _ = name.push_str(truncate_to_fit(process_name, name.capacity()));
        Session {
            process_name: name,
            continuation_active: false,
            continuation_left: sakura_rerank_proto::continuation::Left::EMPTY,
            host_policy: HostPolicy::from_process_name(process_name),
            mode: Mode::Hiragana,
            normalizer: Normalizer::default(),
            deferred_normalizer: None,
            space_width: SpaceWidth::SameAsInput,
            shift_space_behavior: ShiftSpaceBehavior::Opposite,
            input_method: InputMethod::Romaji,
            conversion_method: ConversionMethod::MultiSegment,
            prediction_enabled: false,
            suggest_accept: SuggestAccept::Disabled,
            association_enabled: true,
            input_support: InputSupport::default(),
            scope: InputScope::Normal,
            scope_classified: false,
            history_session_id: 0,
            process_unique_id: NEXT_PROCESS_UNIQUE_ID.fetch_add(1, Ordering::Relaxed),
            sensitive_mode_restore: None,
            reconversion_mode_restore: None,
            mode_restored: false,
            romaji: romaji::Input::new(),
            preedit: FixedStr::new(),
            raw_input: FixedStr::new(),
            shifted_ascii: false,
            conversion_input_class: ConversionInputClass::Ordinary,
            literal_policy: LiteralPolicy::Ranked,
            conversion_exact_surface: FixedStr::new(),
            conversion_pending: None,
            raw_provenance: RawProvenanceState::Unset,
            raw_repair_candidate_possible: false,
            conversion_snapshot: None,
            ascii_space_latch: false,
            cursor: 0,
            converting: false,
            conversion_user_dictionary: None,
            conversion_repair_suppressed: false,
            conversion_presentation: CandidatePresentation::Compact,
            prediction_order: PredictionOrder::default(),
            space_rows: None,
            conversion_focused: false,
            conversion_rows: 0,
            prediction_generation: 0,
            suggestions_visible: false,
            suggestion_focused: false,
            suggestion_selection: 0,
            selected_candidate: 0,
            segment_ends: FixedVec::new(),
            segment_selections: [0; MAX_SEGMENTS],
            focused_left_context: 0,
            segment_transforms: [SegmentTransform::None; MAX_SEGMENTS],
            segment_transform_cycles: [0; MAX_SEGMENTS],
            focused_segment: 0,
            carry_right_id: 0,
            has_carry: false,
            cross_commit_bridge: None,
            commit_cache: [CommitCacheEntry::default(); COMMIT_CACHE_CAPACITY],
            commit_cache_len: 0,
            commit_cache_next: 0,
            undo_record: UndoRecord::default(),
            undo_armed: false,
            undo_pending: false,
            correction_trail: CorrectionTrail::default(),
            auto_selection: None,
            commit_origin: 0,
        }
    }

    /// The host process name this session was created for (possibly
    /// truncated; see [`Session::new`]).
    pub fn process_name(&self) -> &str {
        self.process_name.as_str()
    }

    /// Host-level privacy policy fixed when this session was created.
    pub fn host_policy(&self) -> HostPolicy {
        self.host_policy
    }

    /// Idle Space width, including the ASCII-word latch.
    ///
    /// `SpaceWidth::Full` / `Half` stay absolute. `SameAsInput` follows the
    /// mode, except after an ASCII-letter commit so `Claude` then Space then
    /// `Code` does not insert U+3000.
    pub(crate) fn idle_space_is_full(&self, shift: bool) -> bool {
        let base_is_full =
            if self.ascii_space_latch && matches!(self.space_width, SpaceWidth::SameAsInput) {
                false
            } else {
                self.space_width.is_full(self.mode)
            };
        if shift {
            self.shift_space_behavior.is_full(base_is_full)
        } else {
            base_is_full
        }
    }

    /// Applies a profile only during context creation. Later refocuses never
    /// call this, so a user-selected mode remains authoritative.
    pub(crate) fn apply_context_preferences(&mut self, preferences: ContextPreferences) {
        self.mode = preferences.default_mode;
        self.input_method = preferences.input_method;
        self.conversion_method = preferences.conversion_method;
        self.normalizer = preferences.normalizer;
        self.space_width = preferences.space_width;
        self.shift_space_behavior = preferences.shift_space_behavior;
        self.prediction_enabled = preferences.prediction_enabled;
        self.suggest_accept = preferences.suggest_accept;
        self.association_enabled = preferences.association_enabled;
        self.input_support = preferences.input_support;
    }

    /// The current IME mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The input scope last reported for this session's field.
    pub fn scope(&self) -> InputScope {
        self.scope
    }

    pub(crate) fn scope_classified(&self) -> bool {
        self.scope_classified
    }

    /// Applies the one authoritative host-scope transition to this session.
    ///
    /// Returns whether the caller must clear its per-session prediction cache.
    /// Probe invokes this on a cloned session and therefore never gets a path
    /// to the live cache; Apply invokes it before clearing the live cache.
    pub(crate) fn apply_input_scope(&mut self, scope: InputScope) -> bool {
        let classified = scope != InputScope::Unclassified;
        let effective = if classified {
            scope
        } else {
            InputScope::Normal
        };
        if (effective, classified) != (self.scope, self.scope_classified) {
            self.forget_continuation();
            // Another field took focus: the trail's commits are not left of
            // this caret (#305).
            self.correction_trail.clear();
        }
        if scope == InputScope::Unclassified {
            let was_sensitive = scope_is_sensitive(self.scope);
            self.scope = InputScope::Normal;
            self.scope_classified = false;
            self.clear_cross_commit_bridge();
            if was_sensitive {
                self.reset();
                self.clear_personal_context();
                self.restore_mode_after_sensitive();
                return true;
            }
            return false;
        }

        let was_sensitive = scope_is_sensitive(self.scope);
        self.scope = scope;
        self.scope_classified = true;
        if scope_is_sensitive(scope) {
            // Sensitive fields bypass composition entirely. Discarding an
            // earlier reading is intentional: flushing it could leak text
            // typed before the host's scope was known.
            self.remember_mode_before_sensitive();
            self.reset();
            self.clear_personal_context();
            self.mode = Mode::Direct;
            true
        } else if was_sensitive {
            self.reset();
            self.clear_personal_context();
            self.restore_mode_after_sensitive();
            true
        } else {
            false
        }
    }

    pub(crate) fn set_history_session_id(&mut self, id: SessionId) {
        // Zero means history unavailable; the history sink rejects content
        // records with this value while the protocol session remains usable.
        self.history_session_id = id;
    }

    pub(crate) fn history_session_id(&self) -> SessionId {
        self.history_session_id
    }

    pub(crate) fn process_unique_id(&self) -> u64 {
        self.process_unique_id
    }

    pub(crate) fn remember_mode_before_sensitive(&mut self) {
        if self.sensitive_mode_restore.is_none() {
            self.sensitive_mode_restore = Some(self.mode);
        }
    }

    pub(crate) fn restore_mode_after_sensitive(&mut self) {
        if let Some(mode) = self.sensitive_mode_restore.take() {
            self.mode = mode;
        }
    }

    /// Records the mode to put back once the reconversion composition ends.
    ///
    /// Must be called *after* the [`Session::reset`] that clears the way for
    /// the reconversion, never before: `reset` is itself the restore point,
    /// so staging first would have it consume the stage on the spot and
    /// leave nothing to put back.
    ///
    /// Staging keeps the earlier value if one is somehow still there. With
    /// the reset ordering above there should not be, but the mode worth
    /// keeping in a back-to-back reconversion is the one the user chose, not
    /// the Hiragana the previous reconversion imposed.
    pub(crate) fn stage_reconversion_mode(&mut self, mode: Mode) {
        self.forget_continuation();
        if self.reconversion_mode_restore.is_none() {
            self.reconversion_mode_restore = Some(mode);
        }
    }

    /// Takes the "a staged mode was just restored" flag, if one was.
    ///
    /// The dispatcher consumes this to publish the restored mode, because
    /// the host only ever learns a mode from an explicit `mode` in the
    /// reply — a session field changing on its own is invisible to it.
    pub(crate) fn take_mode_restored(&mut self) -> Option<Mode> {
        if mem::take(&mut self.mode_restored) {
            Some(self.mode)
        } else {
            None
        }
    }

    /// The keymap state this session is in.
    ///
    /// M0 has no conversion, so the only two states a session can ever
    /// report are [`State::Idle`] (nothing pending) and [`State::Composing`]
    /// (romaji is pending, or kana has been resolved and not yet committed
    /// or cancelled) — see the module docs.
    pub fn state(&self) -> State {
        if self.converting {
            State::Converting
        } else if self.suggestion_focused {
            State::Predicting
        } else if self.is_composing() {
            State::Composing
        } else {
            State::Idle
        }
    }

    /// `true` if there is a composition in progress: pending romaji, or
    /// kana already resolved from it and not yet committed or cancelled.
    pub fn is_composing(&self) -> bool {
        self.converting
            || !self.romaji.is_empty()
            || !self.preedit.is_empty()
            || (self.shifted_ascii && !self.raw_input.is_empty())
    }

    /// Discards any composition in progress, back to a clean idle session.
    ///
    /// Deliberately leaves `mode` and `scope` untouched: those describe how
    /// the *user* wants to type and what kind of field they are typing
    /// into, neither of which a cancelled composition has anything to say
    /// about. A `Cancel` action (Escape) that quietly reset the mode back
    /// to Hiragana out from under someone typing in Katakana mode would be
    /// a surprise bug wearing a "just resetting" disguise.
    ///
    /// The single exception is the mode reconversion staged on its way in
    /// (see [`Session::stage_reconversion_mode`]), which is the *user's*
    /// mode being put back rather than a composition's mode being imposed.
    /// It is restored here because every terminal path — commit, cancel,
    /// revert, focus loss, session teardown — already ends here, which is
    /// what makes the restore unconditional instead of a list of cases
    /// somebody has to keep complete.
    pub fn reset(&mut self) {
        if let Some(previous) = self.reconversion_mode_restore.take() {
            self.mode = previous;
            self.mode_restored = true;
        }
        self.romaji.clear();
        self.preedit.clear();
        self.raw_input.clear();
        self.shifted_ascii = false;
        self.cursor = 0;
        self.finish_conversion();
    }

    fn finish_conversion(&mut self) {
        self.clear_conversion_input();
        self.clear_raw_repair_state();
        self.converting = false;
        if let Some(normalizer) = self.deferred_normalizer.take() {
            self.normalizer = normalizer;
        }
        self.conversion_presentation = CandidatePresentation::Compact;
        self.conversion_focused = false;
        self.invalidate_prediction();
        self.selected_candidate = 0;
        self.clear_segments();
    }

    /// Releases the temporary English composition once there is no
    /// composition left for it to describe.
    ///
    /// `shifted_ascii` says "this composition is being typed as English",
    /// so it cannot outlive the composition. [`Session::reset`] ends it on
    /// every terminal path, but a composition can also disappear without
    /// reaching one: Backspace and forward Delete erase the last character
    /// and simply return, leaving all three buffers empty. The latch left
    /// behind is invisible -- `is_composing` ignores it once `raw_input` is
    /// empty, so the session reports `Idle` with nothing on screen -- and it
    /// is sticky, because the only other way out is a non-ASCII character
    /// and every romaji keystroke is ASCII. Every later keystroke then came
    /// out as verbatim English, with no key able to recover; switching to
    /// another IME and back was the only way out, because that builds a new
    /// `Session` (#51).
    ///
    /// This restores the invariant at one point after each key rather than
    /// clearing the latch in each erase path, which would be exactly the
    /// "list of cases somebody has to keep complete" that [`Session::reset`]
    /// avoids above.
    pub(crate) fn release_shifted_ascii_without_composition(&mut self) {
        if self.shifted_ascii
            && !self.converting
            && self.romaji.is_empty()
            && self.preedit.is_empty()
            && self.raw_input.is_empty()
        {
            self.shifted_ascii = false;
        }
    }

    /// English cursors count the entire visible ASCII buffer. For kana
    /// editing the caller first resolves pending romaji into the reading.
    pub(crate) fn composition_end_cursor(&self) -> u16 {
        let end = if self.shifted_ascii {
            self.raw_input.len()
        } else {
            self.preedit.as_str().chars().count()
        };
        u16::try_from(end).unwrap_or(u16::MAX)
    }

    pub(crate) fn cancel_conversion(&mut self) {
        let keep_literal =
            self.literal_policy == LiteralPolicy::ExactOnly && self.has_raw_literal();
        // Shift-Latin lookup may have replaced the visible reading with its
        // lowercase dictionary form.  Cancellation must restore the exact
        // pre-conversion surface before dropping the staged policy.
        if !self.conversion_exact_surface.is_empty() {
            self.preedit = self.conversion_exact_surface.clone();
            if self.shifted_ascii {
                self.romaji.clear();
            }
        }
        if keep_literal {
            if let Some((cursor, pending)) = self.conversion_pending.take() {
                self.preedit.truncate_chars(usize::from(cursor));
                self.romaji = pending;
            }
        }
        self.finish_conversion();
        self.cursor = self.composition_end_cursor();
        if keep_literal {
            self.raw_provenance = RawProvenanceState::LiteralOnly;
        }
    }

    pub(crate) fn has_raw_literal(&self) -> bool {
        matches!(
            self.raw_provenance,
            RawProvenanceState::AppendOnly | RawProvenanceState::LiteralOnly
        )
    }

    pub(crate) fn raw_provenance(&self) -> RawProvenanceState {
        self.raw_provenance
    }

    pub(crate) fn suppress_raw_provenance(&mut self) {
        self.raw_provenance = RawProvenanceState::Suppressed;
        self.raw_repair_candidate_possible = false;
        self.clear_selected_raw_repair();
    }

    /// Suppresses future raw-repair conversion while retaining the already
    /// selected corrected reading for F6-F8. This is the only invalidation
    /// path that preserves the selected repair snapshot; all edits and
    /// context changes use [`Self::suppress_raw_provenance`].
    pub(crate) fn suppress_raw_provenance_preserve_selected(&mut self) {
        self.raw_provenance = RawProvenanceState::Suppressed;
        self.raw_repair_candidate_possible = false;
    }

    pub(crate) fn mark_append_only_raw_feed(&mut self, fresh_composition: bool) {
        // `Suppressed` belongs to the previous edit path. The first
        // successful append of a fresh, empty composition starts a new
        // admission epoch; subsequent appends must not revive provenance
        // after an edit has invalidated it.
        if self.raw_provenance != RawProvenanceState::Suppressed || fresh_composition {
            self.raw_provenance = RawProvenanceState::AppendOnly;
        }
    }

    pub(crate) fn clear_raw_repair_state(&mut self) {
        self.raw_provenance = RawProvenanceState::Unset;
        self.raw_repair_candidate_possible = false;
        self.clear_selected_raw_repair();
    }

    pub(crate) fn raw_repair_candidate_possible(&self) -> bool {
        self.raw_repair_candidate_possible
    }

    pub(crate) fn set_raw_repair_candidate_possible(&mut self, possible: bool) {
        self.raw_repair_candidate_possible = possible;
    }

    pub(crate) fn stage_selected_raw_repair(
        &mut self,
        plan_id: u8,
        corrected: &str,
        segment_ends: &[u16],
    ) -> bool {
        if corrected.is_empty() || segment_ends.is_empty() || segment_ends.len() > MAX_SEGMENTS {
            return false;
        }
        let mut corrected_text = FixedStr::new();
        if corrected_text.push_str(corrected).is_err() {
            return false;
        }
        let mut selected = SessionRawRepairSelection {
            plan_id,
            corrected: corrected_text,
            segment_ends: [0; MAX_SEGMENTS],
            segment_count: 0,
        };
        for (index, end) in segment_ends.iter().copied().enumerate() {
            if end == 0
                || usize::from(end) > corrected.len()
                || (index > 0 && end <= selected.segment_ends[index - 1])
                || !corrected.is_char_boundary(usize::from(end))
            {
                return false;
            }
            selected.segment_ends[index] = end;
            selected.segment_count = selected.segment_count.saturating_add(1);
        }
        if selected.segment_ends[usize::from(selected.segment_count) - 1]
            != u16::try_from(corrected.len()).unwrap_or(u16::MAX)
        {
            return false;
        }
        self.conversion_snapshot = Some(ConversionSnapshot::Repair(selected));
        true
    }

    pub(crate) fn clear_selected_raw_repair(&mut self) {
        if self.has_selected_raw_repair() {
            self.conversion_snapshot = None;
        }
    }

    pub(crate) fn has_selected_raw_repair(&self) -> bool {
        matches!(
            self.conversion_snapshot,
            Some(ConversionSnapshot::Repair(_))
        )
    }

    pub(crate) fn selected_raw_repair_segment(&self, index: usize) -> Option<&str> {
        let ConversionSnapshot::Repair(selected) = self.conversion_snapshot.as_ref()? else {
            return None;
        };
        if index >= usize::from(selected.segment_count) {
            return None;
        }
        let start = if index == 0 {
            0
        } else {
            usize::from(selected.segment_ends[index - 1])
        };
        let end = usize::from(selected.segment_ends[index]);
        selected.corrected.as_str().get(start..end)
    }

    pub(crate) fn selected_raw_repair_full(&self) -> Option<&str> {
        let ConversionSnapshot::Repair(selected) = self.conversion_snapshot.as_ref()? else {
            return None;
        };
        Some(selected.corrected.as_str())
    }

    pub(crate) fn retain_segment(
        &mut self,
        index: usize,
        segment: &ConversionSegment,
        surface: &str,
    ) -> Option<()> {
        if surface.is_empty()
            || self.segment_range(index)?
                != (usize::from(segment.reading_start)..usize::from(segment.reading_end))
        {
            return None;
        }
        let ConversionSnapshot::Segments { text, rows } = self
            .conversion_snapshot
            .get_or_insert_with(|| ConversionSnapshot::Segments {
                text: FixedStr::new(),
                rows: [RetainedSegment::default(); MAX_SEGMENTS],
            })
        else {
            return None;
        };
        let start = u16::try_from(text.len()).ok()?;
        text.push_str(surface).ok()?;
        rows[index] = RetainedSegment {
            start,
            end: u16::try_from(text.len()).ok()?,
            right_id: segment.right_id,
            it_words: segment.it_word_count,
            total_words: segment.word_count,
        };
        Some(())
    }

    pub(crate) fn retained_segment(&self, index: usize) -> Option<(&str, RetainedSegment)> {
        let ConversionSnapshot::Segments { text, rows } = self.conversion_snapshot.as_ref()? else {
            return None;
        };
        let row = *rows.get(index)?;
        if row.end == 0 {
            return None;
        }
        Some((
            text.as_str()
                .get(usize::from(row.start)..usize::from(row.end))?,
            row,
        ))
    }

    pub(crate) fn has_retained_segments(&self) -> bool {
        matches!(&self.conversion_snapshot, Some(ConversionSnapshot::Segments { rows, .. })
            if rows.iter().any(|row| row.end != 0))
    }

    fn invalidate_resized_rows(&mut self, index: usize) {
        self.space_rows = None;
        self.prediction_order = PredictionOrder::default();
        self.conversion_rows = 0;
        self.auto_selection = None;
        self.suppress_raw_provenance();
        self.conversion_repair_suppressed = true;
        if let Some(ConversionSnapshot::Segments { rows, .. }) = &mut self.conversion_snapshot {
            rows[index..=index + 1].fill(RetainedSegment::default());
        }
    }

    pub(crate) fn stage_conversion_input(
        &mut self,
        class: ConversionInputClass,
        policy: LiteralPolicy,
        pending: Option<(u16, romaji::Input)>,
    ) {
        self.conversion_input_class = class;
        self.literal_policy = policy;
        self.conversion_pending = pending;
        self.conversion_exact_surface.clear();
        let source = if self.shifted_ascii {
            &self.raw_input
        } else {
            &self.preedit
        };
        let _ = self.conversion_exact_surface.push_str(source.as_str());
    }

    pub(crate) const fn conversion_input_class(&self) -> ConversionInputClass {
        self.conversion_input_class
    }

    pub(crate) const fn literal_policy(&self) -> LiteralPolicy {
        self.literal_policy
    }

    pub(crate) fn conversion_exact_surface(&self) -> &str {
        self.conversion_exact_surface.as_str()
    }

    pub(crate) fn staged_exact_surface_matches_current(&self) -> bool {
        if self.conversion_exact_surface.is_empty() {
            return false;
        }
        let current = if self.shifted_ascii {
            self.raw_input.as_str()
        } else {
            self.preedit.as_str()
        };
        self.conversion_exact_surface.as_str() == current
    }

    pub(crate) fn clear_staged_conversion_input(&mut self) {
        self.clear_conversion_input();
    }

    fn clear_conversion_input(&mut self) {
        self.conversion_user_dictionary = None;
        self.conversion_pending = None;
        self.conversion_repair_suppressed = false;
        self.conversion_input_class = ConversionInputClass::Ordinary;
        self.literal_policy = LiteralPolicy::Ranked;
        self.conversion_exact_surface.clear();
    }

    pub(crate) fn set_segments(&mut self, segments: &[ConversionSegment]) -> bool {
        self.hide_suggestions();
        self.clear_segments();
        for segment in segments {
            if self.segment_ends.push(segment.reading_end).is_err() {
                self.clear_segments();
                return false;
            }
        }
        !self.segment_ends.is_empty()
    }

    /// Enters a newly begun conversion. Re-entering conversion is deliberately
    /// not folded into this helper: callers that merely move a candidate must
    /// preserve an already expanded presentation.
    pub(crate) fn begin_conversion(
        &mut self,
        suppress_repair: bool,
        user_dictionary: Option<Arc<UserDictionary>>,
    ) {
        self.prediction_order = PredictionOrder::default();
        self.auto_selection = None;
        self.converting = true;
        self.conversion_user_dictionary = user_dictionary.map(PinnedUserDictionary);
        self.conversion_repair_suppressed = suppress_repair;
        self.conversion_presentation = CandidatePresentation::Compact;
        self.conversion_focused = false;
    }

    pub(crate) fn conversion_user_dictionary(&self) -> Option<&UserDictionary> {
        self.conversion_user_dictionary
            .as_ref()
            .map(|dictionary| dictionary.0.as_ref())
    }

    /// Preserve the page when moving from predictions to conversion.
    /// Only explicit navigation gives the number keys to the list.
    pub(crate) fn continue_prediction_page(&mut self, order: PredictionOrder) {
        self.conversion_presentation = CandidatePresentation::UnfocusedPage;
        if self.segment_count() == 1 {
            self.prediction_order = order;
        }
    }

    /// Changes a live conversion to expanded presentation and gives the
    /// candidate list keyboard focus. Repeating the action is a successful
    /// no-op, while callers receive `false` outside conversion and can report
    /// their recoverable beep outcome.
    pub(crate) fn expand_conversion(&mut self) -> bool {
        if !self.converting {
            return false;
        }
        self.conversion_presentation = CandidatePresentation::Expanded;
        self.conversion_focused = true;
        true
    }

    /// Returns whether numbered conversion shortcuts currently own the
    /// keyboard. A visible compact list is deliberately not enough: the
    /// first digit after conversion commits the current candidate and starts
    /// literal digit input, matching the prediction-list focus contract.
    pub(crate) fn conversion_focused(&self) -> bool {
        // A transformed segment publishes no candidate rows, even when
        // navigation previously expanded the list.
        self.conversion_focused
            && self.segment_transform(self.focused_segment()).0 == SegmentTransform::None
    }

    pub(crate) const fn conversion_presentation(&self) -> CandidatePresentation {
        self.conversion_presentation
    }

    /// Move by pages, preserving the numbered slot when possible. A short
    /// last page clamps to its last row instead of wrapping to page one.
    pub(crate) fn page_conversion(&mut self, forward: bool) {
        let index = self.focused_segment();
        let current = self.segment_selection(index);
        let size = CANDIDATE_PAGE_SIZE;
        let count = self.conversion_rows;
        let next = if count == 0 {
            // No list has been published (e.g. the previous render failed).
            // Keep the signed request for the next projection to resolve.
            let delta = if forward { size as i16 } else { -(size as i16) };
            current.saturating_add(delta)
        } else {
            let selected = usize::try_from(current).unwrap_or(0).min(count - 1);
            let pages = count.div_ceil(size);
            let step = if forward { 1 } else { pages - 1 };
            let page = (selected / size + step) % pages;
            (page * size + selected % size).min(count - 1) as i16
        };
        self.clear_segment_transform(index);
        self.clear_selected_raw_repair();
        self.set_segment_selection(index, next);
    }

    pub(crate) fn clear_segments(&mut self) {
        self.space_rows = None;
        self.prediction_order = PredictionOrder::default();
        self.conversion_rows = 0;
        self.auto_selection = None;
        self.conversion_snapshot = None;
        self.focused_left_context = 0;
        self.segment_ends.clear();
        self.segment_selections.fill(0);
        self.segment_transforms.fill(SegmentTransform::None);
        self.segment_transform_cycles.fill(0);
        self.focused_segment = 0;
    }

    pub(crate) fn invalidate_prediction(&mut self) {
        self.prediction_generation = self.prediction_generation.wrapping_add(1);
        self.suggestions_visible = false;
        self.suggestion_focused = false;
        self.suggestion_selection = 0;
    }

    pub(crate) fn show_suggestions(&mut self, available: bool) {
        self.suggestions_visible = available;
        if !available {
            self.suggestion_focused = false;
            self.suggestion_selection = 0;
        }
    }

    pub(crate) fn hide_suggestions(&mut self) {
        self.suggestions_visible = false;
        self.suggestion_focused = false;
        self.suggestion_selection = 0;
    }

    pub(crate) fn focus_suggestion(&mut self, direction: i16, count: usize) -> bool {
        let Ok(count) = i16::try_from(count) else {
            return false;
        };
        if count == 0 {
            return false;
        }
        self.suggestions_visible = true;
        if self.suggestion_focused {
            self.suggestion_selection = self
                .suggestion_selection
                .saturating_add(direction)
                .rem_euclid(count);
        } else {
            self.suggestion_focused = true;
            self.suggestion_selection = if direction < 0 { count - 1 } else { 0 };
        }
        true
    }

    pub(crate) fn focus_suggestion_at(&mut self, index: usize, count: usize) -> bool {
        let (Ok(index), Ok(count)) = (i16::try_from(index), i16::try_from(count)) else {
            return false;
        };
        if count == 0 || index < 0 || index >= count {
            return false;
        }
        self.suggestions_visible = true;
        self.suggestion_focused = true;
        self.suggestion_selection = index;
        true
    }

    pub(crate) fn selected_suggestion(&self, count: usize) -> Option<usize> {
        let count = i16::try_from(count).ok()?;
        (count > 0).then(|| self.suggestion_selection.rem_euclid(count) as usize)
    }

    pub(crate) fn segment_count(&self) -> usize {
        self.segment_ends.len()
    }

    pub(crate) fn focused_segment(&self) -> usize {
        usize::from(self.focused_segment).min(self.segment_count().saturating_sub(1))
    }

    pub(crate) fn segment_range(&self, index: usize) -> Option<core::ops::Range<usize>> {
        let end = usize::from(*self.segment_ends.get(index)?);
        let start = if index == 0 {
            0
        } else {
            usize::from(*self.segment_ends.get(index - 1)?)
        };
        (start < end && end <= self.preedit.len()).then_some(start..end)
    }

    fn discard_space_rows(&mut self) {
        if let Some(rows) = self.space_rows.take() {
            self.set_segment_selection(0, rows.local);
            self.conversion_rows = 0;
        }
    }

    fn focus_segment(&mut self, index: u8) {
        if self.focused_segment == index {
            return;
        }
        self.conversion_rows = 0;
        self.suppress_raw_provenance();
        self.discard_space_rows();
        self.focused_segment = index;
        self.selected_candidate = self.segment_selection(self.focused_segment());
    }

    pub(crate) fn focus_previous_segment(&mut self) {
        self.focus_segment(self.focused_segment.saturating_sub(1));
    }

    pub(crate) fn focus_next_segment(&mut self) {
        let last = self.segment_count().saturating_sub(1);
        self.focus_segment(u8::try_from((self.focused_segment() + 1).min(last)).unwrap_or(0));
    }

    /// Jumps focus straight to the first segment (Home while converting).
    /// `CaretHome`/`CaretEnd` address the raw preedit cursor, which is not
    /// meaningful once conversion has cut the preedit into segments — this
    /// is the segment-navigation equivalent, filling the gap noted in issue
    /// #16 finding E ("`Action` has no variant for first/last segment").
    pub(crate) fn focus_first_segment(&mut self) {
        self.focus_segment(0);
    }

    /// Jumps focus straight to the last segment (End while converting).
    pub(crate) fn focus_last_segment(&mut self) {
        let last = self.segment_count().saturating_sub(1);
        self.focus_segment(u8::try_from(last).unwrap_or(0));
    }

    pub(crate) fn segment_selection(&self, index: usize) -> i16 {
        self.segment_selections.get(index).copied().unwrap_or(0)
    }

    pub(crate) fn set_segment_selection(&mut self, index: usize, selection: i16) {
        if let Some(stored) = self.segment_selections.get_mut(index) {
            // Rendering writes the selection it showed back unchanged; only
            // a different selection is a change to the conversion (#487).
            if *stored != selection {
                self.auto_selection = None;
            }
            *stored = selection;
        }
        if index == self.focused_segment() {
            self.selected_candidate = selection;
        }
    }

    pub(crate) fn segment_transform(&self, index: usize) -> (SegmentTransform, u8) {
        (
            self.segment_transforms
                .get(index)
                .copied()
                .unwrap_or_default(),
            self.segment_transform_cycles
                .get(index)
                .copied()
                .unwrap_or(0),
        )
    }

    pub(crate) fn apply_segment_transform(&mut self, transform: SegmentTransform) {
        self.discard_space_rows();
        self.auto_selection = None;
        let index = self.focused_segment();
        let Some(stored) = self.segment_transforms.get_mut(index) else {
            return;
        };
        let Some(cycle) = self.segment_transform_cycles.get_mut(index) else {
            return;
        };
        if *stored == transform {
            *cycle = cycle.wrapping_add(1) % 3;
        } else {
            *stored = transform;
            *cycle = 0;
        }
    }

    pub(crate) fn clear_segment_transform(&mut self, index: usize) {
        self.auto_selection = None;
        if let Some(stored) = self.segment_transforms.get_mut(index) {
            *stored = SegmentTransform::None;
        }
        if let Some(cycle) = self.segment_transform_cycles.get_mut(index) {
            *cycle = 0;
        }
    }

    /// Writes back an exact `(transform, cycle)` pair, as returned earlier by
    /// [`Session::segment_transform`]. Callers use this to undo a speculative
    /// `clear_segment_transform` when the fallible work it was staged for
    /// (e.g. committing a numbered candidate) did not actually go through.
    pub(crate) fn restore_segment_transform(
        &mut self,
        index: usize,
        transform: SegmentTransform,
        cycle: u8,
    ) {
        self.auto_selection = None;
        if let Some(stored) = self.segment_transforms.get_mut(index) {
            *stored = transform;
        }
        if let Some(stored_cycle) = self.segment_transform_cycles.get_mut(index) {
            *stored_cycle = cycle;
        }
    }

    /// Records which request variant is being dispatched; read by the commit
    /// recording path so a commit can name its trigger (Issue #465).
    pub(crate) fn set_commit_origin(&mut self, origin: u8) {
        self.commit_origin = origin;
    }

    pub(crate) fn commit_origin(&self) -> u8 {
        self.commit_origin
    }

    pub(crate) fn carry_right_id(&self) -> u16 {
        if self.has_carry {
            self.carry_right_id
        } else {
            0
        }
    }

    pub(crate) fn reset_carryover(&mut self) {
        self.forget_continuation();
        self.carry_right_id = 0;
        self.has_carry = false;
        self.clear_cross_commit_bridge();
    }

    fn forget_continuation(&mut self) {
        self.continuation_left = sakura_rerank_proto::continuation::Left::EMPTY;
    }

    pub(crate) fn set_continuation_active(&mut self, active: bool) {
        self.continuation_active = active;
        if !self.accepts_continuation() {
            self.forget_continuation();
        }
    }

    fn accepts_continuation(&self) -> bool {
        self.continuation_active
            && self.host_policy == HostPolicy::Ordinary
            && self.scope_classified
            && self.scope == InputScope::Normal
            && self.association_enabled
            && !self.shifted_ascii
            && self.mode != Mode::Direct
            && self.reconversion_mode_restore.is_none()
            && !self.undo_pending
    }

    pub(crate) fn continuation_left(&self) -> sakura_rerank_proto::continuation::Left {
        if self.has_carry && self.accepts_continuation() {
            self.continuation_left
        } else {
            sakura_rerank_proto::continuation::Left::EMPTY
        }
    }

    pub(crate) fn cross_commit_bridge(&self) -> Option<CrossCommitBridge<'_>> {
        if self.association_enabled && self.scope_classified && self.scope == InputScope::Normal {
            self.cross_commit_bridge
                .as_ref()
                .and_then(SessionCrossCommitBridge::as_core)
        } else {
            None
        }
    }

    pub(crate) fn collocation_prefix(&self) -> Option<(&str, &str)> {
        let bridge = self.cross_commit_bridge.as_ref()?;
        (self.has_carry
            && self.association_enabled
            && self.scope_classified
            && self.scope == InputScope::Normal
            && matches!(bridge.evidence, BridgeEvidence::Collocation))
        .then_some((bridge.tail_reading.as_str(), bridge.tail_surface.as_str()))
    }

    pub(crate) fn clear_cross_commit_bridge(&mut self) {
        self.cross_commit_bridge = None;
    }

    /// Returns the most recently committed surface fingerprint for `reading`.
    /// Lengths accompany the hashes so a collision must agree on both before
    /// it can influence a candidate.
    pub(crate) fn cached_surface_fingerprint(&self, reading: &str) -> Option<(u64, u16)> {
        let reading_len = u16::try_from(reading.len()).ok()?;
        let reading_hash = text_hash(reading);
        let len = usize::from(self.commit_cache_len);
        for distance in 0..len {
            let next = usize::from(self.commit_cache_next);
            let index = (next + COMMIT_CACHE_CAPACITY - 1 - distance) % COMMIT_CACHE_CAPACITY;
            let entry = self.commit_cache[index];
            if entry.reading_len == reading_len && entry.reading_hash == reading_hash {
                return Some((entry.surface_hash, entry.surface_len));
            }
        }
        None
    }

    pub(crate) fn domain_it_ratio_per_mille(&self) -> u16 {
        let mut it_words = 0u32;
        let mut total_words = 0u32;
        let len = usize::from(self.commit_cache_len);
        for distance in 0..len {
            let next = usize::from(self.commit_cache_next);
            let index = (next + COMMIT_CACHE_CAPACITY - 1 - distance) % COMMIT_CACHE_CAPACITY;
            let entry = self.commit_cache[index];
            it_words = it_words.saturating_add(u32::from(entry.it_words));
            total_words = total_words.saturating_add(u32::from(entry.total_words));
        }
        u16::try_from(
            it_words
                .saturating_mul(1_000)
                .checked_div(total_words)
                .unwrap_or(0),
        )
        .unwrap_or(1_000)
    }

    /// Records the composition about to be committed. This must run before
    /// [`Session::reset`] so depth-one undo can restore the physical reading.
    pub(crate) fn record_current_commit(
        &mut self,
        surface: &str,
        right_id: u16,
        it_words: u8,
        total_words: u8,
    ) {
        self.record_current_commit_with_cache(surface, right_id, it_words, total_words, true, None);
    }

    pub(crate) fn record_current_commit_with_bridge(
        &mut self,
        surface: &str,
        right_id: u16,
        it_words: u8,
        total_words: u8,
        bridge: Option<SessionCrossCommitBridge>,
    ) {
        self.record_current_commit_with_cache(
            surface,
            right_id,
            it_words,
            total_words,
            true,
            bridge,
        );
    }

    /// Records undo/carry state without adding the surface to the volatile
    /// commit cache. Repaired and exact-synthetic candidates are intentionally
    /// excluded from future implicit ranking while retaining normal undo and
    /// context terminal semantics.
    pub(crate) fn record_current_commit_without_cache(
        &mut self,
        surface: &str,
        right_id: u16,
        it_words: u8,
        total_words: u8,
    ) {
        self.record_current_commit_with_cache(
            surface,
            right_id,
            it_words,
            total_words,
            false,
            None,
        );
    }

    fn record_current_commit_with_cache(
        &mut self,
        surface: &str,
        right_id: u16,
        it_words: u8,
        total_words: u8,
        add_to_cache: bool,
        bridge: Option<SessionCrossCommitBridge>,
    ) {
        self.clear_cross_commit_bridge();
        if matches!(
            self.scope,
            InputScope::Password | InputScope::Url | InputScope::Email | InputScope::Digits
        ) || surface.is_empty()
        {
            self.clear_personal_context();
            return;
        }

        self.undo_record.previous_ascii_space_latch = self.ascii_space_latch;
        self.ascii_space_latch = prefers_ascii_idle_space(surface);

        self.undo_record.reading.clear();
        self.undo_record.raw_input.clear();
        self.undo_record.shifted_ascii = self.shifted_ascii;
        self.undo_record.surface.clear();
        if self
            .undo_record
            .reading
            .push_str(self.preedit.as_str())
            .is_err()
            || self
                .undo_record
                .raw_input
                .push_str(self.raw_input.as_str())
                .is_err()
            || self.undo_record.surface.push_str(surface).is_err()
        {
            self.forget_continuation();
            self.disarm_commit_undo();
            return;
        }
        self.undo_record.previous_right_id = self.carry_right_id;
        self.undo_record.previous_had_carry = self.has_carry;
        self.undo_armed = true;
        self.undo_pending = false;

        self.undo_record.cache_slot = add_to_cache.then_some(self.commit_cache_next);
        if add_to_cache {
            let entry = CommitCacheEntry {
                reading_hash: text_hash(self.preedit.as_str()),
                reading_len: u16::try_from(self.preedit.len()).unwrap_or(u16::MAX),
                surface_hash: text_hash(surface),
                surface_len: u16::try_from(surface.len()).unwrap_or(u16::MAX),
                it_words,
                total_words,
            };
            let index = usize::from(self.commit_cache_next);
            self.commit_cache[index] = entry;
            self.commit_cache_next = u8::try_from((index + 1) % COMMIT_CACHE_CAPACITY).unwrap_or(0);
            self.commit_cache_len = self
                .commit_cache_len
                .saturating_add(1)
                .min(COMMIT_CACHE_CAPACITY as u8);
        }

        if right_id == 0 || is_sentence_boundary(surface) {
            self.reset_carryover();
        } else {
            self.carry_right_id = right_id;
            self.has_carry = true;
            if add_to_cache && self.accepts_continuation() && !self.preedit.is_empty() {
                self.continuation_left =
                    sakura_rerank_proto::continuation::Left::from_commit(surface);
            } else {
                self.forget_continuation();
            }
        }
        self.undo_record.post_commit_right_id = self.carry_right_id;
        self.undo_record.post_commit_had_carry = self.has_carry;
        if self.association_enabled
            && self.scope_classified
            && self.scope == InputScope::Normal
            && !is_cross_commit_boundary(surface)
        {
            self.cross_commit_bridge = bridge.filter(|bridge| {
                surface.ends_with(bridge.tail_surface.as_str())
                    || (matches!(bridge.evidence, BridgeEvidence::Collocation)
                        && bridge.tail_surface.as_str().ends_with(surface)
                        && surface.chars().count() == 1)
            });
        }
    }

    /// Begins a depth-one commit undo transaction.
    ///
    /// The composition is restored for the output, but the record and recency
    /// entry remain live until the frontend sends an explicit applied or
    /// rejected outcome. This prevents an async TSF validation failure from
    /// leaving the engine restored while the document still contains the
    /// committed surface.
    pub(crate) fn undo_commit(&mut self) -> Option<FixedStr<MAX_COMMIT_BYTES>> {
        if self.undo_pending {
            return None;
        }
        if !self.undo_armed || self.is_composing() {
            self.disarm_commit_undo();
            return None;
        }
        let reading = self.undo_record.reading.clone();
        let raw_input = self.undo_record.raw_input.clone();
        let shifted_ascii = self.undo_record.shifted_ascii;
        let surface = self.undo_record.surface.clone();
        let previous_right_id = self.undo_record.previous_right_id;
        let previous_had_carry = self.undo_record.previous_had_carry;
        if reading.is_empty() || surface.is_empty() {
            self.disarm_commit_undo();
            return None;
        }

        self.undo_pending = true;
        self.forget_continuation();
        self.clear_cross_commit_bridge();
        self.carry_right_id = previous_right_id;
        self.has_carry = previous_had_carry;
        self.reset();
        self.preedit = reading;
        self.raw_input = raw_input;
        self.shifted_ascii = shifted_ascii;
        self.suppress_raw_provenance();
        self.cursor = self.composition_end_cursor();
        Some(surface)
    }

    pub(crate) fn undo_pending(&self) -> bool {
        self.undo_pending
    }

    /// Commits the engine half after the host has deleted the exact surface.
    /// Only this terminal path consumes the undo record and its recency entry.
    pub(crate) fn acknowledge_undo_commit(&mut self) -> bool {
        if !self.undo_pending {
            return false;
        }
        self.undo_pending = false;
        self.undo_armed = false;
        // The host deleted the undone surface whole, as a run of erasures
        // would have (#305).
        self.correction_trail
            .undo_applied(self.undo_record.surface.as_str());
        self.ascii_space_latch = self.undo_record.previous_ascii_space_latch;
        if let Some(slot) = self.undo_record.cache_slot {
            self.commit_cache_next = slot;
            self.commit_cache_len = self.commit_cache_len.saturating_sub(1);
            self.commit_cache[usize::from(slot)] = CommitCacheEntry::default();
        }
        self.clear_undo_record();
        true
    }

    /// Rejects the host-side deletion before any document mutation was made.
    /// Restore the exact post-commit idle state and keep the one undo record so
    /// a later, correctly positioned caret can retry it.
    pub(crate) fn reject_undo_commit(&mut self) -> bool {
        if !self.undo_pending {
            return false;
        }
        let right_id = self.undo_record.post_commit_right_id;
        let had_carry = self.undo_record.post_commit_had_carry;
        self.undo_pending = false;
        self.correction_trail.clear();
        self.reset();
        self.carry_right_id = right_id;
        self.has_carry = had_carry;
        true
    }

    /// Clears a pending undo when a document result is unknowable (for
    /// example, a host HRESULT after SetText). The TSF side abandons the
    /// projection at the same terminal boundary, so the record cannot be
    /// replayed against a document whose text is no longer trusted.
    pub(crate) fn abort_undo_commit(&mut self) -> bool {
        if !self.undo_pending {
            return false;
        }
        self.reset();
        // The host may have applied an edit but failed before the frontend
        // could establish its final text. Neither the pre-undo nor the
        // post-commit carry context is trustworthy now; clear all bounded
        // personal-context state before disarming the record.
        self.clear_personal_context();
        true
    }

    pub(crate) fn disarm_commit_undo(&mut self) {
        self.undo_pending = false;
        self.undo_armed = false;
        self.clear_undo_record();
    }

    fn clear_undo_record(&mut self) {
        self.undo_record.reading.clear();
        self.undo_record.raw_input.clear();
        self.undo_record.shifted_ascii = false;
        self.undo_record.surface.clear();
        self.undo_record.previous_right_id = 0;
        self.undo_record.previous_had_carry = false;
        self.undo_record.previous_ascii_space_latch = false;
        self.undo_record.cache_slot = None;
        self.undo_record.post_commit_right_id = 0;
        self.undo_record.post_commit_had_carry = false;
    }

    /// Reports a persisted commit of the current reading to the correction
    /// trail and returns the correction it completes, if any (#305).
    pub(crate) fn track_commit_correction(
        &mut self,
        surface: &str,
        right_id: u16,
    ) -> Option<Correction> {
        let left_context = self.carry_right_id();
        self.correction_trail
            .commit(self.preedit.as_str(), surface, left_context, right_id)
    }

    pub(crate) fn mark_auto_selection(&mut self, surface: &str, source: AutoSelection) {
        self.auto_selection = Some((text_hash(surface), surface.len(), source));
    }

    /// A click can commit a different surface without moving the highlight.
    pub(crate) fn auto_selection_for(&self, surface: &str) -> Option<AutoSelection> {
        let (hash, len, source) = self.auto_selection?;
        (surface.len() == len && text_hash(surface) == hash).then_some(source)
    }

    pub(crate) fn correction_trail_mut(&mut self) -> &mut CorrectionTrail {
        &mut self.correction_trail
    }

    pub(crate) fn correction_trail(&self) -> &CorrectionTrail {
        &self.correction_trail
    }

    /// Drop volatile ranking and its undo link while keeping the reading.
    pub(crate) fn clear_commit_cache(&mut self) {
        self.forget_continuation();
        self.commit_cache.fill(CommitCacheEntry::default());
        self.commit_cache_len = 0;
        self.commit_cache_next = 0;
        self.undo_record.cache_slot = None;
    }

    pub(crate) fn clear_personal_context(&mut self) {
        self.correction_trail.clear();
        self.reset_carryover();
        self.ascii_space_latch = false;
        self.clear_commit_cache();
        self.disarm_commit_undo();
    }

    /// Retires every assumption whose meaning depends on the host caret still
    /// following the last Sakura commit. Explicit mode/profile choices survive
    /// because they belong to the session rather than one document position.
    pub(crate) fn reset_document_context(&mut self) {
        self.suppress_raw_provenance();
        self.clear_personal_context();
    }

    /// Moves only the focused segment's right boundary. Every other boundary
    /// remains byte-for-byte pinned, so distant segmentation cannot change.
    ///
    /// A focused segment that is already the *last* one has no existing
    /// boundary between it and a right neighbor to slide, so it is handled
    /// separately: shrinking instead carves a brand-new boundary out of the
    /// segment's own text (see [`Session::split_trailing_segment`]), which is
    /// how a single mis-guessed bunsetsu becomes splittable at all, and how
    /// the trailing segment of a longer conversion can spawn a new one after
    /// it. Growing still refuses there regardless of how many segments
    /// already exist: `segment_ends`'s last entry is always
    /// `self.preedit.len()` (the whole-reading invariant), so there is never
    /// anything past the last segment for it to absorb. This refusal is
    /// unaffected by a boundary a previous split created elsewhere, because
    /// it is decided purely from whether `index` is still the last segment,
    /// re-read fresh from the live segment count on every call.
    pub(crate) fn resize_focused_segment(&mut self, grow: bool) -> bool {
        let index = self.focused_segment();
        if index + 1 >= self.segment_count() {
            return !grow && self.split_trailing_segment(index);
        }
        let Some(range) = self.segment_range(index) else {
            return false;
        };
        let Some(next) = self.segment_range(index + 1) else {
            return false;
        };
        let new_end = if grow {
            let mut characters = self.preedit.as_str()[next.clone()].char_indices();
            let Some((_, first)) = characters.next() else {
                return false;
            };
            let candidate = next.start + first.len_utf8();
            (candidate < next.end).then_some(candidate)
        } else {
            let mut characters = self.preedit.as_str()[range.clone()].char_indices();
            let Some((last, _)) = characters.next_back() else {
                return false;
            };
            // `char_indices` is relative to this segment slice, not to the
            // whole preedit. A non-zero final offset means at least two
            // characters remain and the boundary can move left safely.
            (last > 0).then_some(range.start + last)
        };
        let Some(new_end) = new_end.and_then(|end| u16::try_from(end).ok()) else {
            return false;
        };
        let Some(boundary) = self.segment_ends.get_mut(index) else {
            return false;
        };
        *boundary = new_end;
        self.invalidate_resized_rows(index);
        self.segment_selections[index] = 0;
        self.segment_selections[index + 1] = 0;
        self.segment_transforms[index] = SegmentTransform::None;
        self.segment_transforms[index + 1] = SegmentTransform::None;
        self.selected_candidate = 0;
        true
    }

    /// Carves a new boundary out of the focused *trailing* segment: its end
    /// moves one character to the left, and a new segment is appended to
    /// cover exactly the freed remainder. Focus itself is left pointing at
    /// `index` (the now-shorter segment), matching the boundary-slide branch
    /// above, which never moves focus either -- from the user's perspective
    /// this is "make the current segment one character shorter", not "jump
    /// to the new one".
    ///
    /// Refuses (returns `false`), without mutating anything, when:
    /// - `index` is not a real segment (`segment_range` fails), which also
    ///   makes this safe to call on an empty conversion;
    /// - the segment is already a single character, since shrinking it
    ///   further would require producing an empty segment, which the
    ///   `start < end` contract `segment_range` and the rest of this module
    ///   rely on forbids; or
    /// - `segment_ends` is already holding [`MAX_SEGMENTS`] entries. These
    ///   are fixed-capacity, stack-resident collections with no growth path
    ///   past that bound, so a session already at the cap has no slot left
    ///   for the new segment; refusing here is the only option that is
    ///   neither a panic nor a silent truncation of the conversion.
    fn split_trailing_segment(&mut self, index: usize) -> bool {
        let Some(range) = self.segment_range(index) else {
            return false;
        };
        let mut characters = self.preedit.as_str()[range.clone()].char_indices();
        let Some((last, _)) = characters.next_back() else {
            return false;
        };
        if last == 0 {
            return false;
        }
        // `last` is a byte offset relative to this segment's own slice (see
        // the identical note on the boundary-slide branch above), so the
        // real preedit-relative boundary is `range.start + last`.
        let Some(new_end) = u16::try_from(range.start + last).ok() else {
            return false;
        };
        let Some(&old_end) = self.segment_ends.get(index) else {
            return false;
        };
        // The new segment's end is the old segment's end -- appending it
        // keeps the "last end equals preedit length" invariant intact
        // without needing to touch any other entry, since `index` was
        // already the last one (that is this function's only caller's
        // precondition). `push` is the one point that can fail: once
        // `segment_ends` already holds MAX_SEGMENTS entries there is no
        // capacity for a new segment, and this must refuse rather than
        // panic or drop the conversion's tail silently.
        if self.segment_ends.push(old_end).is_err() {
            return false;
        }
        let Some(boundary) = self.segment_ends.get_mut(index) else {
            // Unreachable: `index` resolved to a live entry a few lines
            // above and this function never removes entries in between, but
            // this stays a refusal rather than an assumption.
            return false;
        };
        *boundary = new_end;
        self.invalidate_resized_rows(index);
        let new_index = index + 1;
        // Both halves of the split have unresolved candidates for their new
        // (shorter) reading text, so neither may keep the old selection or
        // transform: `render_converted_segments`/`commit_converted_segments`
        // in `dispatch.rs` re-derive each segment's reading from
        // `segment_range` fresh on every call, so resetting these to a sane
        // default here is enough for the very next render to show correct
        // candidates for both segments.
        self.segment_selections[index] = 0;
        self.segment_selections[new_index] = 0;
        self.segment_transforms[index] = SegmentTransform::None;
        self.segment_transforms[new_index] = SegmentTransform::None;
        self.segment_transform_cycles[index] = 0;
        self.segment_transform_cycles[new_index] = 0;
        self.selected_candidate = 0;
        true
    }
}

pub(crate) fn text_hash(text: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    text.as_bytes().iter().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

fn is_sentence_boundary(surface: &str) -> bool {
    let trimmed = surface.trim_end();
    trimmed.ends_with(['。', '！', '？', '!', '?'])
        || trimmed.ends_with("です")
        || trimmed.ends_with("ます")
        || trimmed.ends_with("でした")
        || trimmed.ends_with("ました")
}

fn is_cross_commit_boundary(surface: &str) -> bool {
    if surface.trim_end().len() != surface.len() {
        return true;
    }
    let trimmed = surface.trim_end();
    is_sentence_boundary(trimmed) || trimmed.ends_with(['、', '，', ',', '；', ';', '：', ':'])
}

fn prefers_ascii_idle_space(surface: &str) -> bool {
    let mut has_letter = false;
    for character in surface.chars() {
        if character.is_ascii_alphabetic() {
            has_letter = true;
        } else if !character.is_ascii() || character.is_ascii_control() {
            return false;
        }
    }
    has_letter
}

/// The longest prefix of `s` that both fits in `cap` bytes and ends on a
/// UTF-8 character boundary.
///
/// Unlike [`FixedStr::push_str`], which fails atomically rather than ever
/// writing a partial value, this is the one place in the crate that is
/// meant to accept a partial value on purpose (see [`Session::new`]).
fn truncate_to_fit(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let mut end = cap;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A fixed-capacity map from [`SessionId`] to [`Session`], allocation-free
/// once built.
///
/// Backed by exactly [`MAX_SESSIONS`] slots rather than a `HashMap` — this
/// crate's whole point is a bounded footprint per connection (DESIGN 5.7,
/// DESIGN 10's 15 MB budget), and a `HashMap` is exactly the
/// unbounded-growth structure that contradicts it. The slots are not
/// `sakura_proto::FixedVec<(SessionId, Session), N>` either: `FixedVec`
/// requires `T: Copy + Default` so that an empty slot needs no drop
/// handling, and `Session` holds a `FixedStr` (`Clone`, not `Copy`, so that
/// cloning stays an explicit, visible cost — see [`Session`]'s docs). A
/// slice of `Option` needs no such bound and costs nothing extra: a `None`
/// slot is exactly as cheap as an unused `FixedVec` slot would have been.
///
/// The slots live in a boxed slice rather than an inline
/// `[Option<(SessionId, Session)>; MAX_SESSIONS]`. Sixty-four sessions each
/// holding a preedit-sized [`FixedStr`] is ~107 KB, and inline that lands
/// wherever the table is built — including on the 160 KB pipe-worker stack
/// `crate::server` deliberately reserves, which it overflowed. Bounded is
/// the promise; *inline* was never part of it. One allocation happens here,
/// at connection setup, and never again: `SendKey` still touches nothing but
/// already-owned memory, which is what `tests/zero_alloc_dispatch.rs`
/// measures.
#[derive(Debug)]
pub struct SessionTable {
    slots: Box<[Option<(SessionId, Session)>]>,
    len: usize,
    /// The id the *next* `create` will hand out. Monotonic for the whole
    /// life of the table: never reset, never reused, even for an id whose
    /// session has since been deleted (see [`SessionTable::create`]).
    next_id: SessionId,
}

impl SessionTable {
    /// An empty table. Ids handed out by [`SessionTable::create`] start at
    /// 1 — 0 is never a live session id, which lets a caller use 0 as an
    /// "no session" sentinel if it ever needs one without that colliding
    /// with a real id.
    pub fn new() -> Self {
        // Grown through a `Vec` rather than boxing an array literal:
        // `Box::new([...; MAX_SESSIONS])` builds the whole ~107 KB array in
        // the caller's frame first and only then copies it to the heap, and
        // that temporary is what has to not exist here (see the type's
        // docs). `resize_with` writes each slot straight into the heap
        // buffer `with_capacity` already reserved.
        let mut slots = Vec::with_capacity(MAX_SESSIONS);
        slots.resize_with(MAX_SESSIONS, || None);
        SessionTable {
            slots: slots.into_boxed_slice(),
            len: 0,
            next_id: 1,
        }
    }

    /// The number of live sessions.
    pub fn len(&self) -> usize {
        self.len
    }

    /// `true` if no session is live.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Creates a new session for `process_name` and returns its id.
    ///
    /// Fails with [`sakura_proto::ErrorCode::Busy`] once [`MAX_SESSIONS`]
    /// sessions are already live — the table does not evict anything to
    /// make room, because a session belongs to one focused field in one
    /// host application and evicting a live one out from under it would be
    /// exactly the "lose user text" DESIGN 1 rules out.
    pub fn create(&mut self, process_name: &str) -> Result<SessionId, sakura_proto::ErrorCode> {
        if self.len >= MAX_SESSIONS {
            return Err(sakura_proto::ErrorCode::Busy);
        }
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.is_none())
            .expect("len < MAX_SESSIONS guarantees a free slot");
        let id = self.next_id;
        // Saturating, not wrapping: wrapping back to id 1 (or worse, a
        // still-live id) would let a stale request from long ago resolve
        // against an unrelated session that happens to reuse its id. A
        // `u64` counter incremented at most once per `CreateSession` has no
        // real-world path to exhausting this; saturating just means that
        // impossible case fails safely (refuses new sessions) instead of
        // unsafely (aliases an old one).
        self.next_id = self.next_id.saturating_add(1);
        *slot = Some((id, Session::new(process_name)));
        self.len += 1;
        Ok(id)
    }

    /// The session named by `id`, if it is live.
    pub fn get(&self, id: SessionId) -> Option<&Session> {
        self.slots
            .iter()
            .flatten()
            .find(|(sid, _)| *sid == id)
            .map(|(_, session)| session)
    }

    /// A mutable handle to the session named by `id`, if it is live.
    pub fn get_mut(&mut self, id: SessionId) -> Option<&mut Session> {
        self.slots
            .iter_mut()
            .flatten()
            .find(|(sid, _)| *sid == id)
            .map(|(_, session)| session)
    }

    /// Removes the session named by `id`. Returns `true` if it was live.
    ///
    /// The id is never handed back out by a later [`SessionTable::create`]
    /// (see its docs): a stale reply or a delayed request that still names
    /// this id must keep failing with `UnknownSession` forever, not start
    /// resolving against whatever session happens to reuse the number.
    pub fn delete(&mut self, id: SessionId) -> bool {
        for slot in self.slots.iter_mut() {
            if matches!(slot, Some((sid, _)) if *sid == id) {
                *slot = None;
                self.len -= 1;
                return true;
            }
        }
        false
    }

    /// `true` when another live session of the same host executable currently
    /// has a reading. Dual TSF on one pipe uses this when the process-wide
    /// fence is not attached.
    pub(crate) fn peer_is_composing(&self, id: SessionId, process_name: &str) -> bool {
        self.slots.iter().flatten().any(|(sid, session)| {
            *sid != id
                && session.is_composing()
                && session.process_name().eq_ignore_ascii_case(process_name)
        })
    }

    /// Every live session, in slot order.
    pub(crate) fn live_sessions(&self) -> impl Iterator<Item = &Session> {
        self.slots.iter().flatten().map(|(_, session)| session)
    }

    /// Forget local ranking on explicit learning erasure. Keep live compositions
    /// and host undo transactions, but never let an undo revive an erased entry.
    pub(crate) fn clear_commit_caches(&mut self) {
        for (_, session) in self.slots.iter_mut().flatten() {
            session.clear_commit_cache();
        }
    }

    /// Removes every session, without resetting the id counter.
    ///
    /// This is what a new connection starts from (`crate::dispatch`'s
    /// `Dispatcher::reset`, called between connections on the same pipe
    /// instance): the sessions themselves belong to the connection that is
    /// gone, but the id counter keeps counting up regardless, for the same
    /// stale-id-must-not-resolve reason `delete` never reuses one.
    pub fn clear(&mut self) {
        for slot in self.slots.iter_mut() {
            *slot = None;
        }
        self.len = 0;
    }

    /// Allocates a process-wide history session id for every live session.
    /// Used when developer history is hot-attached after sessions already
    /// exist, so records do not collide on the pipe-local protocol session id.
    pub(crate) fn reallocate_history_session_ids<F>(&mut self, mut allocate: F)
    where
        F: FnMut() -> SessionId,
    {
        for slot in self.slots.iter_mut().flatten() {
            slot.1.set_history_session_id(allocate());
        }
    }

    /// Applies settings that are safe to change while a host context remains
    /// alive. The user's current mode and composition are deliberately left
    /// untouched; only the policies that are resolved from the process profile
    /// are refreshed for the next request.
    pub(crate) fn apply_runtime_preferences(
        &mut self,
        preferences: Preferences,
        profiles: &[AppProfile],
        table_changed: bool,
    ) {
        for slot in self.slots.iter_mut().flatten() {
            let resolved =
                resolve_context_preferences(preferences, profiles, slot.1.process_name());
            // The server reapplies the same validated snapshot before every
            // request. Only an effective policy change may invalidate an
            // append-only raw admission; an unconditional suppress here would
            // make the second key of every real composition look edited.
            let raw_policy_changed = table_changed
                || slot.1.input_method != resolved.input_method
                || (!slot.1.converting && slot.1.normalizer != resolved.normalizer)
                || slot.1.space_width != resolved.space_width
                || slot.1.shift_space_behavior != resolved.shift_space_behavior
                || slot.1.conversion_method != resolved.conversion_method
                || slot.1.association_enabled != resolved.association_enabled
                || slot.1.input_support != resolved.input_support
                || slot.1.prediction_enabled != resolved.prediction_enabled
                || slot.1.suggest_accept != resolved.suggest_accept;
            if raw_policy_changed {
                slot.1.suppress_raw_provenance();
            }
            if slot.1.converting {
                // A later reload can also revert a previously deferred change.
                slot.1.deferred_normalizer =
                    (slot.1.normalizer != resolved.normalizer).then_some(resolved.normalizer);
            } else {
                slot.1.normalizer = resolved.normalizer;
            }
            slot.1.space_width = resolved.space_width;
            slot.1.shift_space_behavior = resolved.shift_space_behavior;
            slot.1.input_method = resolved.input_method;
            // Do not alter an active composition's lattice policy halfway
            // through conversion. The new value is picked up by the next
            // idle context; this keeps the candidate snapshot coherent.
            if slot.1.preedit.is_empty() && !slot.1.converting {
                slot.1.conversion_method = resolved.conversion_method;
            }
            slot.1.prediction_enabled = resolved.prediction_enabled;
            slot.1.suggest_accept = resolved.suggest_accept;
            slot.1.association_enabled = resolved.association_enabled;
            if !resolved.association_enabled {
                slot.1.clear_cross_commit_bridge();
            }
            if !resolved.association_enabled
                || preferences.neural_reranker_scope == sakura_core::NeuralRerankerScope::Off
            {
                slot.1.set_continuation_active(false);
            }
            slot.1.input_support = resolved.input_support;
        }
    }
}

impl Default for SessionTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
