//! Optional long-reading reranking through the isolated ONNX worker.
//!
//! The key path only replaces a one-slot request. Dictionary conversion and
//! model inference run on this module's single worker thread. Conversion never
//! waits for it: only an exact owner/session/generation/reading/candidate-set
//! result can be consumed, otherwise the existing local ranking remains final.

use sakura_rerank_proto::{Candidate as WireCandidate, Frame, Limits, Selection};
use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(test)]
use sakura_core::conversion::neural_listwise_choice;
use sakura_core::conversion::{neural_gated_choice, NeuralGateOutcome};
#[cfg(test)]
use sakura_core::CandidateEvidence;
use sakura_core::{ConversionCandidate, ConversionOptions};
use sakura_proto::SessionId;
use sakura_values::Fingerprint;

use crate::dictionary::ConversionService;

/// The engine entry point is also compiled by the separate ime-eval package.
/// Only the engine library owns feature selection for its optional preview.
pub const CONTINUATION_PREVIEW: bool = cfg!(feature = "continuation-preview");

#[cfg(feature = "continuation-preview")]
pub mod preview;

const MINIMUM_LONG_READING_CHARS: usize = 10;
const MINIMUM_SEGMENTED_READING_CHARS: usize = 3;
const WORKER_RESPONSE_TIMEOUT: Duration = Duration::from_millis(500);

use sakura_rerank_proto::continuation::{self, Left};

#[cfg(feature = "continuation-preview")]
fn preview_only(directory: &Path) -> bool {
    directory.file_name() == Some(continuation::DIRECTORY.as_ref())
}

/// Empty context selects the #29 model. The worker and engine choose from
/// the same immutable snapshot and never apply the other model's threshold.
pub(crate) struct RerankInput<'a> {
    pub reading: &'a str,
    pub left: Left,
}

impl RerankInput<'_> {
    fn margin(&self) -> f64 {
        if self.left == Left::EMPTY {
            Selection::LOCAL_OVERRIDE_MARGIN
        } else {
            continuation::CUTOFF
        }
    }

    fn context_hash(&self) -> u64 {
        self.left
            .encoded_bytes()
            .fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
                hash_bytes(hash, &[byte])
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankState {
    NotEligible,
    Queued,
    Ready,
    Applied,
    /// Scored, but the margin gate retained the local choice.
    Kept,
    LocalFallback,
    TimedOut,
    Stale,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestKey {
    owner: u64,
    session: SessionId,
    generation: u64,
    reading_hash: u64,
    reading_bytes: u16,
    context_hash: u64,
}

#[derive(Clone)]
struct WorkRequest {
    key: RequestKey,
    left: Left,
    reading: String,
    options: ConversionOptions,
    /// `false` retains the original long-reading / multi-segment gate.  The
    /// all-normal-conversions setting may opt into otherwise short readings,
    /// but never widens the worker's candidate-count or frame-size limits.
    allow_short_reading: bool,
}

impl std::fmt::Debug for WorkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkRequest(<redacted>)")
    }
}

#[derive(Debug, Clone)]
struct ModelCandidate {
    fingerprint: Fingerprint,
    local_cost: i64,
    text: String,
}

#[derive(Debug, Clone)]
struct CandidateScore {
    fingerprint: Fingerprint,
    log_probability: f32,
}

#[derive(Debug, Clone)]
struct WorkResult {
    key: RequestKey,
    candidate_set: Fingerprint,
    scores: Vec<CandidateScore>,
    state: RerankState,
}

#[derive(Debug)]
struct Shared {
    conversion: Arc<ConversionService>,
    worker_path: PathBuf,
    model_directory: PathBuf,
    pending: Mutex<Option<WorkRequest>>,
    ready: Condvar,
    result: Mutex<Option<WorkResult>>,
    shutdown: AtomicBool,
    next_owner: AtomicU64,
    next_request: AtomicU64,
}

/// Nonblocking request/result side shared by all pipe dispatchers.
#[derive(Debug)]
pub struct LongConversionService {
    shared: Arc<Shared>,
}

