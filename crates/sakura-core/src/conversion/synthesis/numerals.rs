use sakura_values::{FixedStr, FixedVec, MAX_PREEDIT_BYTES};

use crate::dictionary::{Dictionary, EntryFlags};
use crate::numerals::{
    is_decorative_numeral_char, parse_numeric_prefix, should_emit_numeric_span, NumericSpan,
    NumericStyle, ScaledQuantity, NUMERIC_STYLES,
};

use super::super::{
    dictionary_exact_surface_entry, numeric_form_cost, sort_by_cost, CandidateEvidence,
    CandidateOrigin, CommitBridgeTailStorage, ConversionCandidate, ConversionError,
    ConversionSegment, Converter, GeneratedSurface, NodeSpec, PathEvidence, Surface,
    BARE_KANA_NUMBER_FORM_COST, MAX_GENERATED_SURFACES, NONE, NO_SYSTEM_ENTRY_INDEX,
    NUMBER_FORM_COST,
};

enum QuantityContext {
    Qualifier,
    ContentWord,
    Other,
}

impl Converter {
    // Only consider a whole preceding word. A suffix such as the やく
    // in けいやく is not evidence for an approximate amount.
    fn quantity_context(&self, reading: &str, start: usize) -> QuantityContext {
        let mut index = self.ends_at[start];
        let mut best = i64::MAX;
        let mut context = QuantityContext::Other;
        while index != NONE {
            let node = self.nodes[index];
            if node.best_cost < best
                && matches!(node.surface, Surface::Dictionary { .. } | Surface::User(_))
            {
                best = node.best_cost;
                context = if matches!(node.surface, Surface::Dictionary { repair: None, .. })
                    && matches!(&reading[node.start..start], "やく" | "ごうけい")
                {
                    QuantityContext::Qualifier
                } else if node.right_id >= 500 {
                    QuantityContext::ContentWord
                } else {
                    QuantityContext::Other
                };
            }
            index = node.next_at_end;
        }
        context
    }

    /// Cost of the generated spellings of `reading`, which `span` covers.
    ///
    /// A counter normally proves that kana spells a number, so the forms are
    /// cheap. It proves nothing when the lexicon knows the reading only as an
    /// ordinary word: きゅうしゅう is 九州 and 吸収 there and never 九週, yet
    /// 九週は led きゅうしゅうは (Issue #495). Such forms take the cost of a
    /// number without a counter and stay selectable. A reading with a lexical
    /// number (二時 next to 虹) keeps the cheap forms.
    pub(in crate::conversion) fn generated_form_cost(
        dictionary: &Dictionary<'_>,
        reading: &str,
        span: NumericSpan,
    ) -> Result<i64, ConversionError> {
        let cost = numeric_form_cost(reading, span);
        if span.counter.is_none() {
            return Ok(cost);
        }
        let mut is_word = false;
        dictionary
            .common_prefix_search(reading, |matched| {
                is_word = matched.matched_bytes == reading.len()
                    && !matched.entry.flags.contains(EntryFlags::NON_INITIAL);
                !is_word
            })
            .map_err(ConversionError::Dictionary)?;
        if !is_word {
            return Ok(cost);
        }
        for style in NUMERIC_STYLES {
            let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
            if style.write(span, &mut text).is_ok()
                && dictionary_exact_surface_entry(dictionary, reading, text.as_str(), None)?
                    .is_some()
            {
                return Ok(cost);
            }
        }
        Ok(cost.max(BARE_KANA_NUMBER_FORM_COST))
    }

