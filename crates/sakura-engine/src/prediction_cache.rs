//! Owns per-connection prediction lifetime, projection and retries.
//! The dispatcher borrows one view per key. Probe reads the matching
//! generation without starting work. Only Apply may change the page.
use super::*;
use crate::prediction::PredictionResult;
use std::time::Duration;

const PREDICTION_TIMEOUT: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PredictionCache {
    pub(super) attempted: bool,
    pub(super) explicit_retry_attempted: bool,
    pub(super) session: SessionId,
    pub(super) generation: u64,
    pub(super) has_result: bool,
    result: PredictionResult,
}

/// Cache access granted to one key-resolution pass.
///
/// Apply owns the mutable cache and may refresh it. Probe only borrows the
/// existing result and can make a stale generation appear empty. Keeping the
/// two capabilities in distinct enum variants prevents a future Probe branch
/// from accidentally clearing, filling, or requesting through the live cache,
/// while avoiding a fixed-result clone on every physical test key.
pub(super) enum PredictionCacheWork<'a> {
    Apply(&'a mut PredictionCache),
    Probe {
        cache: &'a PredictionCache,
        stale: bool,
    },
}

impl PredictionCacheWork<'_> {
    pub(super) fn candidates(
        &self,
        session: SessionId,
        generation: u64,
    ) -> Option<&[crate::prediction::PredictionCandidate]> {
        match self {
            Self::Apply(cache) => cache.candidates(session, generation),
            Self::Probe { cache, stale } if !stale => cache.candidates(session, generation),
            Self::Probe { .. } => None,
        }
    }

    fn attempted_for(&self, session: SessionId, generation: u64) -> bool {
        match self {
            Self::Apply(cache) => cache.attempted_for(session, generation),
            Self::Probe { cache, stale } if !stale => cache.attempted_for(session, generation),
            Self::Probe { .. } => false,
        }
    }

    fn explicit_retry_attempted_for(&self, session: SessionId, generation: u64) -> bool {
        match self {
            Self::Apply(cache) => cache.explicit_retry_attempted_for(session, generation),
            Self::Probe { cache, stale } if !stale => {
                cache.explicit_retry_attempted_for(session, generation)
            }
            Self::Probe { .. } => false,
        }
    }

    pub(super) fn clear(&mut self) {
        if let Self::Apply(cache) = self {
            cache.clear();
        }
    }

    pub(super) fn clear_if_session(&mut self, session: SessionId) {
        if let Self::Apply(cache) = self {
            cache.clear_if_session(session);
        }
    }

    pub(super) fn apply_mut(&mut self) -> Option<&mut PredictionCache> {
        match self {
            Self::Apply(cache) => Some(*cache),
            Self::Probe { .. } => None,
        }
    }
}

impl PredictionCache {
    /// Only explicit navigation admits new rows. Preserve every visible
    /// index, and freeze the page once focused (including click targets).
    pub(super) fn include_generated(
        &mut self,
        id: SessionId,
        session: &Session,
        services: &KeyServices<'_>,
        service: &LongConversionService,
    ) {
        let generation = session.prediction_generation;
        if !self.attempted_for(id, generation) {
            return;
        }
        let Some(rows) = service.generated(
            services.long_conversion_owner,
            id,
            generation,
            rerank_input(session),
        ) else {
            return;
        };
        if !self.has_result {
            self.result.reset(0, id, generation);
        }
        self.result.append_generated(session.preedit.as_str(), rows);
        self.has_result = self.project_rows(services.normalizer, session.mode);
    }

    /// Project once, before the cache becomes visible to navigation, click,
    /// digit, history deletion and commit. All of them then share one order.
    fn project_rows(&mut self, normalizer: &Normalizer, mode: Mode) -> bool {
        let candidates = self.result.candidates();
        let Ok(projection) =
            CandidateProjection::build_prefix(candidates.len(), |index, surface| {
                normalizer.normalize_into(candidates[index].surface(), mode, surface)
            })
        else {
            return false;
        };
        self.result.retain_indices(|raw| {
            projection
                .visible_index(raw)
                .and_then(|i| projection.raw_index(i))
                == Some(raw)
        });
        !self.result.is_empty()
    }