impl LongConversionService {
    #[cfg(all(test, feature = "dev-fixtures"))]
    pub(crate) fn test_result_state(&self, generation: u64) -> Option<RerankState> {
        lock(&self.shared.result)
            .as_ref()
            .filter(|r| r.key.generation == generation)
            .map(|r| r.state)
    }

    pub fn allocate_owner(&self) -> u64 {
        self.shared.next_owner.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn schedule(
        &self,
        owner: u64,
        session: SessionId,
        generation: u64,
        input: RerankInput<'_>,
        options: ConversionOptions,
        allow_short_reading: bool,
    ) -> RerankState {
        let reading = input.reading;
        if !reading_is_eligible(reading, allow_short_reading) || reading.len() > u16::MAX as usize {
            return RerankState::NotEligible;
        }
        #[cfg(feature = "continuation-preview")]
        if input.left == Left::EMPTY && preview_only(&self.shared.model_directory) {
            return RerankState::NotEligible;
        }
        let request = WorkRequest {
            key: RequestKey {
                owner,
                session,
                generation,
                reading_hash: fingerprint_bytes(reading.as_bytes()),
                reading_bytes: reading.len() as u16,
                context_hash: input.context_hash(),
            },
            left: input.left,
            reading: reading.to_owned(),
            options,
            allow_short_reading,
        };
        *lock(&self.shared.pending) = Some(request);
        self.shared.ready.notify_one();
        RerankState::Queued
    }

    /// Returns a model-selected candidate only for the exact snapshot. The
    /// caller owns the authoritative learning/cache precedence check and
    /// passes its local choice as `local_index`; the shipped margin gate may
    /// only replace that choice, never reach for a different one.
    pub(crate) fn selection(
        &self,
        owner: u64,
        session: SessionId,
        generation: u64,
        input: RerankInput<'_>,
        local_index: usize,
        candidates: &[ConversionCandidate],
    ) -> Option<usize> {
        let reading = input.reading;
        let expected_key = RequestKey {
            owner,
            session,
            generation,
            reading_hash: fingerprint_bytes(reading.as_bytes()),
            reading_bytes: u16::try_from(reading.len()).ok()?,
            context_hash: input.context_hash(),
        };
        let mut result = lock(&self.shared.result);
        let result = result.as_mut()?;
        if result.state != RerankState::Ready || result.key != expected_key {
            return None;
        }
        let model_count = candidates.len().min(Limits::MAX_CANDIDATES);
        if model_count < 2 || result.scores.len() != model_count {
            return None;
        }
        if result.candidate_set != candidate_set_fingerprint(&candidates[..model_count]) {
            return None;
        }

        for (candidate, score) in candidates[..model_count].iter().zip(&result.scores) {
            if score.fingerprint != candidate_fingerprint(candidate) {
                return None;
            }
            if !score.log_probability.is_finite() {
                return None;
            }
        }
        let scores = &result.scores;
        match neural_gated_choice(
            model_count,
            local_index,
            input.margin(),
            |index| scores[index].log_probability,
            |index| candidates[index].evidence_class().neural_group(),
        ) {
            NeuralGateOutcome::Override(selected) => {
                result.state = RerankState::Applied;
                Some(selected)
            }
            NeuralGateOutcome::KeepLocal => {
                result.state = RerankState::Kept;
                None
            }
            NeuralGateOutcome::Unavailable => {
                result.state = RerankState::LocalFallback;
                None
            }
        }
    }
}

#[cfg(test)]
fn direct_listwise_index(scores: &[CandidateScore]) -> Option<usize> {
    let mut selected = None;
    let mut selected_score = f32::NEG_INFINITY;
    for (index, score) in scores.iter().enumerate() {
        if !score.log_probability.is_finite() {
            return None;
        }
        if selected.is_none() || score.log_probability > selected_score {
            selected = Some(index);
            selected_score = score.log_probability;
        }
    }
    selected
}

/// Owns the bounded worker thread and its exact child-process cleanup.
#[derive(Debug)]
pub struct LongConversionRuntime {
    service: Arc<LongConversionService>,
    thread: Option<JoinHandle<()>>,
}

impl LongConversionRuntime {
    pub fn discover(conversion: Arc<ConversionService>) -> io::Result<Option<Self>> {
        let executable = std::env::current_exe()?;
        let Some(directory) = executable.parent() else {
            return Ok(None);
        };
        let Some((worker, model)) = discover_payload(directory) else {
            return Ok(None);
        };
        Self::start(conversion, worker, model).map(Some)
    }