    /// One additional path for the complete quantity. Leave dictionary and
    /// user paths in the lattice, including alternate numeric spellings.
    pub(in crate::conversion) fn add_scaled_quantity(
        &mut self,
        dictionary: &Dictionary<'_>,
        reading: &str,
        start: usize,
        number: NumericSpan,
        amount: ScaledQuantity,
    ) -> Result<(), ConversionError> {
        // The dictionary's kanji numeral and counter suffix classes.
        const NUMERAL: u16 = 2046;
        const COUNTER: u16 = 2011;
        if self.generated.len() >= MAX_GENERATED_SURFACES
            || dictionary.class_count() <= usize::from(NUMERAL)
        {
            return Ok(());
        }
        // A lexical recipient owns に (彼に十万円). A quantity
        // qualifier or particle allows 二 (約二十万円, 合計で二十万円).
        let context = self.quantity_context(reading, start);
        let starts_with_ni = reading[start..].starts_with('に');
        if starts_with_ni && matches!(context, QuantityContext::ContentWord) {
            return Ok(());
        }
        let end = start + amount.bytes;
        let mut text = FixedStr::new();
        if (amount.explicit_one && text.push_str("一").is_err())
            || NumericStyle::Kanji.write(number, &mut text).is_err()
            || text.push_str(amount.scale).is_err()
            || text.push_str(amount.unit).is_err()
        {
            return Ok(());
        }
        // A lexical 十万円 edge can cost more than a generated
        // 九十万円 starting inside 約. After a quantity qualifier
        // also admit the numeric path with the usual numeral class.
        if !matches!(context, QuantityContext::Qualifier)
            && dictionary_exact_surface_entry(
                dictionary,
                &reading[start..end],
                text.as_str(),
                None,
            )?
            .is_some()
        {
            return Ok(());
        }
        let Ok(index) = u16::try_from(self.generated.len()) else {
            return Ok(());
        };
        self.generated.push(GeneratedSurface {
            text,
            annotation: FixedStr::new(),
            counter: None,
        });
        self.add_node(
            dictionary,
            NodeSpec {
                start,
                end,
                left_id: NUMERAL,
                right_id: COUNTER,
                // に can still be a particle in 合計に十万円. Use the
                // ambiguous spoken-number cost to retain that alternative.
                local_cost: if starts_with_ni && matches!(context, QuantityContext::Qualifier) {
                    numeric_form_cost(&reading[start..end], number)
                } else {
                    NUMBER_FORM_COST
                },
                surface: Surface::Generated(index),
            },
        )
    }

    /// New temporal forms follow the dictionary's number spelling when it
    /// exists (十 + 週間, 十三 + 時間). Rewriting the unit must not itself
    /// impose a new Arabic-versus-kanji preference. Existing calendar forms
    /// and numbers without lexical evidence keep their established order.
    pub(in crate::conversion) fn numeric_styles(
        dictionary: &Dictionary<'_>,
        reading: &str,
        span: NumericSpan,
    ) -> Result<[NumericStyle; 3], ConversionError> {
        let mut styles = NUMERIC_STYLES;
        let Some(counter) = span.counter.filter(|counter| !counter.is_calendar()) else {
            return Ok(styles);
        };
        let number_bytes = span.bytes - counter.reading().len();
        let number_span = NumericSpan {
            counter: None,
            bytes: number_bytes,
            ..span
        };
        let mut preferred = 0;
        let mut cost = i32::MAX;
        for (index, style) in styles.iter().enumerate() {
            let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
            if style.write(number_span, &mut text).is_err() {
                continue;
            }
            if let Some(entry) = dictionary_exact_surface_entry(
                dictionary,
                &reading[..number_bytes],
                text.as_str(),
                None,
            )? {
                if entry.word_cost < cost {
                    cost = entry.word_cost;
                    preferred = index;
                }
            }
        }
        styles[..=preferred].rotate_right(1);
        Ok(styles)
    }