    pub(super) fn new() -> Self {
        Self {
            attempted: false,
            explicit_retry_attempted: false,
            session: 0,
            generation: 0,
            has_result: false,
            result: PredictionResult::default(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.attempted = false;
        self.explicit_retry_attempted = false;
        self.session = 0;
        self.generation = 0;
        self.has_result = false;
    }

    pub(super) fn clear_if_session(&mut self, session: SessionId) {
        if self.attempted && self.session == session {
            self.clear();
        }
    }

    pub(super) fn attempted_for(&self, session: SessionId, generation: u64) -> bool {
        self.attempted && self.session == session && self.generation == generation
    }

    fn explicit_retry_attempted_for(&self, session: SessionId, generation: u64) -> bool {
        self.attempted_for(session, generation) && self.explicit_retry_attempted
    }

    pub(super) fn candidates(
        &self,
        session: SessionId,
        generation: u64,
    ) -> Option<&[crate::prediction::PredictionCandidate]> {
        (self.has_result
            && self.result.session() == session
            && self.result.generation() == generation)
            .then(|| self.result.candidates())
    }
}

pub(super) fn prediction_is_eligible(session: &Session, services: &KeyServices<'_>) -> bool {
    session.host_policy().allows_local_worker()
        && services.prediction_enabled
        && services.suggest_accept != SuggestAccept::Disabled
        && services.prediction.is_some()
        && !scope_is_sensitive(session.scope)
        && !session.converting
        && !session.shifted_ascii
        && !session.preedit.is_empty()
        && usize::from(session.cursor) == session.preedit.as_str().chars().count()
}

/// Runs one automatic request, or one bounded explicit retry, for a
/// `(session, generation)` pair. A timeout is remembered as a terminal empty
/// result until the preedit changes; an explicit PredictNext/Prev may reopen
/// that terminal once, but never more than once for the same generation.
pub(super) fn refresh_prediction(
    session_id: SessionId,
    session: &mut Session,
    services: &KeyServices<'_>,
    cache: &mut PredictionCacheWork<'_>,
    policy: ExecutionPolicy,
    explicit_direction: Option<i16>,
) {
    if !prediction_is_eligible(session, services) {
        session.hide_suggestions();
        if policy.allows_prediction_cache_mutation() {
            cache.clear_if_session(session_id);
        }
        return;
    }
    let generation = session.prediction_generation;
    let attempted = cache.attempted_for(session_id, generation);
    let can_retry = explicit_direction.is_some()
        && attempted
        && !cache.explicit_retry_attempted_for(session_id, generation)
        && cache.candidates(session_id, generation).is_none();
    if (!can_retry && attempted) || !policy.allows_prediction_request() {
        return;
    }

    let Some(cache) = cache.apply_mut() else {
        // Probe deliberately has no request or mutation capability. Its
        // immutable view above is sufficient for action-consumption parity.
        return;
    };
    if cache.attempted_for(session_id, generation) {
        // The first automatic request already reached a terminal empty state.
        // This flag is the fixed-capacity owner of the one explicit retry.
        cache.explicit_retry_attempted = true;
    } else {
        cache.attempted = true;
        cache.explicit_retry_attempted = false;
        cache.session = session_id;
        cache.generation = generation;
    }
    let learning_generation = services.learning.map(LearningService::generation);
    cache.has_result = services.prediction.is_some_and(|service| {
        service.request_into(
            session_id,
            generation,
            session.preedit.as_str(),
            session.domain_it_ratio_per_mille(),
            session.input_support,
            scope_is_sensitive(session.scope)
                || !session.scope_classified
                || services.learning.as_ref().is_some_and(|learning| {
                    learning.is_repair_suppressed(session.preedit.as_str())
                }),
            PREDICTION_TIMEOUT,
            &mut cache.result,
        )
    });
    // A clear or commit in another connection may have changed history while
    // the prediction worker was ranking. Never expose a result from the old
    // epoch; the next key gets one bounded retry against current history.
    if services.learning.map(LearningService::generation) != learning_generation {
        cache.clear();
        session.hide_suggestions();
        return;
    }
    let available = cache.has_result
        && cache.result.session() == session_id
        && cache.result.generation() == generation
        && !cache.result.is_empty()
        && cache.project_rows(services.normalizer, session.mode);
    if !available {
        cache.has_result = false;
    }
    session.show_suggestions(available);
}