    pub fn start(
        conversion: Arc<ConversionService>,
        worker_path: PathBuf,
        model_directory: PathBuf,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            conversion,
            worker_path,
            model_directory,
            pending: Mutex::new(None),
            ready: Condvar::new(),
            result: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            next_owner: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
        });
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("sakura-long-conversion".to_owned())
            .spawn(move || worker_loop(worker_shared))?;
        Ok(Self {
            service: Arc::new(LongConversionService { shared }),
            thread: Some(thread),
        })
    }

    pub fn service(&self) -> Arc<LongConversionService> {
        Arc::clone(&self.service)
    }
}

fn discover_payload(directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let worker = directory.join("sakura_neural_worker.exe");
    #[cfg(feature = "continuation-preview")]
    {
        let preview = directory.join("neural").join(continuation::DIRECTORY);
        if preview.is_dir() {
            return (worker.is_file() && preview.join("model.onnx").is_file())
                .then_some((worker, preview));
        }
    }
    let model = directory.join("neural").join("sakura-rerank-tiny-v1");
    (worker.is_file()
        && model.join("model.onnx").is_file()
        && model.join(continuation::MODEL_FILE).is_file()
        && model.join("manifest.json").is_file())
    .then_some((worker, model))
}

impl Drop for LongConversionRuntime {
    fn drop(&mut self) {
        self.service.shared.shutdown.store(true, Ordering::Release);
        self.service.shared.ready.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    let mut process: Option<ProcessClient> = None;
    let mut failures = 0u32;
    let mut retry_after = Instant::now();
    loop {
        let work = {
            let mut pending = lock(&shared.pending);
            while pending.is_none() && !shared.shutdown.load(Ordering::Acquire) {
                pending = shared
                    .ready
                    .wait(pending)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            pending.take()
        };
        let Some(work) = work else { continue };

        let Some(candidates) = build_candidates(&shared.conversion, &work) else {
            publish_terminal(&shared, &work.key, RerankState::LocalFallback);
            continue;
        };
        if Instant::now() < retry_after {
            publish_terminal(&shared, &work.key, RerankState::Failed);
            continue;
        }

        if process.is_none() {
            match ProcessClient::start(&shared.worker_path, &shared.model_directory) {
                Ok(started) => process = Some(started),
                Err(_) => {
                    failures = failures.saturating_add(1);
                    retry_after = Instant::now() + retry_delay(failures, work.key.generation);
                    publish_terminal(&shared, &work.key, RerankState::Failed);
                    continue;
                }
            }
        }

        let request_id = shared.next_request.fetch_add(1, Ordering::Relaxed);
        let response = process.as_mut().expect("process was initialized").score(
            request_id,
            &candidates,
            &work.left.encode(),
        );
        match response {
            Ok(scores) if scores.len() == candidates.len() => {
                failures = 0;
                retry_after = Instant::now();
                *lock(&shared.result) = Some(WorkResult {
                    key: work.key,
                    candidate_set: model_candidate_set_fingerprint(&candidates),
                    scores,
                    state: RerankState::Ready,
                });
            }
            Ok(_) => {
                process = None;
                failures = failures.saturating_add(1);
                retry_after = Instant::now() + retry_delay(failures, work.key.generation);
                publish_terminal(&shared, &work.key, RerankState::Failed);
            }
            Err(state) => {
                process = None;
                failures = failures.saturating_add(1);
                retry_after = Instant::now() + retry_delay(failures, work.key.generation);
                publish_terminal(&shared, &work.key, state);
            }
        }
    }
    drop(process);
}

fn build_candidates(
    conversion: &ConversionService,
    work: &WorkRequest,
) -> Option<Vec<ModelCandidate>> {
    let mut options = work.options;
    options.max_candidates = Limits::MAX_CANDIDATES;
    conversion
        .with_candidates(&work.reading, options, |candidates| {
            if candidates.len() < 2
                || (!work.allow_short_reading
                    && (work.reading.chars().count() < MINIMUM_LONG_READING_CHARS
                        && candidates
                            .first()
                            .map_or(0, |candidate| candidate.segments().len())
                            < 3))
            {
                return None;
            }
            Some(
                candidates
                    .iter()
                    .take(Limits::MAX_CANDIDATES)
                    .map(|candidate| ModelCandidate {
                        fingerprint: candidate_fingerprint(candidate),
                        local_cost: candidate.cost,
                        text: candidate.text().to_owned(),
                    })
                    .collect(),
            )
        })
        .ok()
        .flatten()
}

fn reading_can_have_three_segments(reading: &str) -> bool {
    reading.chars().count() >= MINIMUM_SEGMENTED_READING_CHARS
}

fn reading_is_eligible(reading: &str, allow_short_reading: bool) -> bool {
    !reading.is_empty() && (allow_short_reading || reading_can_have_three_segments(reading))
}

fn publish_terminal(shared: &Shared, key: &RequestKey, state: RerankState) {
    *lock(&shared.result) = Some(WorkResult {
        key: key.clone(),
        candidate_set: 0,
        scores: Vec::new(),
        state,
    });
}

fn retry_delay(failures: u32, salt: u64) -> Duration {
    let exponent = failures.saturating_sub(1).min(5);
    let base_ms = 250u64.saturating_mul(1u64 << exponent);
    let jitter = (salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) * 7;
    Duration::from_millis((base_ms + jitter).min(8_000))
}

struct ProcessClient {
    child: Child,
    input: ChildStdin,
    responses: mpsc::Receiver<Result<WorkerResponse, String>>,
    reader: Option<JoinHandle<()>>,
}

impl ProcessClient {
    fn start(worker_path: &Path, model_directory: &Path) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;

        let mode = "--stdio";
        #[cfg(feature = "continuation-preview")]
        let mode = if preview_only(model_directory) {
            "--preview-stdio"
        } else {
            mode
        };
        let mut child = Command::new(worker_path)
            .arg(mode)
            .arg("--model-dir")
            .arg(model_directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(crate::process_priority::HELPER_CREATION_FLAGS)
            .spawn()?;
        let Some(input) = child.stdin.take() else {
            terminate_child(&mut child);
            return Err(io::Error::other("neural worker stdin was not piped"));
        };
        let Some(mut output) = child.stdout.take() else {
            terminate_child(&mut child);
            return Err(io::Error::other("neural worker stdout was not piped"));
        };
        let (send, responses) = mpsc::channel();
        let reader = match thread::Builder::new()
            .name("sakura-neural-response".to_owned())
            .spawn(move || loop {
                let response = read_worker_response(&mut output).map_err(|error| error.to_string());
                let terminal = response.is_err();
                if send.send(response).is_err() || terminal {
                    break;
                }
            }) {
            Ok(reader) => reader,
            Err(error) => {
                terminate_child(&mut child);
                return Err(error);
            }
        };
        Ok(Self {
            child,
            input,
            responses,
            reader: Some(reader),
        })
    }

    fn score(
        &mut self,
        request_id: u64,
        candidates: &[ModelCandidate],
        context: &[u8],
    ) -> Result<Vec<CandidateScore>, RerankState> {
        let frame =
            encode_request(request_id, candidates, context).map_err(|_| RerankState::Failed)?;
        self.input
            .write_all(&frame)
            .map_err(|_| RerankState::Failed)?;
        self.input.flush().map_err(|_| RerankState::Failed)?;
        let response = match self.responses.recv_timeout(WORKER_RESPONSE_TIMEOUT) {
            Ok(response) => response.map_err(|_| RerankState::Failed)?,
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(RerankState::TimedOut),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RerankState::Failed),
        };
        if response.request_id != request_id || response.status != 0 {
            return Err(RerankState::Failed);
        }
        Ok(response.scores)
    }
}

impl Drop for ProcessClient {
    fn drop(&mut self) {
        terminate_child(&mut self.child);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn terminate_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[derive(Debug)]
struct WorkerResponse {
    request_id: u64,
    status: u16,
    scores: Vec<CandidateScore>,
}

fn encode_request(
    request_id: u64,
    candidates: &[ModelCandidate],
    context: &[u8],
) -> Result<Vec<u8>, String> {
    if candidates.is_empty() || candidates.len() > Limits::MAX_CANDIDATES {
        return Err("neural candidate count is out of bounds".to_owned());
    }
    let candidates = candidates
        .iter()
        .map(|candidate| WireCandidate {
            fingerprint: candidate.fingerprint,
            local_cost: candidate.local_cost.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            text: Cow::Borrowed(candidate.text.as_str()),
        })
        .collect();
    let frame = Frame::Request {
        id: request_id,
        context: Cow::Borrowed(context),
        candidates,
    };
    let mut bytes = Vec::new();
    sakura_rerank_proto::write_frame(&mut bytes, &frame)
        .map_err(|error| format!("neural request encode failed: {error}"))?;
    Ok(bytes)
}
fn read_worker_response(input: &mut impl Read) -> io::Result<WorkerResponse> {
    match sakura_rerank_proto::read_frame(input)? {
        Some(Frame::Response {
            id, status, scores, ..
        }) => Ok(WorkerResponse {
            request_id: id,
            status,
            scores: scores
                .into_iter()
                .map(|score| CandidateScore {
                    fingerprint: score.fingerprint,
                    log_probability: score.value,
                })
                .collect(),
        }),
        Some(Frame::Request { .. }) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected rerank response",
        )),
        None => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing rerank response",
        )),
    }
}
fn candidate_fingerprint(candidate: &ConversionCandidate) -> Fingerprint {
    let mut hash = fingerprint_bytes(candidate.text().as_bytes());
    hash = hash_bytes(hash, &candidate.cost.to_le_bytes());
    hash = hash_bytes(hash, &[candidate.evidence_class().fingerprint_tag()]);
    hash
}