    pub(in crate::conversion) fn prefer_numeric_forms(
        &mut self,
        dictionary: &Dictionary<'_>,
        reading: &str,
    ) -> Result<(), ConversionError> {
        if crate::calendar::date_offset_for_reading(reading).is_some() {
            // Keep generated relative-date alternatives as well as the word
            // itself; せんしゅう also parses as a numeric week reading.
            return Ok(());
        }
        let Some(span) = parse_numeric_prefix(reading) else {
            return Ok(());
        };
        if span.bytes != reading.len() || !should_emit_numeric_span(span) {
            return Ok(());
        }
        let form_cost = Self::generated_form_cost(dictionary, reading, span)?;
        let mut forms = Vec::new();
        for style in Self::numeric_styles(dictionary, reading, span)? {
            let mut text = FixedStr::<MAX_PREEDIT_BYTES>::new();
            if style.write(span, &mut text).is_err() {
                continue;
            }
            forms.push((text, style));
        }
        // A whole-reading dictionary form carries lexical ranking evidence
        // that the generated numeric rewriter does not. Keep generated forms
        // authoritative when no such entry exists (for example 24日), but do
        // not let a cheap synthetic 1日 displace the dictionary's 一日.
        let lexical_form_cost = self
            .candidates
            .iter()
            .filter(|candidate| candidate.system_entry_index().is_some())
            .filter(|candidate| {
                forms
                    .iter()
                    .any(|(form, _)| candidate.text() == form.as_str())
            })
            .map(|candidate| candidate.cost)
            .min();
        if let Some(lexical_cost) = lexical_form_cost {
            for candidate in &mut self.candidates {
                if candidate.path_evidence().generated_edges == 0 {
                    continue;
                }
                let Some(index) = forms
                    .iter()
                    .position(|(form, _)| candidate.text() == form.as_str())
                else {
                    continue;
                };
                candidate.cost = candidate.cost.max(
                    lexical_cost
                        .saturating_add(1)
                        .saturating_add(i64::try_from(index).unwrap_or(0)),
                );
            }
        }
        self.candidates.retain(|candidate| {
            // A word the user registered for exactly this reading is the
            // user's explicit answer (#439). It is lexical evidence the
            // rewriter neither generates nor replaces, so it stays with its
            // own cost, whatever its spelling.
            if candidate.evidence_class() == CandidateEvidence::ExactUser {
                return true;
            }
            let text = candidate.text();
            if text.chars().any(is_decorative_numeral_char) {
                return false;
            }
            forms.iter().any(|(form, _)| text == form.as_str())
                || text == reading
                || candidate.system_entry_index().is_some()
        });
        for (index, (text, style)) in forms.iter().enumerate() {
            if self
                .candidates
                .iter()
                .any(|candidate| candidate.text() == text.as_str())
            {
                continue;
            }
            let mut annotation = FixedStr::new();
            if annotation.push_str(style.annotation()).is_err() {
                continue;
            }
            let mut segments = FixedVec::new();
            let _ = segments.push(ConversionSegment {
                reading_start: 0,
                reading_end: u16::try_from(reading.len())
                    .map_err(|_| ConversionError::ReadingTooLong)?,
                text_start: 0,
                text_end: u16::try_from(text.len()).map_err(|_| ConversionError::OutputTooLong)?,
                left_id: 0,
                right_id: 0,
                flags: EntryFlags::NONE,
                word_count: 1,
                it_word_count: 0,
            });
            self.candidates.push(ConversionCandidate {
                text: text.clone(),
                annotation,
                segments,
                system_entry_index: NO_SYSTEM_ENTRY_INDEX,
                synthetic_exact: false,
                origin: CandidateOrigin::Direct,
                path_evidence: PathEvidence {
                    generated_edges: 1,
                    ..PathEvidence::default()
                },
                generated_day_suffix: false,
                bridge_boundary_kind: None,
                commit_bridge_tail: CommitBridgeTailStorage::default(),
                cross_commit_rescored: false,
                cost: lexical_form_cost.map_or_else(
                    || form_cost.saturating_add(i64::try_from(index).unwrap_or(0)),
                    |lexical_cost| {
                        lexical_cost
                            .saturating_add(1)
                            .saturating_add(i64::try_from(index).unwrap_or(0))
                    },
                ),
            });
        }
        sort_by_cost(&mut self.candidates);
        Ok(())
    }
}
