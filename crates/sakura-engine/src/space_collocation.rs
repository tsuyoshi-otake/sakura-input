//! First Space after a confirmed noun and particle. Look up the combined
//! reading in the existing system trie. This is evidence for selecting a
//! current row, never a new candidate or a cost for a future conversion.
use crate::session::SessionCrossCommitBridge;
use sakura_core::conversion::{
    MAX_CROSS_COMMIT_CURRENT_BYTES, MAX_CROSS_COMMIT_TAIL_BYTES,
    MAX_CROSS_COMMIT_TAIL_SURFACE_BYTES,
};
use sakura_core::{ConversionCandidate, Dictionary};
use sakura_proto::FixedStr;

const MAX_ENTRIES: usize = 128;

/// A separately committed kana can be a particle even if another analysis
/// was cheaper after the preceding noun. Keep the actual connection class
/// for conversion. This lookup only authorizes carrying a lexical cue.
pub(super) fn particle_class(
    dictionary: &Dictionary<'_>,
    kana: &str,
    right_id: u16,
) -> Option<u16> {
    if SessionCrossCommitBridge::is_particle(right_id) {
        return Some(right_id);
    }
    if kana.len() != 'あ'.len_utf8() || !matches!(kana.chars().next(), Some('ぁ'..='ゖ')) {
        return None;
    }
    let mut found = None;
    let mut remaining = MAX_ENTRIES;
    dictionary
        .common_prefix_search(kana, |hit| {
            if remaining == 0 {
                return false;
            }
            remaining -= 1;
            if SessionCrossCommitBridge::is_particle(hit.entry.right_id) {
                let mut surface = FixedStr::<3>::new();
                if dictionary.write_surface(hit.entry, &mut surface).is_ok()
                    && surface.as_str() == kana
                {
                    found = Some(hit.entry.right_id);
                    return false;
                }
            }
            true
        })
        .ok()?;
    found
}

pub(super) fn selection(
    dictionary: &Dictionary<'_>,
    (prefix, confirmed): (&str, &str),
    reading: &str,
    direct: &[ConversionCandidate],
    preferred: usize,
) -> Option<usize> {
    if reading.is_empty()
        || reading.len() > MAX_CROSS_COMMIT_CURRENT_BYTES
        || !reading.chars().all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー'))
        || direct.len() < 2
        || direct.iter().any(|row| row.path_evidence().user_edges != 0)
    {
        return None;
    }
    let mut combined =
        FixedStr::<{ MAX_CROSS_COMMIT_TAIL_BYTES + MAX_CROSS_COMMIT_CURRENT_BYTES }>::new();
    combined.push_str(prefix).ok()?;
    combined.push_str(reading).ok()?;
    let local = direct.get(preferred)?;
    let head = local.segments().first()?;
    let boundary = prefix.len() + usize::from(head.reading_end);
    let suffix = local.text().get(usize::from(head.text_end)..)?;
    let mut remaining = MAX_ENTRIES;
    let mut choice = None;
    let mut complete = true;
    dictionary
        .common_prefix_search(combined.as_str(), |hit| {
            if remaining == 0 {
                complete = false;
                return false;
            }
            remaining -= 1;
            let whole = hit.matched_bytes == combined.as_str().len();
            if !whole && (hit.matched_bytes != boundary || suffix.is_empty()) {
                return true;
            }
            let mut surface = FixedStr::<
                { MAX_CROSS_COMMIT_TAIL_SURFACE_BYTES + MAX_CROSS_COMMIT_CURRENT_BYTES },
            >::new();
            if dictionary.write_surface(hit.entry, &mut surface).is_err() {
                complete = false;
                return false;
            }
            let Some(target) = surface.as_str().strip_prefix(confirmed) else {
                return true;
            };
            let Some(index) = direct.iter().position(|candidate| {
                // A longer continuation may already have a well-chosen
                // ending. Require the same first reading boundary and
                // preserve every byte of the remaining surface.
                let terminal = if whole {
                    candidate.segments().last()
                } else {
                    candidate.segments().first().filter(|s| {
                        s.reading_end == head.reading_end && usize::from(s.text_end) == target.len()
                    })
                };
                terminal.is_some_and(|s| s.right_id == hit.entry.right_id)
                    && candidate.text().strip_prefix(target)
                        == Some(if whole { "" } else { suffix })
                    && candidate.has_full_system_coverage(reading.len())
            }) else {
                return true;
            };
            // Different POS entries for the same spelling are fine. Two
            // different spellings mean this context did not resolve the tie.
            if choice.is_some_and(|old| old != index) {
                complete = false;
                return false;
            }
            choice = Some(index);
            true
        })
        .ok()?;
    complete.then_some(choice).flatten()
}
