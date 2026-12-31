//! Space keeps the dictionary selection. Only selectable, distinct whole
//! alternatives are pinned for the opening segment and its live page.
use super::{CandidateEvidence, ConversionCandidate, FixedStr, Mode, Session, MAX_PREEDIT_BYTES};
use crate::initial_selection::protect_final_particle;

pub(super) fn admit(
    session: &Session,
    surface: &str,
    direct: &[ConversionCandidate],
    preferred: usize,
) -> Option<()> {
    let reading = session.preedit.as_str();
    let local = direct.get(preferred)?;
    if session.mode != Mode::Hiragana
        || !reading
            .chars()
            .all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー' | '、' | '。' | '！' | '？'))
        || session
            .correction_trail()
            .retype_rejections(reading)
            .is_some()
        || surface.is_empty()
        || surface == reading
        || surface == local.text()
        || direct
            .iter()
            .any(|c| c.evidence_class() == CandidateEvidence::ExactUser)
        || local.path_evidence().user_edges != 0
        // A tagged homophone within an ordinary sentence is not proof
        // that the whole sentence is a technical identifier (#524).
        || (local.segments().iter().any(|s| s.it_word_count != 0)
            && (local.evidence_class()==CandidateEvidence::ExactSystem
                || local.text().chars().any(|c| c.is_ascii_alphanumeric())))
        || matches!(
            local.evidence_class(),
            CandidateEvidence::Generated
                | CandidateEvidence::Repair(_)
                | CandidateEvidence::MixedRepair
        )
    {
        return None;
    }

    let matched = direct
        .iter()
        .position(|candidate| candidate.text() == surface);
    let first = direct.first()?;
    // An unseen surface has no POS. Treat a single replacement kanji as
    // potentially nominal for the final-particle protection (#488).
    let right = matched.and_then(|i| direct[i].segments().last().map(|s| s.right_id));
    if protect_final_particle(
        reading,
        first.text(),
        first.segments().last().map(|s| s.right_id),
        surface,
        right.or(Some(1851)),
    ) {
        return None;
    }
    if let Some(index) = matched {
        let candidate = &direct[index];
        if !matches!(
            candidate.evidence_class(),
            CandidateEvidence::ExactSystem
                | CandidateEvidence::CompositeLexical
                | CandidateEvidence::Fallback
        ) {
            return None;
        }
        return Some(());
    }

    let mut normalized = FixedStr::<MAX_PREEDIT_BYTES>::new();
    session
        .normalizer
        .normalize_into(surface, session.mode, &mut normalized)
        .ok()?;
    if normalized.is_empty() {
        return None;
    }
    Some(())
}
