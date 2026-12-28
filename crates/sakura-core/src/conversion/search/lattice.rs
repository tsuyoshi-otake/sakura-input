use sakura_values::{FixedStr, MAX_PREEDIT_BYTES};

use crate::dictionary::{Dictionary, Entry, EntryFlags};
use crate::input_repair::{
    allows_system_entry, collect_repair_variants, english_spelling_katakana_reading, RepairKind,
    COMMIT_HISTORY_PENALTY, ENGLISH_KATAKANA_PENALTY, EXACT_SPAN_REPAIR_PENALTY,
    MAX_REPAIR_VARIANTS,
};
use crate::numerals::{parse_numeric_prefix, YearSuffix};
use crate::preferences::ConversionMethod;
use crate::user_dictionary::UserDictionary;

use super::super::ranking::homophone::HomophoneHint;
use super::super::{
    connection_cost, final_particle_connection, function_word_start_cost, noun_covers_reading,
    ordinal_prefix_cost, synthetic_run_cost, ClosingParticle, ConversionError, ConversionOptions,
    Converter, LeftContextId, RightContextId, Surface, BASE_DICTIONARY_EDGES_PER_READING,
    COUNTER_FORMS, COUNTER_WORD_COST, DEFAULT_NOUN_ID, DIGIT_NOUN_ID, FALLBACK_WORD_COST,
    KATAKANA_BASE_COST, KATAKANA_COST_PER_CHAR, MAX_DICTIONARY_SURFACES_PER_READING, NONE,
    RUN_BASE_COST, RUN_COST_PER_CHAR,
};

/// Extra cost of ending the input on a `NON_FINAL` stem (Issue #372). It must
/// clear the margin by which a split such as に + 書い beat 二階 (1,376 in the
/// shipped dictionary) while the stem stays near the top when the reading is
/// that stem alone (いっ keeps 言っ, 行っ first). Measured on the shipped
/// dictionary: 1,000 left に書い first; 4,000 dropped 言っ below 逸 and 一;
/// 2,000 fixed にかい and kept 言っ first. None changed an accuracy-gate row.
const NON_FINAL_INPUT_END_COST: i64 = 2_000;

/// The per-reading-length cap on dictionary edges: the historical baseline
/// rows first, then one edge per distinct surface up to
/// [`MAX_DICTIONARY_SURFACES_PER_READING`].
///
/// The seen-surface set is converter-owned scratch, not a stack local. It used
/// to be an inline `[u32; MAX_DICTIONARY_SURFACES_PER_READING]`, which was 64
/// bytes while that bound was 12 and became 1,040 bytes when #94/#95 tied it
/// to `MAX_CONVERSION_CANDIDATES`. A `Copy` struct that large is materialised
/// once per `new` and once per move in an unoptimised build, and `build_lattice`
/// constructed one for every reading start. The reservation this spends is the
/// conversion worker's stack, which `worker_locals_fit_the_reserved_stack` in
/// `sakura-engine` bounds and which multiplies by `MAX_INSTANCES` threads.
///
/// Both constraints have to hold at once: keep this struct a few words wide so
/// the lattice frame stays small, and keep the capacity in the converter's
/// process-lifetime arena so the conversion path itself never allocates —
/// `conversion_into_reused_candidate_buffers_allocates_nothing` in
/// `sakura-engine` fails the moment a reading start reserves a fresh one.
#[derive(Debug)]
pub(in crate::conversion) struct DictionaryEdgeBudget {
    baseline_edges: usize,
    surfaces: Vec<u32>,
}

impl DictionaryEdgeBudget {
    /// Called once per converter slot, off the conversion path.
    pub(in crate::conversion) fn new() -> Self {
        Self {
            baseline_edges: 0,
            surfaces: Vec::with_capacity(MAX_DICTIONARY_SURFACES_PER_READING),
        }
    }

    pub(in crate::conversion) fn reset(&mut self) {
        self.baseline_edges = 0;
        // `clear` keeps the capacity reserved in `new`, and `admit` only ever
        // pushes below `MAX_DICTIONARY_SURFACES_PER_READING`, so no reading
        // start can force a reallocation.
        self.surfaces.clear();
    }