fn candidate_set_fingerprint(candidates: &[ConversionCandidate]) -> Fingerprint {
    candidates
        .iter()
        .fold(0xCBF2_9CE4_8422_2325, |hash, candidate| {
            hash_bytes(hash, &candidate_fingerprint(candidate).to_le_bytes())
        })
}

fn model_candidate_set_fingerprint(candidates: &[ModelCandidate]) -> Fingerprint {
    candidates
        .iter()
        .fold(0xCBF2_9CE4_8422_2325, |hash, candidate| {
            hash_bytes(hash, &candidate.fingerprint.to_le_bytes())
        })
}

fn fingerprint_bytes(bytes: &[u8]) -> u64 {
    hash_bytes(0xCBF2_9CE4_8422_2325, bytes)
}

fn hash_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_is_bounded_and_jittered() {
        assert!(retry_delay(1, 1) >= Duration::from_millis(250));
        assert!(retry_delay(100, 2) <= Duration::from_millis(8_000));
        assert_ne!(retry_delay(2, 1), retry_delay(2, 2));
    }

    #[test]
    fn sakura_scores_select_the_highest_and_keep_first_tie() {
        let scores = [
            CandidateScore {
                fingerprint: 1,
                log_probability: -2.0,
            },
            CandidateScore {
                fingerprint: 2,
                log_probability: 4.0,
            },
            CandidateScore {
                fingerprint: 3,
                log_probability: 4.0,
            },
        ];
        assert_eq!(direct_listwise_index(&scores), Some(1));
        assert_eq!(
            direct_listwise_index(&[CandidateScore {
                fingerprint: 1,
                log_probability: f32::NAN,
            }]),
            None
        );
        assert_eq!(direct_listwise_index(&[]), None);
    }

    #[test]
    fn neural_scores_cannot_cross_protected_candidate_evidence() {
        let evidence = [
            CandidateEvidence::ExactSystem,
            CandidateEvidence::CompositeLexical,
            CandidateEvidence::Generated,
            CandidateEvidence::Repair(sakura_core::RepairKind::CommitHistory),
            CandidateEvidence::Repair(sakura_core::RepairKind::Advanced),
            CandidateEvidence::Fallback,
        ];
        let scores = [
            CandidateScore {
                fingerprint: 1,
                log_probability: -100.0,
            },
            CandidateScore {
                fingerprint: 2,
                log_probability: 100.0,
            },
            CandidateScore {
                fingerprint: 3,
                log_probability: 200.0,
            },
            CandidateScore {
                fingerprint: 4,
                log_probability: 300.0,
            },
            CandidateScore {
                fingerprint: 5,
                log_probability: 400.0,
            },
            CandidateScore {
                fingerprint: 6,
                log_probability: 500.0,
            },
        ];
        assert_eq!(
            neural_listwise_choice(
                evidence.len(),
                |index| scores[index].log_probability,
                |index| evidence[index].neural_group()
            ),
            Some(0),
            "a high score on generated/repair/fallback/composite evidence must not outrank exact"
        );

        let user_and_system = [CandidateEvidence::ExactSystem, CandidateEvidence::ExactUser];
        let user_and_system_scores = [
            CandidateScore {
                fingerprint: 21,
                log_probability: 100.0,
            },
            CandidateScore {
                fingerprint: 22,
                log_probability: -100.0,
            },
        ];
        assert_eq!(
            neural_listwise_choice(
                user_and_system.len(),
                |index| user_and_system_scores[index].log_probability,
                |index| user_and_system[index].neural_group()
            ),
            Some(1),
            "the optional model must not undo user-dictionary authority"
        );

        let composite_only = [
            CandidateEvidence::CompositeLexical,
            CandidateEvidence::Generated,
            CandidateEvidence::Fallback,
        ];
        let composite_scores = [
            CandidateScore {
                fingerprint: 7,
                log_probability: -3.0,
            },
            CandidateScore {
                fingerprint: 8,
                log_probability: 30.0,
            },
            CandidateScore {
                fingerprint: 9,
                log_probability: 40.0,
            },
        ];
        assert_eq!(
            neural_listwise_choice(
                composite_only.len(),
                |index| composite_scores[index].log_probability,
                |index| composite_only[index].neural_group()
            ),
            Some(0),
            "composite lexical candidates may be reranked only when no exact exists"
        );

        let derived_only = [
            CandidateEvidence::Generated,
            CandidateEvidence::Repair(sakura_core::RepairKind::Advanced),
        ];
        assert_eq!(
            neural_listwise_choice(
                derived_only.len(),
                |index| scores[index].log_probability,
                |index| derived_only[index].neural_group()
            ),
            None,
            "derived-only candidate sets keep local order"
        );
    }

    #[test]
    fn discovery_accepts_only_the_complete_sakura_payload() {
        let root = std::env::temp_dir().join(format!(
            "sakura-input-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let legacy = root
            .join("neural")
            .join("deberta-v2-tiny-japanese-char-wwm");
        std::fs::create_dir_all(&legacy).unwrap();
        for name in ["model.onnx", "manifest.json", "vocab.txt"] {
            std::fs::write(legacy.join(name), b"legacy").unwrap();
        }
        std::fs::write(root.join("sakura_neural_worker.exe"), b"worker").unwrap();
        assert!(discover_payload(&root).is_none());

        let sakura = root.join("neural").join("sakura-rerank-tiny-v1");
        std::fs::create_dir_all(&sakura).unwrap();
        std::fs::write(sakura.join("model.onnx"), b"model").unwrap();
        assert!(discover_payload(&root).is_none());
        std::fs::write(sakura.join("manifest.json"), b"manifest").unwrap();
        assert!(discover_payload(&root).is_none());
        std::fs::write(sakura.join(continuation::MODEL_FILE), b"continuation").unwrap();
        assert_eq!(
            discover_payload(&root),
            Some((root.join("sakura_neural_worker.exe"), sakura))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn response_parser_rejects_oversized_frames() {
        let length = ((Limits::MAX_FRAME + 1) as u32).to_le_bytes();
        let mut bytes = length.as_slice();
        assert_eq!(
            read_worker_response(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn precompute_skips_readings_that_cannot_have_three_segments() {
        assert!(!reading_can_have_three_segments("かな"));
        assert!(reading_can_have_three_segments("かな文"));
    }

    #[test]
    fn all_normal_scope_keeps_short_readings_eligible_without_widening_empty_input() {
        assert!(!reading_is_eligible("", true));
        assert!(!reading_is_eligible("かな", false));
        assert!(reading_is_eligible("かな", true));
        assert!(reading_is_eligible("かな文", false));
    }
}

/// `selection` consumes a stored `Ready` result, so the three gate outcomes
/// are exercised through the real service here rather than through the core
/// function alone. Building that snapshot needs a compiled fixture
/// dictionary, which only exists under `dev-fixtures`.
#[cfg(all(test, feature = "dev-fixtures"))]
mod gate_tests {
    use super::*;

    /// Three whole-reading exact candidates in cost order, all in the
    /// strongest neural group.
    fn image() -> &'static [u8] {
        let entries = dictc_core::parse_entries(
            "fixture.tsv",
            "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\nかいしゃ\t会社\t0\t0\t100\t100\t\t\nかいしゃ\t開社\t0\t0\t200\t200\t\t\nかいしゃ\t階下\t0\t0\t300\t300\t\t\n",
        )
        .expect("entries");
        let matrix = dictc_core::parse_connection(
            "matrix.tsv",
            "# license: MIT\nclasses\t1\ndefault\t0\n",
            false,
        )
        .expect("matrix");
        Box::leak(
            dictc_core::compile(&entries, &matrix)
                .expect("compile")
                .into_boxed_slice(),
        )
    }

    fn service() -> LongConversionService {
        LongConversionService {
            shared: Arc::new(Shared {
                conversion: Arc::new(ConversionService::from_static_bytes(image()).unwrap()),
                worker_path: PathBuf::new(),
                model_directory: PathBuf::new(),
                pending: Mutex::new(None),
                ready: Condvar::new(),
                result: Mutex::new(None),
                shutdown: AtomicBool::new(false),
                next_owner: AtomicU64::new(1),
                next_request: AtomicU64::new(1),
            }),
        }
    }

    /// Stores one `Ready` result keyed and fingerprinted against the exact
    /// conversion snapshot `selection` sees, then consumes it once. The
    /// candidate window is capped at three so `log_probabilities` maps
    /// positionally to the three exact candidates.
    fn select(
        service: &LongConversionService,
        reading: &str,
        left: Left,
        local_index: usize,
        log_probabilities: &[f32],
    ) -> (Option<usize>, RerankState) {
        let input = RerankInput { reading, left };
        let options = ConversionOptions {
            max_candidates: 3,
            ..ConversionOptions::default()
        };
        service
            .shared
            .conversion
            .with_candidates(reading, options, |candidates| {
                let model_count = candidates.len().min(Limits::MAX_CANDIDATES);
                assert!(model_count >= 2, "fixture must produce >= 2 candidates");
                assert!(log_probabilities.len() >= model_count);
                *lock(&service.shared.result) = Some(WorkResult {
                    key: RequestKey {
                        owner: 1,
                        session: 7,
                        generation: 3,
                        reading_hash: fingerprint_bytes(reading.as_bytes()),
                        reading_bytes: reading.len() as u16,
                        context_hash: input.context_hash(),
                    },
                    candidate_set: candidate_set_fingerprint(&candidates[..model_count]),
                    scores: candidates[..model_count]
                        .iter()
                        .zip(log_probabilities)
                        .map(|(candidate, log_probability)| CandidateScore {
                            fingerprint: candidate_fingerprint(candidate),
                            log_probability: *log_probability,
                        })
                        .collect(),
                    state: RerankState::Ready,
                });
                let selection =
                    service.selection(1, 7, 3, input, local_index, &candidates[..model_count]);
                (
                    selection,
                    lock(&service.shared.result).as_ref().unwrap().state,
                )
            })
            .expect("fixture conversion")
    }

    #[test]
    fn selection_applies_only_when_the_model_clears_the_margin() {
        let service = service();
        // 3.0 - 0.0 > 1.7: the model's exact-group winner replaces local.
        assert_eq!(
            select(&service, "かいしゃ", Left::EMPTY, 0, &[0.0, 3.0, -1.0]),
            (Some(1), RerankState::Applied)
        );
        // 1.5 - 0.0 < 1.7: same selection signal, different terminal state.
        assert_eq!(
            select(&service, "かいしゃ", Left::EMPTY, 0, &[0.0, 1.5, -1.0]),
            (None, RerankState::Kept)
        );
    }

    #[test]
    fn standard_worker_routes_by_context_and_gates_against_the_local_slot() {
        let service = service();
        let reading = "かいしゃ";
        let options = ConversionOptions::default();
        let schedule =
            |left| service.schedule(1, 7, 3, RerankInput { reading, left }, options, true);
        let left = Left::from_commit("前文");
        assert_eq!(schedule(Left::EMPTY), RerankState::Queued);
        let empty = lock(&service.shared.pending).take().unwrap();
        assert!(empty.left.encode().is_empty());
        assert_eq!(
            select(&service, reading, Left::EMPTY, 1, &[3.0, 1.0, -1.0]),
            (Some(0), RerankState::Applied)
        );
        assert_eq!(schedule(left), RerankState::Queued);
        let work = lock(&service.shared.pending).take().unwrap();
        assert_eq!(work.left.encode(), left.encode());
        let candidates = build_candidates(&service.shared.conversion, &work).unwrap();
        let frame = encode_request(1, &candidates, &work.left.encode()).unwrap();
        let Some(Frame::Request { context, .. }) =
            sakura_rerank_proto::read_frame(&mut frame.as_slice()).unwrap()
        else {
            panic!("expected request")
        };
        assert_eq!(context.as_ref(), left.encode());
        assert_eq!(
            select(&service, reading, left, 1, &[3.0, 1.0, -1.0]),
            (None, RerankState::Kept)
        );
        assert_eq!(
            select(&service, reading, left, 1, &[4.0, 1.0, -1.0]),
            (Some(0), RerankState::Applied)
        );
        lock(&service.shared.result).as_mut().unwrap().state = RerankState::Ready;
        let other = RerankInput {
            reading,
            left: Left::from_commit("別の前文"),
        };
        service
            .shared
            .conversion
            .with_candidates(
                reading,
                ConversionOptions {
                    max_candidates: 3,
                    ..options
                },
                |cs| {
                    assert_eq!(service.selection(1, 7, 3, other, 1, cs), None);
                },
            )
            .unwrap();
    }

    #[test]
    fn selection_keeps_agreement_and_out_of_prefix_local_choices() {
        let service = service();
        // The model's argmax is the local choice itself: kept, not applied.
        assert_eq!(
            select(&service, "かいしゃ", Left::EMPTY, 0, &[3.0, 0.5, -1.0]),
            (None, RerankState::Kept)
        );
        // A local index outside the scored prefix is never overridden.
        assert_eq!(
            select(&service, "かいしゃ", Left::EMPTY, 3, &[0.0, 3.0, -1.0]),
            (None, RerankState::Kept)
        );
    }

    #[test]
    fn selection_falls_back_when_nothing_is_scorable() {
        let service = service();
        // A reading the fixture dictionary does not cover produces only
        // fallback candidates, none of which have a neural group.
        assert_eq!(
            select(&service, "ぬぬぬ", Left::EMPTY, 0, &[0.0, 0.0, 0.0]),
            (None, RerankState::LocalFallback)
        );
    }
}
