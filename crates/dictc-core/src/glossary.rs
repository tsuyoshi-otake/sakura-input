//! Import of smile-chat's Japanese glossary into Sakura overlay entries.

mod reading_owner;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use reading_owner::{standalone_total, Owner, ReadingOwners};

use super::{
    validate_text, ConnectionMatrix, Error, SourceDetail, SourceDetailRelation, SourceEntry,
};
use sakura_core::conversion::ConversionOptions;
use sakura_core::dictionary::DetailRelationKind;
use sakura_core::dictionary::EntryFlags;

const MAX_JSON_DEPTH: usize = 64;
/// Kana input should prefer a native Japanese surface when Mozc already has
/// one. Unmatched English glossary forms remain candidates, but their short
/// strings must not outrank established katakana or kanji spellings solely
/// because the shape default happens to be cheap.
const UNMATCHED_ASCII_COST: i32 = 2_000;
/// When the user's reading is itself the pronunciation of a kana surface, that
/// spelling is a stronger signal than an English or semantic alias attached to
/// the same glossary concept. Keep the adjustment bounded and inside the
/// overlay layer so user/profile/learning costs can still take precedence.
const PHONETIC_SURFACE_BONUS: i32 = 3_000;
/// A glossary reading may take rank two, never rank one, from the word that
/// owns the reading in the pre-overlay dictionary (see
/// `yield_to_upstream_leader`). The first yielding edge's standalone lattice
/// total lands this far above that word -- the margin
/// `data/conversion-priorities.tsv` uses for its homophone rows -- which is
/// less than the extra IT reduction a session with IT context adds, so IT
/// context can still put the glossary word first.
const UPSTREAM_LEADER_MARGIN: i64 = 60;
/// A glossary alias that Mozc does not carry stays at least this far above the
/// word cost of the term it spells (see `price_variants_behind_their_term`).
/// Measured on the shipped glossary: a margin of 0 repairs most conversions
/// that put an alias first, and 70 through 300 repair the same larger set, so
/// the smallest value that keeps the alias strictly behind its term is used.
const VARIANT_MARGIN: i32 = 70;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlossarySense {
    pub definition: String,
    pub reading: Option<String>,
    pub domain: Option<String>,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlossaryTerm {
    pub term: String,
    pub reading: Option<String>,
    pub aliases: Vec<String>,
    pub senses: Vec<GlossarySense>,
    source: Arc<str>,
    line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayDefaults {
    pub katakana_left_id: u16,
    pub katakana_right_id: u16,
    pub ascii_left_id: u16,
    pub ascii_right_id: u16,
    pub base_word_cost: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportReport {
    pub terms: usize,
    pub surfaces: usize,
    pub ascii_aliases: usize,
    pub ascii_only_terms: usize,
    pub matched_to_mozc: usize,
    pub defaulted: usize,
    pub duplicate_surfaces: usize,
    pub gaps: Vec<String>,
    /// Glossary edges re-priced to yield rank one to the word that owns the
    /// reading before the overlay, as `reading/surface: from -> to, below
    /// owner`.
    pub upstream_yields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportResult {
    pub entries: Vec<SourceEntry>,
    pub report: ImportReport,
}

/// Parses one smile-chat `ja_partN.json` array with bounded recursion.
pub fn parse_part(source: &str, text: &str) -> Result<Vec<GlossaryTerm>, Error> {
    Parser::new(source, text).parse_part()
}

/// Converts glossary terms to deduplicated IT overlay entries.
///
/// Exact `(reading, surface)` matches inherit Mozc's grammatical ids and
/// corpus-derived cost. The remainder use explicit shape-specific defaults;
/// the report makes every fallback and missing reading observable. A
/// one-shot import treats `mozc_entries` as the pre-overlay dictionary whose
/// reading owners the overlay must not overturn; see
/// [`Importer::observe_upstream`] and [`Importer::finish`].
pub fn import(
    terms: &[GlossaryTerm],
    mozc_entries: &[SourceEntry],
    connection: &ConnectionMatrix,
    pos_features: &[String],
    defaults: OverlayDefaults,
) -> Result<ImportResult, Error> {
    let mut importer = Importer::new(terms, defaults)?;
    importer.match_mozc(mozc_entries);
    importer.observe_upstream(mozc_entries);
    Ok(importer.finish(connection, pos_features))
}

/// Builds sparse exact-entry detail records from smile-chat's licensed source.
/// Alias strings are retained as aliases.  A keyword becomes a `Related` edge
/// only when it names exactly one glossary term; unresolved or ambiguous
/// keywords are deliberately omitted.  smile-chat has no explicit synonym or
/// antonym field, so this function never fabricates either relationship.
pub fn detail_sources(terms: &[GlossaryTerm], entries: &[SourceEntry]) -> Vec<SourceDetail> {
    let mut term_counts = BTreeMap::<&str, usize>::new();
    for term in terms {
        *term_counts.entry(term.term.as_str()).or_default() += 1;
    }
    // The category lexicon has millions of entries whereas the glossary has
    // thousands of terms. Index only glossary surfaces in one pass instead of
    // scanning every dictionary entry for every term.
    let mut entries_by_surface = BTreeMap::<&str, Vec<&SourceEntry>>::new();
    for entry in entries {
        if !term_counts.contains_key(entry.surface.as_str()) {
            continue;
        }
        entries_by_surface
            .entry(entry.surface.as_str())
            .or_default()
            .push(entry);
    }
    let mut details = Vec::new();
    for term in terms {
        let Some(sense) = term.senses.first() else {
            continue;
        };
        let mut relations = term
            .aliases
            .iter()
            .filter(|alias| !alias.is_empty() && *alias != &term.term)
            .map(|alias| SourceDetailRelation {
                kind: DetailRelationKind::Alias,
                target: alias.clone(),
            })
            .collect::<Vec<_>>();
        for keyword in term.senses.iter().flat_map(|sense| &sense.keywords) {
            if keyword != &term.term && term_counts.get(keyword.as_str()) == Some(&1) {
                relations.push(SourceDetailRelation {
                    kind: DetailRelationKind::Related,
                    target: keyword.clone(),
                });
            }
        }
        let Some(matches) = entries_by_surface.get(term.term.as_str()) else {
            continue;
        };
        for entry in matches {
            details.push(SourceDetail {
                reading: entry.reading.clone(),
                surface: entry.surface.clone(),
                left_id: entry.left_id,
                right_id: entry.right_id,
                description: sense.definition.clone(),
                relations: relations.clone(),
            });
        }
    }
    details
}

/// Incremental glossary importer for processing Mozc's dictionary shards.
///
/// Only the small set of pending glossary candidates is retained between
/// calls. A caller can parse, match, and discard each Mozc shard instead of
/// keeping the complete upstream dictionary in memory.
#[derive(Debug)]
pub struct Importer {
    pending: BTreeMap<String, BTreeMap<String, Pending>>,
    /// Pre-overlay edges that decide which word owns each glossary reading,
    /// the word the glossary must not displace from rank one.
    upstream: ReadingOwners,
    report: ImportReport,
    defaults: OverlayDefaults,
}

impl Importer {
    pub fn new(terms: &[GlossaryTerm], defaults: OverlayDefaults) -> Result<Self, Error> {
        let mut report = ImportReport {
            terms: terms.len(),
            ..ImportReport::default()
        };
        let mut pending = BTreeMap::<String, BTreeMap<String, Pending>>::new();

        for term in terms {
            let raw_reading = term
                .reading
                .as_deref()
                .or_else(|| {
                    term.senses
                        .iter()
                        .find_map(|sense| sense.reading.as_deref())
                })
                .or_else(|| is_kana_text(&term.term).then_some(term.term.as_str()));
            // Glossary definitions are carried by the typed candidate-detail
            // record. Repeating them in the narrow candidate annotation column
            // creates clipped, duplicate prose and unstable visual hierarchy.
            let annotation = String::new();
            let normalized_reading = raw_reading.and_then(normalize_reading);
            if let Some(reading) = normalized_reading.as_deref() {
                insert_pending(
                    &mut pending,
                    &mut report,
                    term,
                    CandidateInput {
                        reading,
                        surface: &term.term,
                        alias: false,
                        synthetic_phonetic: false,
                        annotation: &annotation,
                    },
                )?;
                for alias in &term.aliases {
                    insert_pending(
                        &mut pending,
                        &mut report,
                        term,
                        CandidateInput {
                            reading,
                            surface: alias,
                            alias: true,
                            synthetic_phonetic: false,
                            annotation: &annotation,
                        },
                    )?;
                }
                let has_ascii_spelling = is_ascii_spelling(&term.term)
                    || term.aliases.iter().any(|alias| is_ascii_spelling(alias));
                let has_phonetic_spelling = normalize_reading(&term.term).as_deref()
                    == Some(reading)
                    || term
                        .aliases
                        .iter()
                        .any(|alias| normalize_reading(alias).as_deref() == Some(reading));
                if has_ascii_spelling && !has_phonetic_spelling {
                    let surface = katakana_surface(reading);
                    insert_pending(
                        &mut pending,
                        &mut report,
                        term,
                        CandidateInput {
                            reading,
                            surface: &surface,
                            alias: true,
                            synthetic_phonetic: true,
                            annotation: &annotation,
                        },
                    )?;
                }
            }

            let ascii_aliases = insert_ascii_aliases(&mut pending, &mut report, term, &annotation)?;
            report.ascii_aliases = report.ascii_aliases.saturating_add(ascii_aliases);
            if normalized_reading.is_none() {
                if ascii_aliases == 0 {
                    match raw_reading {
                        Some(raw_reading) => report.gaps.push(format!(
                            "{}: unsupported reading '{}'",
                            term.term, raw_reading
                        )),
                        None => report.gaps.push(format!("{}: missing reading", term.term)),
                    }
                } else {
                    report.ascii_only_terms = report.ascii_only_terms.saturating_add(1);
                }
            }
        }

        let upstream = ReadingOwners::new(pending.keys().map(String::as_str));
        Ok(Self {
            pending,
            upstream,
            report,
            defaults,
        })
    }

    /// Matches one parsed Mozc shard. Repeated calls are deterministic and
    /// retain the lowest-cost exact match across all shards.
    pub fn match_mozc(&mut self, mozc_entries: &[SourceEntry]) {
        for entry in mozc_entries {
            let Some(surfaces) = self.pending.get_mut(entry.reading.as_str()) else {
                continue;
            };
            let Some(candidate) = surfaces.get_mut(entry.surface.as_str()) else {
                continue;
            };
            if candidate
                .matched
                .is_none_or(|matched| entry.word_cost < matched.word_cost)
            {
                candidate.matched = Some(Matched {
                    left_id: entry.left_id,
                    right_id: entry.right_id,
                    word_cost: entry.word_cost,
                });
            }
        }
    }

    /// Retains the pre-overlay dictionary entries (the trimmed Mozc lexicon
    /// and its generated inflections) that spell a glossary reading or part
    /// of one, from which [`Self::finish`] decides who owns each reading.
    /// Like [`Self::match_mozc`] it can be called once per file in any order.
    pub fn observe_upstream(&mut self, entries: &[SourceEntry]) {
        self.upstream.observe(entries);
    }

    /// Prices the overlay. `connection` is the matrix the image ships with
    /// and `pos_features` the Mozc `id.def` taxonomy indexed by class; they
    /// rank each reading's glossary edges against its observed upstream
    /// edges exactly as a context-free conversion of the whole reading would.
    /// Every reading is priced before any yields, so whether one reading has
    /// an owner never depends on the order in which the others yield.
    pub fn finish(self, connection: &ConnectionMatrix, pos_features: &[String]) -> ImportResult {
        let Self {
            pending,
            mut upstream,
            mut report,
            defaults,
        } = self;
        let options = ConversionOptions::default();
        let readings: Vec<(String, Vec<PricedEdge>)> = pending
            .into_iter()
            .map(|(reading, surfaces)| {
                let priced = price_reading(surfaces, &defaults, &mut report);
                (reading, priced)
            })
            .collect();
        for (reading, priced) in &readings {
            for edge in priced {
                upstream.observe_overlay(
                    reading,
                    &edge.surface,
                    edge.left_id,
                    edge.right_id,
                    edge.word_cost,
                );
            }
        }
        let mut entries = Vec::new();
        for (reading, mut priced) in readings {
            let translation_aliases = translation_alias_surfaces(&reading, &priced, &upstream);
            let owner = upstream.owner(&reading, connection, pos_features, &options);
            report.upstream_yields.extend(yield_to_upstream_leader(
                &reading,
                &mut priced,
                owner.as_ref(),
                connection,
                &options,
            ));
            price_variants_behind_their_term(&mut priced);
            for edge in priced {
                let predictive = !translation_aliases.contains(edge.surface.as_str());
                let mut flags = EntryFlags::IT
                    | if predictive {
                        EntryFlags::PREDICTION
                    } else {
                        EntryFlags::PREDICTION_EXCLUDED
                    };
                if edge.yielded {
                    flags = flags | EntryFlags::READING_YIELD;
                }
                entries.push(SourceEntry {
                    reading: reading.clone(),
                    surface: edge.surface,
                    left_id: edge.left_id,
                    right_id: edge.right_id,
                    word_cost: edge.word_cost,
                    prediction_cost: if predictive {
                        edge.word_cost.saturating_add(300)
                    } else {
                        i32::MAX
                    },
                    flags,
                    annotation: edge.candidate.annotation,
                    source: edge.candidate.source,
                    line: edge.candidate.line,
                });
            }
        }
        report.surfaces = entries.len();
        ImportResult { entries, report }
    }
}

/// Shape and phonetic pricing of one reading's glossary surfaces: a Mozc
/// match keeps its classes at a discount, anything else takes the overlay
/// defaults.
fn price_reading(
    surfaces: BTreeMap<String, Pending>,
    defaults: &OverlayDefaults,
    report: &mut ImportReport,
) -> Vec<PricedEdge> {
    let mut priced = Vec::with_capacity(surfaces.len());
    let native_reading = is_native_word_reading(&surfaces);
    for (surface, candidate) in surfaces {
        // A mechanical katakana rendering is only vocabulary evidence
        // when the pinned language corpus independently contains it and the
        // reading is not a native word's. Otherwise native Japanese readings
        // such as `へんすう` would acquire misleading `ヘンスウ` entries.
        if candidate.synthetic_phonetic && (native_reading || candidate.matched.is_none()) {
            continue;
        }
        let (left_id, right_id, base_word_cost) = if let Some(matched) = candidate.matched {
            report.matched_to_mozc += 1;
            (
                matched.left_id,
                matched.right_id,
                matched.word_cost.saturating_sub(400).max(0),
            )
        } else {
            report.defaulted += 1;
            let (left_id, right_id) = if surface.is_ascii() {
                (defaults.ascii_left_id, defaults.ascii_right_id)
            } else {
                (defaults.katakana_left_id, defaults.katakana_right_id)
            };
            let length_cost = i32::try_from(surface.chars().count().min(20))
                .unwrap_or(20)
                .saturating_mul(35);
            let alias_cost = if candidate.alias { 120 } else { 0 };
            let shape_cost = if surface.is_ascii() {
                UNMATCHED_ASCII_COST
            } else {
                0
            };
            (
                left_id,
                right_id,
                defaults
                    .base_word_cost
                    .saturating_add(length_cost)
                    .saturating_add(alias_cost)
                    .saturating_add(shape_cost),
            )
        };
        let word_cost = if candidate.phonetic {
            base_word_cost.saturating_sub(PHONETIC_SURFACE_BONUS).max(0)
        } else {
            base_word_cost
        };
        priced.push(PricedEdge {
            surface,
            candidate,
            left_id,
            right_id,
            word_cost,
            yielded: false,
        });
    }
    priced
}

/// Whether the glossary spells this reading with a kanji word that Mozc reads
/// the same way (`廃止` for `はいし`). The reading then belongs to that native
/// word, and Mozc's row for its katakana echo (`ハイシ`) is not evidence of a
/// loanword: priced with [`PHONETIC_SURFACE_BONUS`], the echo would lead the
/// word itself (Issue #495). A kanji gloss on a loanword's reading (`行` for
/// `ろう`, row) has no such Mozc match.
fn is_native_word_reading(surfaces: &BTreeMap<String, Pending>) -> bool {
    surfaces
        .iter()
        .any(|(surface, candidate)| candidate.matched.is_some() && surface.chars().any(is_han))
}

/// Rule T (Issue #338): the ASCII surfaces of `reading` that are only an
/// English rendering of a Japanese word, so they convert but are not offered
/// as completions. A kana reading whose other surfaces include a kanji word
/// and no katakana-only loanword is the Japanese word's reading; an ASCII
/// glossary surface on it (`Contract` for `けいやく`) would crowd the list with
/// translations of what the user is typing. A reading without a kanji
/// sibling is an abbreviation or a name (`Git`), a katakana-only sibling marks
/// a loanword alias (`Magic` for `マジック`), and a short acronym-shaped
/// surface (`LR`, `Notice`) stays predictive.
///
/// The siblings are the upstream edges retained for the reading plus the
/// glossary's own surfaces, so the result does not depend on the order in which
/// readings are processed.
fn translation_alias_surfaces(
    reading: &str,
    priced: &[PricedEdge],
    upstream: &ReadingOwners,
) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    if !reading.chars().any(is_kana) {
        return aliases;
    }
    let siblings: Vec<&str> = upstream
        .upstream_surfaces(reading)
        .chain(priced.iter().map(|edge| edge.surface.as_str()))
        .collect();
    let has_loanword_sibling = siblings.iter().any(|surface| {
        !is_ascii_like(surface) && !surface.chars().any(is_han) && !surface.chars().any(is_hiragana)
    });
    let has_kanji_sibling = siblings.iter().any(|surface| surface.chars().any(is_han));
    if has_loanword_sibling || !has_kanji_sibling {
        return aliases;
    }
    for edge in priced {
        if is_ascii_like(&edge.surface) && !is_acronym_like(&edge.surface) {
            aliases.insert(edge.surface.clone());
        }
    }
    aliases
}

fn is_kana(character: char) -> bool {
    matches!(character, 'ぁ'..='ゟ' | 'ー')
}

fn is_hiragana(character: char) -> bool {
    matches!(character, 'ぁ'..='ゖ')
}

fn is_han(character: char) -> bool {
    matches!(character, '\u{4e00}'..='\u{9fff}' | '々' | '〆')
}

/// Printable ASCII, with `±` counted as ASCII because glossary terms such as
/// `±1` are typed and read as ASCII.
fn is_ascii_like(surface: &str) -> bool {
    !surface.is_empty()
        && surface
            .chars()
            .all(|character| matches!(character, ' '..='~' | '±'))
}

/// An upper-case initial followed by one to five ASCII letters or digits and no
/// space: the shape of an acronym or a product name rather than a translation.
fn is_acronym_like(surface: &str) -> bool {
    let mut characters = surface.chars();
    matches!(characters.next(), Some('A'..='Z'))
        && (1..=5).contains(&characters.as_str().chars().count())
        && characters.all(|character| character.is_ascii_alphanumeric())
}

/// Canonicalizes glossary pronunciations to the hiragana reading keyed by the
/// runtime trie. Parenthesized disambiguators are metadata, and spaces/middle
/// dots are pronunciation separators, so neither becomes an input keystroke.
pub fn normalize_reading(value: &str) -> Option<String> {
    let mut normalized = String::new();
    for c in value.chars() {
        let c = match c {
            '(' | '（' => break,
            ' ' | '\t' | '\r' | '\n' | '\u{3000}' | '・' | '･' | '/' | '／' => continue,
            'ァ'..='ヶ' => char::from_u32(u32::from(c) - 0x60)?,
            _ => c,
        };
        if !matches!(c, '\u{3040}'..='\u{309f}' | 'ー') {
            return None;
        }
        normalized.push(c);
    }
    (!normalized.is_empty()).then_some(normalized)
}

fn is_kana_text(value: &str) -> bool {
    normalize_reading(value).is_some()
        && value
            .chars()
            .all(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '･'))
}

fn is_ascii_spelling(value: &str) -> bool {
    value.is_ascii()
        && value
            .chars()
            .any(|character| character.is_ascii_alphabetic())
}

/// Produces deterministic keys that can be typed as one all-Shift ASCII run.
/// Spaces cannot be part of a conversion reading because Space starts
/// conversion, so phrase surfaces receive a first-word key as well as a
/// separator-free key. Punctuation is retained in the first key for terms
/// such as `C++` and `CI/CD`; an alphanumeric spelling is added when it is
/// useful and unambiguous.
fn ascii_reading_variants(surface: &str) -> Vec<String> {
    if !is_ascii_spelling(surface) {
        return Vec::new();
    }

    let compact_surface = surface
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .map(|character| character.to_ascii_lowercase())
        .collect::<String>();
    let compact_alphanumeric = compact_surface
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>();
    let first_word = surface
        .split(|character: char| character.is_ascii_whitespace() || matches!(character, '_' | '/'))
        .next()
        .unwrap_or_default()
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect::<String>();

    let mut variants = Vec::with_capacity(3);
    for candidate in [compact_surface, compact_alphanumeric, first_word] {
        if candidate.chars().count() < 2
            || !candidate
                .chars()
                .any(|character| character.is_ascii_alphabetic())
            || variants.iter().any(|existing| existing == &candidate)
        {
            continue;
        }
        variants.push(candidate);
    }
    variants
}

fn katakana_surface(reading: &str) -> String {
    reading
        .chars()
        .map(|character| match character {
            '\u{3041}'..='\u{3096}' => {
                char::from_u32(u32::from(character) + 0x60).unwrap_or(character)
            }
            _ => character,
        })
        .collect()
}

fn insert_pending(
    pending: &mut BTreeMap<String, BTreeMap<String, Pending>>,
    report: &mut ImportReport,
    term: &GlossaryTerm,
    input: CandidateInput<'_>,
) -> Result<(), Error> {
    let CandidateInput {
        reading,
        surface,
        alias,
        synthetic_phonetic,
        annotation,
    } = input;
    validate_text(&term.source, term.line, "surface", surface)?;
    let surfaces = pending.entry(reading.to_string()).or_default();
    if surfaces.contains_key(surface) {
        report.duplicate_surfaces += 1;
        return Ok(());
    }
    surfaces.insert(
        surface.to_string(),
        Pending {
            annotation: annotation.to_string(),
            alias,
            phonetic: normalize_reading(surface).as_deref() == Some(reading),
            synthetic_phonetic,
            source: Arc::clone(&term.source),
            line: term.line,
            matched: None,
        },
    );
    Ok(())
}

fn insert_ascii_aliases(
    pending: &mut BTreeMap<String, BTreeMap<String, Pending>>,
    report: &mut ImportReport,
    term: &GlossaryTerm,
    annotation: &str,
) -> Result<usize, Error> {
    let mut seen = BTreeSet::<(String, String)>::new();
    let mut inserted = 0usize;
    for (surface, is_alias) in std::iter::once((term.term.as_str(), false))
        .chain(term.aliases.iter().map(|alias| (alias.as_str(), true)))
    {
        for (variant_index, reading) in ascii_reading_variants(surface).into_iter().enumerate() {
            if !seen.insert((reading.clone(), surface.to_string())) {
                continue;
            }
            insert_pending(
                pending,
                report,
                term,
                CandidateInput {
                    reading: &reading,
                    surface,
                    alias: is_alias || variant_index != 0,
                    synthetic_phonetic: false,
                    annotation,
                },
            )?;
            inserted = inserted.saturating_add(1);
        }
    }
    Ok(inserted)
}

struct CandidateInput<'a> {
    reading: &'a str,
    surface: &'a str,
    alias: bool,
    synthetic_phonetic: bool,
    annotation: &'a str,
}

#[derive(Debug)]
struct Pending {
    annotation: String,
    alias: bool,
    phonetic: bool,
    synthetic_phonetic: bool,
    source: Arc<str>,
    line: usize,
    matched: Option<Matched>,
}

#[derive(Debug, Clone, Copy)]
struct Matched {
    left_id: u16,
    right_id: u16,
    word_cost: i32,
}

/// One glossary edge after shape and phonetic pricing, before the rank-two
/// rule in [`yield_to_upstream_leader`] has seen its reading.
struct PricedEdge {
    surface: String,
    candidate: Pending,
    left_id: u16,
    right_id: u16,
    word_cost: i32,
    /// Set on every edge of a reading whose owner [`yield_to_upstream_leader`]
    /// keeps first, lifted or not; the entry then carries
    /// [`EntryFlags::READING_YIELD`].
    yielded: bool,
}

impl PricedEdge {
    /// Total at `word_cost`; every glossary edge is tagged `IT`.
    fn total(
        &self,
        word_cost: i32,
        connection: &ConnectionMatrix,
        options: &ConversionOptions,
    ) -> i64 {
        standalone_total(
            connection,
            self.left_id,
            self.right_id,
            i64::from(word_cost).saturating_sub(options.it_boost(word_cost)),
        )
    }
}

/// Applies the rank-two rule to one reading. It acts only when the reading
/// has an owner (see [`ReadingOwners::owner`]) under a surface the glossary
/// does not supply, and the reading's cheapest glossary edge is a Mozc match
/// that ranks at or above it -- the case where the glossary discount on an
/// upstream word, not a glossary-only term, decides rank one. A phonetic
/// cheapest edge, the reading's own sound in katakana (`ヌル`, `リント`),
/// keeps rank one: such a loanword composes into longer IT terms
/// (`ヌルチェック`, `リントエラー`), and a lifted word cost reaches every
/// such composition, not only the reading converted alone. The glossary
/// edges still ranking ahead of [`UPSTREAM_LEADER_MARGIN`] past the owner are
/// then lifted, in their own order, to consecutive totals from that point:
/// the owner keeps rank one, the glossary keeps its internal order right
/// behind it, and an edge already further back keeps its price. Every edge
/// of such a reading, lifted or already behind, is marked so its entry
/// carries [`EntryFlags::READING_YIELD`]: the runtime IT coherence passes
/// would otherwise lift any of them back over the owner when the reading is
/// converted alone (Issue #291). Returns one report line per re-priced edge.
fn yield_to_upstream_leader(
    reading: &str,
    priced: &mut [PricedEdge],
    owner: Option<&Owner>,
    connection: &ConnectionMatrix,
    options: &ConversionOptions,
) -> Vec<String> {
    let Some(owner) = owner else {
        return Vec::new();
    };
    if priced.iter().any(|edge| edge.surface == owner.surface) {
        return Vec::new();
    }
    let mut order: Vec<(i64, usize)> = priced
        .iter()
        .enumerate()
        .map(|(index, edge)| (edge.total(edge.word_cost, connection, options), index))
        .collect();
    order.sort_by(|(left, a), (right, b)| {
        left.cmp(right)
            .then_with(|| priced[*a].surface.cmp(&priced[*b].surface))
    });
    if order.first().is_none_or(|&(total, index)| {
        let candidate = &priced[index].candidate;
        total > owner.total || candidate.matched.is_none() || candidate.phonetic
    }) {
        return Vec::new();
    }
    for edge in priced.iter_mut() {
        edge.yielded = true;
    }
    let mut slot = owner.total.saturating_add(UPSTREAM_LEADER_MARGIN);
    let mut yields = Vec::new();
    for (total, index) in order {
        if total >= slot {
            break;
        }
        let edge = &mut priced[index];
        let lifted = cheapest_cost_at_or_above(edge.word_cost, |word_cost| {
            edge.total(word_cost, connection, options) >= slot
        });
        yields.push(format!(
            "{reading}/{}: {} -> {lifted}, below {}",
            edge.surface, edge.word_cost, owner.surface
        ));
        edge.word_cost = lifted;
        slot = edge.total(lifted, connection, options).saturating_add(1);
    }
    yields
}

/// Keeps a glossary alias behind the term it spells. The shape defaults price
/// an unmatched alias from its length alone, so a short alias such as
/// `設計ドキュメント` undercuts a Mozc-matched compound such as `設計書`, and
/// its default noun classes also connect more cheaply than the compound's own
/// classes; the alias then leads a reading the term was written for. An alias
/// that Mozc does not carry and that is not the reading's own sound in
/// katakana therefore takes the term's left and right classes and a word cost
/// of at least [`VARIANT_MARGIN`] above the term's. A Mozc-attested alias
/// keeps the price Mozc gives it, a phonetic spelling keeps its bonus, and a
/// term spelled in ASCII keeps the Japanese aliases that
/// `UNMATCHED_ASCII_COST` ranks before its English form. It runs after
/// [`yield_to_upstream_leader`], so the term's cost is final; the report
/// lines of that rule keep the prices it set.
fn price_variants_behind_their_term(priced: &mut [PricedEdge]) {
    let mut repriced = Vec::new();
    for (index, edge) in priced.iter().enumerate() {
        let candidate = &edge.candidate;
        if !candidate.alias || candidate.phonetic || candidate.matched.is_some() {
            continue;
        }
        let Some(term) = priced.iter().find(|term| {
            !term.candidate.alias
                && !term.surface.is_ascii()
                && term.candidate.source == candidate.source
                && term.candidate.line == candidate.line
        }) else {
            continue;
        };
        let word_cost = edge
            .word_cost
            .max(term.word_cost.saturating_add(VARIANT_MARGIN));
        repriced.push((index, term.left_id, term.right_id, word_cost));
    }
    for (index, left_id, right_id, word_cost) in repriced {
        let edge = &mut priced[index];
        edge.left_id = left_id;
        edge.right_id = right_id;
        edge.word_cost = word_cost;
    }
}

/// The cheapest word cost at or above `from` that satisfies `ranks_below`,
/// or the type's ceiling when none does. A total never decreases as the
/// word cost rises (the IT reduction is a capped fraction of it), so
/// bisection between `from` and the ceiling finds it.
fn cheapest_cost_at_or_above(from: i32, ranks_below: impl Fn(i32) -> bool) -> i32 {
    if ranks_below(from) {
        return from;
    }
    if !ranks_below(i32::MAX) {
        return i32::MAX;
    }
    let (mut cheap, mut yielding) = (from, i32::MAX);
    while yielding - cheap > 1 {
        let middle = cheap + (yielding - cheap) / 2;
        if ranks_below(middle) {
            yielding = middle;
        } else {
            cheap = middle;
        }
    }
    yielding
}

struct Parser<'a> {
    source: &'a str,
    text: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str, text: &'a str) -> Self {
        Self {
            source,
            text,
            at: 0,
        }
    }

    fn parse_part(mut self) -> Result<Vec<GlossaryTerm>, Error> {
        self.skip_ws();
        self.expect(b'[')?;
        let mut terms = Vec::new();
        self.skip_ws();
        if self.take(b']') {
            self.finish()?;
            return Ok(terms);
        }
        loop {
            terms.push(self.parse_term()?);
            self.skip_ws();
            if self.take(b']') {
                break;
            }
            self.expect(b',')?;
        }
        self.finish()?;
        Ok(terms)
    }

    fn parse_term(&mut self) -> Result<GlossaryTerm, Error> {
        self.skip_ws();
        let line = self.line();
        self.expect(b'{')?;
        let mut term = None;
        let mut reading = None;
        let mut aliases = Vec::new();
        let mut senses = None;
        self.object_fields(|parser, key| {
            match key.as_str() {
                "term" => term = Some(parser.string_value()?),
                "reading" => reading = parser.optional_string()?,
                "aliases" => aliases = parser.string_array()?,
                "senses" => senses = Some(parser.sense_array()?),
                _ => parser.skip_value(0)?,
            }
            Ok(())
        })?;
        let term = term.ok_or_else(|| self.error("glossary entry is missing term"))?;
        if term.is_empty() {
            return Err(self.error("glossary term must not be empty"));
        }
        let senses = senses.ok_or_else(|| self.error("glossary entry is missing senses"))?;
        if senses.is_empty() {
            return Err(self.error("glossary senses must not be empty"));
        }
        Ok(GlossaryTerm {
            term,
            reading,
            aliases,
            senses,
            source: Arc::from(self.source),
            line,
        })
    }

    fn sense_array(&mut self) -> Result<Vec<GlossarySense>, Error> {
        self.skip_ws();
        self.expect(b'[')?;
        let mut senses = Vec::new();
        self.skip_ws();
        if self.take(b']') {
            return Ok(senses);
        }
        loop {
            senses.push(self.parse_sense()?);
            self.skip_ws();
            if self.take(b']') {
                break;
            }
            self.expect(b',')?;
        }
        Ok(senses)
    }

    fn parse_sense(&mut self) -> Result<GlossarySense, Error> {
        self.skip_ws();
        self.expect(b'{')?;
        let mut definition = None;
        let mut reading = None;
        let mut domain = None;
        let mut keywords = Vec::new();
        self.object_fields(|parser, key| {
            match key.as_str() {
                "definition" => definition = Some(parser.string_value()?),
                "reading" => reading = parser.optional_string()?,
                "domain" => domain = parser.optional_string()?,
                "keywords" => keywords = parser.string_array()?,
                _ => parser.skip_value(0)?,
            }
            Ok(())
        })?;
        let definition = definition.ok_or_else(|| self.error("sense is missing definition"))?;
        if definition.is_empty() {
            return Err(self.error("sense definition must not be empty"));
        }
        Ok(GlossarySense {
            definition,
            reading,
            domain,
            keywords,
        })
    }

    fn object_fields(
        &mut self,
        mut field: impl FnMut(&mut Self, String) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.skip_ws();
        if self.take(b'}') {
            return Ok(());
        }
        loop {
            let key = self.string_value()?;
            self.skip_ws();
            self.expect(b':')?;
            field(self, key)?;
            self.skip_ws();
            if self.take(b'}') {
                return Ok(());
            }
            self.expect(b',')?;
        }
    }

    fn string_array(&mut self) -> Result<Vec<String>, Error> {
        self.skip_ws();
        self.expect(b'[')?;
        let mut values = Vec::new();
        self.skip_ws();
        if self.take(b']') {
            return Ok(values);
        }
        loop {
            values.push(self.string_value()?);
            self.skip_ws();
            if self.take(b']') {
                break;
            }
            self.expect(b',')?;
        }
        Ok(values)
    }

    fn optional_string(&mut self) -> Result<Option<String>, Error> {
        self.skip_ws();
        if self.text[self.at..].starts_with("null") {
            self.at += 4;
            Ok(None)
        } else {
            self.string_value().map(Some)
        }
    }

    fn string_value(&mut self) -> Result<String, Error> {
        self.skip_ws();
        self.expect(b'\"')?;
        let mut value = String::new();
        loop {
            let byte = *self
                .text
                .as_bytes()
                .get(self.at)
                .ok_or_else(|| self.error("unterminated JSON string"))?;
            if byte == b'\"' {
                self.at += 1;
                return Ok(value);
            }
            if byte == b'\\' {
                self.at += 1;
                let escape = self
                    .next_byte()
                    .ok_or_else(|| self.error("unterminated JSON escape"))?;
                match escape {
                    b'\"' => value.push('\"'),
                    b'\\' => value.push('\\'),
                    b'/' => value.push('/'),
                    b'b' => value.push('\u{0008}'),
                    b'f' => value.push('\u{000c}'),
                    b'n' => value.push('\n'),
                    b'r' => value.push('\r'),
                    b't' => value.push('\t'),
                    b'u' => {
                        let first = self.hex4()?;
                        let scalar = if (0xd800..=0xdbff).contains(&first) {
                            if self.next_byte() != Some(b'\\') || self.next_byte() != Some(b'u') {
                                return Err(self.error("high surrogate without low surrogate"));
                            }
                            let second = self.hex4()?;
                            if !(0xdc00..=0xdfff).contains(&second) {
                                return Err(self.error("invalid low surrogate"));
                            }
                            0x1_0000
                                + ((u32::from(first) - 0xd800) << 10)
                                + (u32::from(second) - 0xdc00)
                        } else if (0xdc00..=0xdfff).contains(&first) {
                            return Err(self.error("unexpected low surrogate"));
                        } else {
                            u32::from(first)
                        };
                        value.push(
                            char::from_u32(scalar)
                                .ok_or_else(|| self.error("invalid Unicode scalar"))?,
                        );
                    }
                    _ => return Err(self.error("unknown JSON escape")),
                }
                continue;
            }
            if byte < 0x20 {
                return Err(self.error("unescaped control character in JSON string"));
            }
            let c = self.text[self.at..]
                .chars()
                .next()
                .ok_or_else(|| self.error("unterminated JSON string"))?;
            value.push(c);
            self.at += c.len_utf8();
        }
    }

    fn hex4(&mut self) -> Result<u16, Error> {
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self
                .next_byte()
                .and_then(|byte| char::from(byte).to_digit(16))
                .ok_or_else(|| self.error("invalid JSON Unicode escape"))?;
            value = value * 16 + digit as u16;
        }
        Ok(value)
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), Error> {
        if depth >= MAX_JSON_DEPTH {
            return Err(self.error("JSON nesting exceeds 64 levels"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'\"') => {
                self.string_value()?;
            }
            Some(b'{') => {
                self.at += 1;
                self.skip_ws();
                if self.take(b'}') {
                    return Ok(());
                }
                loop {
                    self.string_value()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.take(b'}') {
                        break;
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'[') => {
                self.at += 1;
                self.skip_ws();
                if self.take(b']') {
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.take(b']') {
                        break;
                    }
                    self.expect(b',')?;
                }
            }
            Some(b't') => self.literal("true")?,
            Some(b'f') => self.literal("false")?,
            Some(b'n') => self.literal("null")?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            _ => return Err(self.error("invalid JSON value")),
        }
        Ok(())
    }

    fn literal(&mut self, literal: &str) -> Result<(), Error> {
        if !self.text[self.at..].starts_with(literal) {
            return Err(self.error("invalid JSON literal"));
        }
        self.at += literal.len();
        Ok(())
    }

    fn number(&mut self) -> Result<(), Error> {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'))
        {
            self.at += 1;
        }
        if self.at == start {
            return Err(self.error("invalid JSON number"));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), Error> {
        self.skip_ws();
        if self.at != self.text.len() {
            return Err(self.error("trailing data after JSON array"));
        }
        Ok(())
    }

    fn skip_ws(&mut self) {
        while self
            .peek()
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.at += 1;
        }
    }

    fn expect(&mut self, wanted: u8) -> Result<(), Error> {
        self.skip_ws();
        if self.take(wanted) {
            Ok(())
        } else {
            Err(self.error(format!("expected JSON byte 0x{wanted:02x}")))
        }
    }

    fn take(&mut self, wanted: u8) -> bool {
        if self.peek() == Some(wanted) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let value = self.peek()?;
        self.at += 1;
        Some(value)
    }

    fn line(&self) -> usize {
        self.text.as_bytes()[..self.at]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            + 1
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::at(self.source, self.line(), message)
    }
}