    pub(in crate::conversion) fn admit(&mut self, surface_id: u32) -> bool {
        let known_surface = self.surfaces.contains(&surface_id);
        if self.baseline_edges < BASE_DICTIONARY_EDGES_PER_READING {
            self.baseline_edges += 1;
            if !known_surface && self.surfaces.len() < MAX_DICTIONARY_SURFACES_PER_READING {
                self.surfaces.push(surface_id);
            }
            return true;
        }
        if known_surface || self.surfaces.len() >= MAX_DICTIONARY_SURFACES_PER_READING {
            return false;
        }
        self.surfaces.push(surface_id);
        true
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::conversion) struct Node {
    pub(in crate::conversion) start: usize,
    pub(in crate::conversion) end: usize,
    pub(in crate::conversion) left_id: u16,
    pub(in crate::conversion) right_id: u16,
    pub(in crate::conversion) local_cost: i64,
    pub(in crate::conversion) best_cost: i64,
    pub(in crate::conversion) best_previous: usize,
    pub(in crate::conversion) suffix_cost: i64,
    pub(in crate::conversion) next_from_start: usize,
    pub(in crate::conversion) next_at_end: usize,
    pub(in crate::conversion) surface: Surface,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::conversion) struct NodeSpec {
    pub(in crate::conversion) start: usize,
    pub(in crate::conversion) end: usize,
    pub(in crate::conversion) left_id: u16,
    pub(in crate::conversion) right_id: u16,
    pub(in crate::conversion) local_cost: i64,
    pub(in crate::conversion) surface: Surface,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::conversion) enum CharClass {
    Hiragana,
    Katakana,
    AsciiDigit,
    AsciiLetter,
    Other,
}

pub(in crate::conversion) fn char_class(character: char) -> CharClass {
    match character {
        '\u{3040}'..='\u{309f}' | 'ー' => CharClass::Hiragana,
        '\u{30a0}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' => CharClass::Katakana,
        '0'..='9' => CharClass::AsciiDigit,
        'A'..='Z' | 'a'..='z' => CharClass::AsciiLetter,
        _ => CharClass::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CharRun {
    end: usize,
    chars: usize,
}

/// Whether an entry with `flags` may stand at `start` of a query.
/// `whole_word_keeps_alias` answers [`whole_word_contains`] and runs only for
/// a boundary alias inside the query.
///
/// #306: this is a query-level guard, not a per-span guard. A protected
/// word inside a longer phrase (e.g. あおがわのほとり) may still change.
fn admits_system_boundary<E>(
    flags: EntryFlags,
    start: usize,
    whole_word_keeps_alias: impl FnOnce() -> Result<bool, E>,
) -> Result<bool, E> {
    if start == 0 {
        Ok(!flags.contains(EntryFlags::NON_INITIAL))
    } else if flags.contains(EntryFlags::BOUNDARY_ALIAS) {
        whole_word_keeps_alias()
    } else {
        Ok(true)
    }
}

/// Whether some system word reads exactly `reading` and is spelled with
/// `alias`. 石川 keeps the 川 alias in いしがわ. An exact reading spelled any
/// other way is evidence against the alias: 会社側 alone used to admit it and
/// then lose かいしゃがわ to 会社 + 川 (Issue #495).
fn whole_word_contains(
    dictionary: &Dictionary<'_>,
    reading: &str,
    alias: Entry,
) -> Result<bool, crate::dictionary::Error> {
    let mut alias_text = FixedStr::<MAX_PREEDIT_BYTES>::new();
    dictionary.write_surface(alias, &mut alias_text)?;
    let mut found = false;
    let mut failure = None;
    dictionary.common_prefix_search(reading, |matched| {
        if matched.matched_bytes != reading.len() {
            return true;
        }
        let mut word = FixedStr::<MAX_PREEDIT_BYTES>::new();
        match dictionary.write_surface(matched.entry, &mut word) {
            Ok(()) => found = word.as_str().contains(alias_text.as_str()),
            Err(error) => failure = Some(error),
        }
        !found && failure.is_none()
    })?;
    failure.map_or(Ok(found), Err)
}

fn char_run(reading: &str, start: usize) -> CharRun {
    let mut characters = reading[start..].char_indices();
    let Some((_, first)) = characters.next() else {
        return CharRun {
            end: start,
            chars: 0,
        };
    };
    let class = char_class(first);
    let mut end = start + first.len_utf8();
    let mut count = 1usize;
    for (relative, character) in characters {
        if char_class(character) != class {
            break;
        }
        end = start + relative + character.len_utf8();
        count += 1;
    }
    CharRun { end, chars: count }
}

/// Whether `user_dictionary` holds a word whose complete reading is `span`.
fn user_defines_reading(user_dictionary: &UserDictionary, span: &str) -> bool {
    let mut defined = false;
    user_dictionary.common_prefix_search(span, |matched_bytes, _| {
        defined = matched_bytes == span.len();
        !defined
    });
    defined
}

impl Converter {
    pub(in crate::conversion) fn reset(&mut self, reading_len: usize) {
        self.nodes.clear();
        self.states.clear();
        self.queue.clear();
        self.path.clear();
        self.candidates.clear();
        self.generated.clear();
        self.starts_at[..=reading_len].fill(NONE);
        self.ends_at[..=reading_len].fill(NONE);
        self.sequence = 0;
        self.input_len = reading_len;
    }

    /// Cost of the edge from a word ending in `previous_right_id` to the word
    /// `surface` that starts in `left_id` and covers bytes `start..end` of the
    /// reading. The forward pass, the suffix estimate and the N-best search
    /// must price an edge identically, so all three come here.
    pub(in crate::conversion) fn word_edge_cost(
        &self,
        dictionary: &Dictionary<'_>,
        previous_right_id: u16,
        left_id: u16,
        (start, end): (usize, usize),
        surface: Surface,
    ) -> i64 {
        let connection = connection_cost(
            dictionary,
            RightContextId::new(previous_right_id),
            LeftContextId::new(left_id),
        );
        let connection = match surface {
            Surface::Dictionary { .. } => {
                connection.saturating_add(ordinal_prefix_cost(previous_right_id, left_id))
            }
            _ => connection,
        };
        if end != self.input_len || self.open_end {
            return connection;
        }
        let connection = final_particle_connection(connection, previous_right_id, left_id);
        match self.closing_particle {
            // A user's own one-kana word keeps the cost it was registered with.
            Some(particle)
                if end - start == 'ね'.len_utf8()
                    && matches!(surface, Surface::Dictionary { .. })
                    && particle.competes_with(previous_right_id, left_id) =>
            {
                connection.max(connection_cost(
                    dictionary,
                    RightContextId::new(previous_right_id),
                    LeftContextId::new(particle.left_id()),
                ))
            }
            _ => connection,
        }
    }

    /// Cost of the edge from the left context to a word that starts the
    /// reading in `left_id` and ends at byte `end`. The forward pass and the
    /// N-best search share it for the same reason as [`Self::word_edge_cost`].
    pub(in crate::conversion) fn start_edge_cost(
        &self,
        dictionary: &Dictionary<'_>,
        left_id: u16,
        end: usize,
    ) -> i64 {
        let connection = connection_cost(
            dictionary,
            RightContextId::new(self.initial_right_id),
            LeftContextId::new(left_id),
        );
        if self.noun_covers_input && end != self.input_len {
            connection.saturating_add(function_word_start_cost(left_id))
        } else {
            connection
        }
    }

    pub(in crate::conversion) fn build_lattice(
        &mut self,
        dictionary: &Dictionary<'_>,
        user_dictionary: Option<&UserDictionary>,
        reading: &str,
        options: ConversionOptions,
        commit_repairs: &[FixedStr<MAX_PREEDIT_BYTES>],
    ) -> Result<(), ConversionError> {
        self.closing_particle = ClosingParticle::for_reading(reading);
        self.noun_covers_input = false;
        if options.method == ConversionMethod::SingleSegment {
            return self.build_single_segment_lattice(
                dictionary,
                user_dictionary,
                reading,
                options,
                commit_repairs,
            );
        }
        let synthetic_id = if dictionary.class_count() > usize::from(DEFAULT_NOUN_ID) {
            DEFAULT_NOUN_ID
        } else {
            0
        };
        let digit_id = if dictionary.class_count() > usize::from(DIGIT_NOUN_ID) {
            DIGIT_NOUN_ID
        } else {
            synthetic_id
        };
        let mut previous_class = None;
        if self.initial_right_id == 0 && !options.open_end {
            let mut noun_covers_input = false;
            dictionary
                .common_prefix_search(reading, |matched| {
                    noun_covers_input = !matched.entry.flags.contains(EntryFlags::NON_INITIAL)
                        && noun_covers_reading(
                            matched.entry.right_id,
                            &reading[..matched.matched_bytes],
                            &reading[matched.matched_bytes..],
                        );
                    !noun_covers_input
                })
                .map_err(ConversionError::Dictionary)?;
            self.noun_covers_input = noun_covers_input;
        }
        // One slot-owned budget for the whole lattice, reset per reading
        // start: a fresh one per start cost a 1,040-byte stack construction
        // per character before #94/#95, and a heap one would allocate.
        for (start, character) in reading.char_indices() {
            let class = char_class(character);
            let run = char_run(reading, start);
            // A run of Latin letters or ASCII digits is one token the user
            // typed, not a phrase to be segmented. Splitting `24` into `2` +
            // `4` lets a superscript `²` steal the first digit and produce
            // `²4日`. Entries that start at the token and reach at least its
            // end remain available.
            let atomic_token = matches!(class, CharClass::AsciiLetter | CharClass::AsciiDigit);
            let at_token_start = previous_class != Some(class) || !atomic_token;
            previous_class = Some(class);
            let mut last_length = 0usize;
            let mut candidates_for_length = 0usize;
            self.edge_budget.reset();
            let mut failure = None;
            // A manually shortened segment can hide a continuation such
            // as the する of 申告する. Keep its original candidate order.
            let hint = if options.open_end {
                None
            } else {
                HomophoneHint::at(&reading[..start], &reading[start..])
            };
            dictionary
                .common_prefix_search(&reading[start..], |matched| {
                    if atomic_token && (!at_token_start || start + matched.matched_bytes < run.end)
                    {
                        return true;
                    }
                    if !allows_system_entry(
                        options.input_support,
                        options.skip_input_repair,
                        matched.entry.flags,
                    ) {
                        return true;
                    }
                    match admits_system_boundary(matched.entry.flags, start, || {
                        whole_word_contains(dictionary, reading, matched.entry)
                    }) {
                        Ok(true) => {}
                        Ok(false) => return true,
                        Err(error) => {
                            failure = Some(ConversionError::Dictionary(error));
                            return false;
                        }
                    }
                    if matched.matched_bytes != last_length {
                        last_length = matched.matched_bytes;
                        candidates_for_length = 0;
                        self.edge_budget.reset();
                    }
                    if !self.edge_budget.admit(matched.entry.surface_id) {
                        return true;
                    }
                    candidates_for_length += 1;
                    let boost = if matched.entry.flags.contains(EntryFlags::IT) {
                        options.it_boost(matched.entry.word_cost)
                    } else {
                        0
                    };
                    let mut local_cost = i64::from(matched.entry.word_cost).saturating_sub(boost);
                    if let Some(hint) = hint.filter(|h| h.covers(matched.matched_bytes)) {
                        let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
                        if let Err(error) = dictionary.write_surface(matched.entry, &mut text) {
                            failure = Some(ConversionError::Dictionary(error));
                            return false;
                        }
                        let span = &reading[start..start + matched.matched_bytes];
                        local_cost = hint.adjust(span, text.as_str(), local_cost);
                    }
                    // #340: 2年制, 3年制 and 6年制 already have lexical
                    // edges. Give the same course-length cost as a generated
                    // form only when the following school licenses 制.
                    const COURSE_SUFFIX: u16 = 1958;
                    if matched.entry.left_id == DIGIT_NOUN_ID
                        && matched.entry.right_id == COURSE_SUFFIX
                        && parse_numeric_prefix(&reading[start..]).is_some_and(|span| {
                            matched.matched_bytes == span.bytes + "せい".len()
                                && span.year_suffix(&reading[start..])
                                    == Some(YearSuffix::CourseLength)
                        })
                    {
                        // Keep the typed digits ahead of 二年制 and 六年制.
                        let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
                        if let Err(error) = dictionary.write_surface(matched.entry, &mut text) {
                            failure = Some(ConversionError::Dictionary(error));
                            return false;
                        }
                        if text.as_str().strip_suffix("年制")
                            == reading[start..start + matched.matched_bytes]
                                .strip_suffix("ねんせい")
                        {
                            local_cost = local_cost.min(super::super::NUMBER_FORM_COST);
                        }
                    }
                    let Ok(entry_index) = u32::try_from(matched.entry_index) else {
                        return true;
                    };
                    if let Err(error) = self.add_node(
                        dictionary,
                        NodeSpec {
                            start,
                            end: start + matched.matched_bytes,
                            left_id: matched.entry.left_id,
                            right_id: matched.entry.right_id,
                            local_cost,
                            surface: Surface::Dictionary {
                                entry: matched.entry,
                                entry_index,
                                repair: None,
                            },
                        },
                    ) {
                        failure = Some(error);
                        return false;
                    }
                    true
                })
                .map_err(ConversionError::Dictionary)?;
            if let Some(error) = failure {
                return Err(error);
            }

            // Repair edges are best-effort: a full lattice must not fail the
            // conversion when only a typo-correction path ran out of room.
            // The user edges of this start are added below, so a user word
            // for a repaired span is looked up here under the same admission
            // rule those edges use.
            let _ = self.add_local_repair_edges(
                dictionary,
                reading,
                start,
                candidates_for_length,
                options,
                |end| {
                    !(atomic_token && (!at_token_start || end < run.end))
                        && user_dictionary
                            .is_some_and(|user| user_defines_reading(user, &reading[start..end]))
                },
            );

            if let Some(user_dictionary) = user_dictionary {
                let mut user_candidates_for_length = 0usize;
                let mut last_user_length = 0usize;
                let mut user_failure = None;
                user_dictionary.common_prefix_search(
                    &reading[start..],
                    |matched_bytes, entry_index| {
                        if atomic_token && (!at_token_start || start + matched_bytes < run.end) {
                            return true;
                        }
                        if matched_bytes != last_user_length {
                            last_user_length = matched_bytes;
                            user_candidates_for_length = 0;
                        }
                        if user_candidates_for_length >= BASE_DICTIONARY_EDGES_PER_READING {
                            return true;
                        }
                        user_candidates_for_length += 1;
                        let Some(entry) = user_dictionary.entry(entry_index) else {
                            return true;
                        };
                        let left_id = if usize::from(entry.left_id()) < dictionary.class_count() {
                            entry.left_id()
                        } else {
                            0
                        };
                        let right_id = if usize::from(entry.right_id()) < dictionary.class_count() {
                            entry.right_id()
                        } else {
                            0
                        };
                        if let Err(error) = self.add_node(
                            dictionary,
                            NodeSpec {
                                start,
                                end: start + matched_bytes,
                                left_id,
                                right_id,
                                local_cost: i64::from(entry.word_cost()),
                                surface: Surface::User(entry_index),
                            },
                        ) {
                            user_failure = Some(error);
                            return false;
                        }
                        true
                    },
                );
                if let Some(error) = user_failure {
                    return Err(error);
                }
            }

            let character_end = start + character.len_utf8();
            // A typed digit run or `%` is a passthrough, not a kana fallback,
            // so it can precede a dictionary word (`12じかん` -> `12時間`).
            let (fallback_surface, fallback_id) = if class == CharClass::AsciiDigit {
                (Surface::Passthrough, digit_id)
            } else if character == '%' {
                (Surface::Passthrough, synthetic_id)
            } else {
                (Surface::Reading, synthetic_id)
            };
            // Keep ASCII letter/digit runs atomic: a per-character fallback
            // for `2` inside `24` is how a superscript numeral can splice in.
            if !(atomic_token && run.end > character_end) {
                self.add_node(
                    dictionary,
                    NodeSpec {
                        start,
                        end: character_end,
                        left_id: fallback_id,
                        right_id: fallback_id,
                        local_cost: FALLBACK_WORD_COST,
                        surface: fallback_surface,
                    },
                )?;
            }

            if run.end > character_end {
                self.add_node(
                    dictionary,
                    NodeSpec {
                        start,
                        end: run.end,
                        left_id: fallback_id,
                        right_id: fallback_id,
                        local_cost: synthetic_run_cost(RUN_BASE_COST, RUN_COST_PER_CHAR, run.chars),
                        surface: fallback_surface,
                    },
                )?;
            }
            if char_class(character) == CharClass::Hiragana && run.end > character_end {
                self.add_node(
                    dictionary,
                    NodeSpec {
                        start,
                        end: run.end,
                        left_id: synthetic_id,
                        right_id: synthetic_id,
                        local_cost: synthetic_run_cost(
                            KATAKANA_BASE_COST,
                            KATAKANA_COST_PER_CHAR,
                            run.chars,
                        ),
                        surface: Surface::Katakana,
                    },
                )?;
            }
            for (counter_reading, surface) in COUNTER_FORMS {
                if reading[start..].starts_with(counter_reading) {
                    self.add_node(
                        dictionary,
                        NodeSpec {
                            start,
                            end: start + counter_reading.len(),
                            left_id: synthetic_id,
                            right_id: synthetic_id,
                            local_cost: COUNTER_WORD_COST,
                            surface: Surface::Literal(surface),
                        },
                    )?;
                }
            }
            self.add_numeric_forms(dictionary, reading, start, synthetic_id)?;
        }
        // Commit-history repairs are whole-query hints only. Keep them outside
        // the per-character start loop so a full typed match cannot be pasted
        // onto an intermediate suffix span (Issue #63).
        let _ = self.add_commit_repair_edges_for_whole_query(
            dictionary,
            reading,
            options,
            commit_repairs,
        );
        Ok(())
    }

    /// Adds bounded typo-repair and English-spelling edges for one typed span.
    /// Exact dictionary edges keep priority: repair only fills unused slots and
    /// always carries an explicit penalty. Lattice exhaustion drops repair edges
    /// without failing the conversion. Commit-history hints are handled by
    /// [`Self::add_commit_repair_edges_for_whole_query`].
    ///
    /// `user_word_ends_at(end)` answers whether the caller will add a user
    /// dictionary edge over `start..end`. Such a word is the same evidence as
    /// an exact system edge that the user typed a real word (Issue #446), so
    /// a repair of that span pays the same exact-span penalty.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::conversion) fn add_local_repair_edges(
        &mut self,
        dictionary: &Dictionary<'_>,
        reading: &str,
        start: usize,
        exact_edges_for_length: usize,
        options: ConversionOptions,
        user_word_ends_at: impl Fn(usize) -> bool,
    ) -> Result<(), ConversionError> {
        let typed_suffix = &reading[start..];
        let mut support = options.input_support;
        if !support.is_active() || options.skip_input_repair || typed_suffix.is_empty() {
            return Ok(());
        }
        let mut remaining_slots =
            BASE_DICTIONARY_EDGES_PER_READING.saturating_sub(exact_edges_for_length);
        if remaining_slots == 0 {
            return Ok(());
        }

        // Reading-only edit-1 variants are prediction-only until a raw-input
        // provenance path can prove the user's intended key sequence. Keep
        // the shared generator available to prediction, but do not even
        // generate Advanced variants on the ordinary conversion path.
        support.advanced = false;
        let variants = collect_repair_variants(typed_suffix, support, MAX_REPAIR_VARIANTS);
        for variant in variants.iter() {
            if remaining_slots == 0 {
                break;
            }
            let typed_end = start + usize::from(variant.typed_end).min(typed_suffix.len());
            let penalty =
                if self.has_exact_system_edge(start, typed_end) || user_word_ends_at(typed_end) {
                    variant.penalty.saturating_add(EXACT_SPAN_REPAIR_PENALTY)
                } else {
                    variant.penalty
                };
            let added = self.add_repaired_dictionary_edges(
                dictionary,
                variant.repaired.as_str(),
                start,
                typed_end,
                penalty,
                remaining_slots,
                options,
                variant.kind,
                reading,
            )?;
            remaining_slots = remaining_slots.saturating_sub(added);
        }

        if support.english_to_katakana {
            if let Some(katakana) = english_spelling_katakana_reading(typed_suffix) {
                let _ = self.add_repaired_dictionary_edges(
                    dictionary,
                    katakana.as_str(),
                    start,
                    start + typed_suffix.len(),
                    ENGLISH_KATAKANA_PENALTY,
                    remaining_slots,
                    options,
                    RepairKind::EnglishSpelling,
                    reading,
                )?;
            }
        }
        Ok(())
    }

    /// Whether an unrepaired system dictionary edge already spans
    /// `start..end`, i.e. the typed span is itself a dictionary reading. The
    /// exact edges of a start are added before its repair edges, and user
    /// dictionary edges after them, so only system readings are in the
    /// lattice yet; the caller answers for user words separately. A
    /// SPELLING_CORRECTION row is itself a correction of a misspelled reading,
    /// not evidence that the user typed a real word, so it does not count.
    fn has_exact_system_edge(&self, start: usize, end: usize) -> bool {
        let mut next = self.starts_at[start];
        while next != NONE {
            let node = &self.nodes[next];
            if node.end == end
                && matches!(
                    node.surface,
                    Surface::Dictionary { entry, repair: None, .. }
                        if !entry.flags.contains(EntryFlags::SPELLING_CORRECTION)
                )
            {
                return true;
            }
            next = node.next_from_start;
        }
        false
    }

    /// Adds commit-history repair edges for the full query only.
    ///
    /// Invariant (Issue #63): each accepted edge has `start == 0`,
    /// `end == reading.len()`, and was collected for this exact typed reading.
    pub(in crate::conversion) fn add_commit_repair_edges_for_whole_query(
        &mut self,
        dictionary: &Dictionary<'_>,
        reading: &str,
        options: ConversionOptions,
        commit_repairs: &[FixedStr<MAX_PREEDIT_BYTES>],
    ) -> Result<(), ConversionError> {
        let support = options.input_support;
        if !support.is_active()
            || options.skip_input_repair
            || !support.commit_based
            || reading.is_empty()
            || commit_repairs.is_empty()
        {
            return Ok(());
        }
        let mut remaining_slots = BASE_DICTIONARY_EDGES_PER_READING;
        for repaired in commit_repairs {
            if remaining_slots == 0 {
                break;
            }
            if repaired.as_str() == reading {
                continue;
            }
            let added = self.add_repaired_dictionary_edges(
                dictionary,
                repaired.as_str(),
                0,
                reading.len(),
                COMMIT_HISTORY_PENALTY,
                remaining_slots,
                options,
                RepairKind::CommitHistory,
                reading,
            )?;
            remaining_slots = remaining_slots.saturating_sub(added);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::conversion) fn add_repaired_dictionary_edges(
        &mut self,
        dictionary: &Dictionary<'_>,
        repaired: &str,
        start: usize,
        typed_end: usize,
        penalty: i64,
        remaining_slots: usize,
        options: ConversionOptions,
        repair: RepairKind,
        reading: &str,
    ) -> Result<usize, ConversionError> {
        if remaining_slots == 0 || repaired.is_empty() {
            return Ok(0);
        }
        let mut added = 0usize;
        let mut lattice_full = false;
        let mut failure = None;
        let result = dictionary.common_prefix_search(repaired, |matched| {
            if matched.matched_bytes != repaired.len() {
                return true;
            }
            if !allows_system_entry(
                options.input_support,
                options.skip_input_repair,
                matched.entry.flags,
            ) {
                return true;
            }
            match admits_system_boundary(matched.entry.flags, start, || {
                whole_word_contains(dictionary, reading, matched.entry)
            }) {
                Ok(true) => {}
                Ok(false) => return true,
                Err(error) => {
                    failure = Some(error);
                    return false;
                }
            }
            if added >= remaining_slots {
                return false;
            }
            let boost = if matched.entry.flags.contains(EntryFlags::IT) {
                options.it_boost(matched.entry.word_cost)
            } else {
                0
            };
            let local_cost = i64::from(matched.entry.word_cost)
                .saturating_sub(boost)
                .saturating_add(penalty);
            let Ok(entry_index) = u32::try_from(matched.entry_index) else {
                return true;
            };
            match self.add_node(
                dictionary,
                NodeSpec {
                    start,
                    end: typed_end,
                    left_id: matched.entry.left_id,
                    right_id: matched.entry.right_id,
                    local_cost,
                    surface: Surface::Dictionary {
                        entry: matched.entry,
                        entry_index,
                        repair: Some(repair),
                    },
                },
            ) {
                Ok(()) => {
                    added += 1;
                    true
                }
                Err(ConversionError::LatticeFull) => {
                    lattice_full = true;
                    false
                }
                Err(_) => false,
            }
        });
        if lattice_full {
            return Ok(added);
        }
        result
            .and(failure.map_or(Ok(()), Err))
            .map_err(ConversionError::Dictionary)?;
        Ok(added)
    }

    /// Builds the intentionally narrow single-bunsetsu lattice. Restricting
    /// nodes at construction time keeps N-best, learning metadata, and the
    /// candidate UI honest: no multi-segment path is generated and later
    /// hidden merely for presentation.
    pub(in crate::conversion) fn build_single_segment_lattice(
        &mut self,
        dictionary: &Dictionary<'_>,
        user_dictionary: Option<&UserDictionary>,
        reading: &str,
        options: ConversionOptions,
        commit_repairs: &[FixedStr<MAX_PREEDIT_BYTES>],
    ) -> Result<(), ConversionError> {
        let reading_len = reading.len();
        let synthetic_id = if dictionary.class_count() > usize::from(DEFAULT_NOUN_ID) {
            DEFAULT_NOUN_ID
        } else {
            0
        };
        let mut failure = None;
        let mut exact_edges_added = 0usize;
        self.edge_budget.reset();
        dictionary
            .common_prefix_search(reading, |matched| {
                if matched.matched_bytes != reading_len {
                    return true;
                }
                if !allows_system_entry(
                    options.input_support,
                    options.skip_input_repair,
                    matched.entry.flags,
                ) || matched.entry.flags.contains(EntryFlags::NON_INITIAL)
                {
                    return true;
                }
                if !self.edge_budget.admit(matched.entry.surface_id) {
                    return true;
                }
                let boost = if matched.entry.flags.contains(EntryFlags::IT) {
                    options.it_boost(matched.entry.word_cost)
                } else {
                    0
                };
                let local_cost = i64::from(matched.entry.word_cost).saturating_sub(boost);
                let Ok(entry_index) = u32::try_from(matched.entry_index) else {
                    return true;
                };
                if let Err(error) = self.add_node(
                    dictionary,
                    NodeSpec {
                        start: 0,
                        end: reading_len,
                        left_id: matched.entry.left_id,
                        right_id: matched.entry.right_id,
                        local_cost,
                        surface: Surface::Dictionary {
                            entry: matched.entry,
                            entry_index,
                            repair: None,
                        },
                    },
                ) {
                    failure = Some(error);
                    return false;
                }
                exact_edges_added = exact_edges_added.saturating_add(1);
                true
            })
            .map_err(ConversionError::Dictionary)?;
        if let Some(error) = failure {
            return Err(error);
        }
        // The single-segment lattice admits a user edge only over the whole
        // reading; it is added below, after the repair edges.
        let _ = self.add_local_repair_edges(
            dictionary,
            reading,
            0,
            exact_edges_added,
            options,
            |end| {
                end == reading_len
                    && user_dictionary.is_some_and(|user| user_defines_reading(user, reading))
            },
        );
        let _ = self.add_commit_repair_edges_for_whole_query(
            dictionary,
            reading,
            options,
            commit_repairs,
        );

        if let Some(user_dictionary) = user_dictionary {
            let mut user_failure = None;
            user_dictionary.common_prefix_search(reading, |matched_bytes, entry_index| {
                if matched_bytes != reading_len {
                    return true;
                }
                let Some(entry) = user_dictionary.entry(entry_index) else {
                    return true;
                };
                let left_id = if usize::from(entry.left_id()) < dictionary.class_count() {
                    entry.left_id()
                } else {
                    0
                };
                let right_id = if usize::from(entry.right_id()) < dictionary.class_count() {
                    entry.right_id()
                } else {
                    0
                };
                if let Err(error) = self.add_node(
                    dictionary,
                    NodeSpec {
                        start: 0,
                        end: reading_len,
                        left_id,
                        right_id,
                        local_cost: i64::from(entry.word_cost()),
                        surface: Surface::User(entry_index),
                    },
                ) {
                    user_failure = Some(error);
                    return false;
                }
                true
            });
            if let Some(error) = user_failure {
                return Err(error);
            }
        }

        let chars = reading.chars().count();
        self.add_node(
            dictionary,
            NodeSpec {
                start: 0,
                end: reading_len,
                left_id: synthetic_id,
                right_id: synthetic_id,
                local_cost: synthetic_run_cost(RUN_BASE_COST, RUN_COST_PER_CHAR, chars),
                surface: Surface::Reading,
            },
        )?;
        if reading
            .chars()
            .all(|character| char_class(character) == CharClass::Hiragana)
        {
            self.add_node(
                dictionary,
                NodeSpec {
                    start: 0,
                    end: reading_len,
                    left_id: synthetic_id,
                    right_id: synthetic_id,
                    local_cost: synthetic_run_cost(
                        KATAKANA_BASE_COST,
                        KATAKANA_COST_PER_CHAR,
                        chars,
                    ),
                    surface: Surface::Katakana,
                },
            )?;
        }
        for (counter_reading, surface) in COUNTER_FORMS {
            if counter_reading == reading {
                self.add_node(
                    dictionary,
                    NodeSpec {
                        start: 0,
                        end: reading_len,
                        left_id: synthetic_id,
                        right_id: synthetic_id,
                        local_cost: COUNTER_WORD_COST,
                        surface: Surface::Literal(surface),
                    },
                )?;
            }
        }
        self.add_numeric_forms(dictionary, reading, 0, synthetic_id)?;
        Ok(())
    }

    pub(in crate::conversion) fn add_node(
        &mut self,
        dictionary: &Dictionary<'_>,
        spec: NodeSpec,
    ) -> Result<(), ConversionError> {
        if self.nodes.len() >= self.lattice_node_budget {
            return Err(ConversionError::LatticeFull);
        }
        let (best_cost, best_previous) = if spec.start == 0 {
            (
                self.start_edge_cost(dictionary, spec.left_id, spec.end)
                    .saturating_add(spec.local_cost),
                NONE,
            )
        } else {
            let mut previous = self.ends_at[spec.start];
            let mut best_cost = i64::MAX;
            let mut best_previous = NONE;
            while previous != NONE {
                let prior = self.nodes[previous];
                let cost = prior
                    .best_cost
                    .saturating_add(self.word_edge_cost(
                        dictionary,
                        prior.right_id,
                        spec.left_id,
                        (spec.start, spec.end),
                        spec.surface,
                    ))
                    .saturating_add(spec.local_cost);
                if cost < best_cost {
                    best_cost = cost;
                    best_previous = previous;
                }
                previous = prior.next_at_end;
            }
            if best_previous == NONE {
                return Ok(());
            }
            (best_cost, best_previous)
        };
        let index = self.nodes.len();
        self.nodes.push(Node {
            start: spec.start,
            end: spec.end,
            left_id: spec.left_id,
            right_id: spec.right_id,
            local_cost: spec.local_cost,
            best_cost,
            best_previous,
            suffix_cost: i64::MAX,
            next_from_start: self.starts_at[spec.start],
            next_at_end: self.ends_at[spec.end],
            surface: spec.surface,
        });
        self.starts_at[spec.start] = index;
        self.ends_at[spec.end] = index;
        Ok(())
    }

    /// Cost of ending a path on `node`: the end-of-input connection plus
    /// [`NON_FINAL_INPUT_END_COST`] for a `NON_FINAL` stem, or nothing when
    /// the caller marked the reading open-ended
    /// ([`super::super::ConversionOptions::open_end`]).
    pub(in crate::conversion) fn input_end_cost(
        &self,
        dictionary: &Dictionary<'_>,
        node: &Node,
    ) -> i64 {
        if self.open_end {
            return 0;
        }
        let connection = connection_cost(
            dictionary,
            RightContextId::new(node.right_id),
            LeftContextId::new(0),
        );
        match node.surface {
            Surface::Dictionary { entry, .. } if entry.flags.contains(EntryFlags::NON_FINAL) => {
                connection.saturating_add(NON_FINAL_INPUT_END_COST)
            }
            _ => connection,
        }
    }

    pub(in crate::conversion) fn compute_suffix_costs(
        &mut self,
        dictionary: &Dictionary<'_>,
        reading_len: usize,
    ) {
        for index in (0..self.nodes.len()).rev() {
            let node = self.nodes[index];
            self.nodes[index].suffix_cost = if node.end == reading_len {
                self.input_end_cost(dictionary, &node)
            } else {
                let mut next = self.starts_at[node.end];
                let mut best = i64::MAX;
                while next != NONE {
                    let following = self.nodes[next];
                    if following.suffix_cost != i64::MAX {
                        let cost = self
                            .word_edge_cost(
                                dictionary,
                                node.right_id,
                                following.left_id,
                                (following.start, following.end),
                                following.surface,
                            )
                            .saturating_add(following.local_cost)
                            .saturating_add(following.suffix_cost);
                        best = best.min(cost);
                    }
                    next = following.next_from_start;
                }
                best
            };
        }
    }

    pub(in crate::conversion) fn best_final_node(
        &self,
        dictionary: &Dictionary<'_>,
        reading_len: usize,
    ) -> Result<usize, ConversionError> {
        let mut current = self.ends_at[reading_len];
        let mut best = NONE;
        let mut best_cost = i64::MAX;
        while current != NONE {
            let node = self.nodes[current];
            let cost = node
                .best_cost
                .saturating_add(self.input_end_cost(dictionary, &node));
            if cost < best_cost {
                best = current;
                best_cost = cost;
            }
            current = node.next_at_end;
        }
        (best != NONE)
            .then_some(best)
            .ok_or(ConversionError::NoPath)
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::{admits_system_boundary, EntryFlags};

    #[test]
    fn issue_306_admission_truth_table() {
        // All 16 combinations, including both bits set. NON_INITIAL owns
        // start zero; BOUNDARY_ALIAS owns nonzero starts independently.
        for (flags, expected) in [
            (EntryFlags::NONE, [true, true, true, true]),
            (EntryFlags::NON_INITIAL, [false, false, true, true]),
            (EntryFlags::BOUNDARY_ALIAS, [true, true, false, true]),
            (
                EntryFlags::NON_INITIAL | EntryFlags::BOUNDARY_ALIAS,
                [false, false, false, true],
            ),
        ] {
            for ((start, exact), expected) in [(0, false), (0, true), (3, false), (3, true)]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(
                    admits_system_boundary(flags, start, || Ok::<_, ()>(exact)),
                    Ok(expected),
                    "flags={flags:?} start={start} exact={exact}"
                );
            }
        }
    }
}
