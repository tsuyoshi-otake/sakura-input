//! Explicit developer-mode interaction history.
//!
//! This store is intentionally separate from `learning.rs` and
//! `event_log.rs`. Learning is a ranking input and may be compacted; the
//! engine event log is content-free diagnostics. This module is the opt-in
//! replay source for input/UX development and therefore keeps key events and
//! conversion commits together in their original record format.
//!
//! The key path only builds a bounded record and performs `try_send` into a
//! bounded writer queue. The writer owns all filesystem and DPAPI work. A
//! failure to enqueue or persist a record is observable through counters and
//! never changes the key reply.

use std::borrow::Cow;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sakura_store::crypto::{DpapiSealer, Sealer};
use sakura_values::{AiTextOperation, AiTextStatus, InputScope};
mod digest;
use digest::Sha256;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

const MAGIC: &[u8; 4] = b"SKIH";
const HEADER_LEN: usize = 8;
const FRAME_HEADER_LEN: usize = 8;
const QUEUE_CAPACITY: usize = 1024;
const COMPACTION_INTERVAL: Duration = Duration::from_secs(60);
const COMPACTION_APPEND_LIMIT: u32 = 256;

pub const ENGINE_PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");
const VERSION_BUILD_ID_LENGTH: usize = 16;

/// Scope classification attached to every persisted record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ScopeClass {
    Unclassified = 0,
    Normal = 1,
    Sensitive = 2,
}

impl From<ScopeClass> for HistoryScope {
    fn from(value: ScopeClass) -> Self {
        match value {
            ScopeClass::Unclassified => Self::Unclassified,
            ScopeClass::Normal => Self::Normal,
            ScopeClass::Sensitive => Self::Sensitive,
        }
    }
}

/// The bounded set of `Diag` record names (Issue #457). Values are stored
/// as `u16` so a record can never carry text; each name's contract fixes
/// the meaning of `value_a..=value_e`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum DiagName {
    /// A key-adjacent request whose engine service time crossed
    /// `SLOW_REQUEST_US`. Values are microseconds: queue wait after the
    /// complete frame arrived (including decode and admission), setup
    /// through the last pre-dispatch check, dispatcher time, reply
    /// preparation and write, and the request total.
    KeySlow = 1,
}

impl ScopeClass {
    /// Converts the engine's current scope plus the positive-classification
    /// bit into a history policy. URL, email, and digit fields are treated as
    /// sensitive because they commonly contain credentials or identifiers.
    pub fn from_scope(scope: InputScope, classified: bool) -> Self {
        if matches!(
            scope,
            InputScope::Password | InputScope::Url | InputScope::Email | InputScope::Digits
        ) {
            Self::Sensitive
        } else if classified {
            Self::Normal
        } else {
            Self::Unclassified
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Unclassified => "unclassified",
            Self::Normal => "normal",
            Self::Sensitive => "sensitive",
        }
    }
}

const fn ai_operation_name(operation: AiTextOperation) -> &'static str {
    match operation {
        AiTextOperation::Transform => "transform",
        AiTextOperation::Proofread => "proofread",
    }
}

const fn ai_status_name(status: AiTextStatus) -> &'static str {
    match status {
        AiTextStatus::Applied => "applied",
        AiTextStatus::Cancelled => "cancelled",
        AiTextStatus::Timeout => "timeout",
        AiTextStatus::MissingKey => "missing-key",
        AiTextStatus::WorkerError => "worker-error",
        AiTextStatus::ApiError => "api-error",
        AiTextStatus::Rejected => "rejected",
    }
}

use sakura_store::input_history::persistence::{
    compaction_transaction_path, exceeds_history_size,
    replace_history_file as store_replace_history_file, retention_cutoff, RETENTION,
};
pub use sakura_store::input_history::persistence::{default_path, MAX_INPUT_HISTORY_BYTES};
pub use sakura_store::input_history::{
    AiTextHistoryRecord, CommitHistoryRecord, DiagHistoryRecord, EngineHistoryRecord, HistoryScope,
    InputHistoryRecord, InputHistorySnapshot, InputHistoryStats, InputHistoryStatsSnapshot,
    KeyHistoryRecord, INPUT_HISTORY_FORMAT_VERSION, INPUT_HISTORY_FORMAT_VERSION_MIN,
    MAX_RECORD_BYTES,
};

pub trait InputHistorySnapshotExt {
    fn retain_current_records(&mut self, now_ms: u64);
    fn last_engine_identity(&self) -> Option<(&str, &str)>;
    fn to_tsv(&self) -> String;
}

impl InputHistorySnapshotExt for InputHistorySnapshot {
    /// Applies the public viewing/export retention policy without rewriting
    /// storage. Raw snapshots deliberately remain unfiltered for recovery and
    /// identifier accounting. `now_ms` also permits deterministic boundary tests.
    fn retain_current_records(&mut self, now_ms: u64) {
        let cutoff = retention_cutoff(now_ms);
        self.records
            .retain(|record| record.timestamp_ms() >= cutoff);
    }

    /// Latest engine identity marker in the snapshot, if any.
    fn last_engine_identity(&self) -> Option<(&str, &str)> {
        self.records.iter().rev().find_map(|record| match record {
            InputHistoryRecord::Engine(record) => Some((
                record.package_version.as_str(),
                record.release_label.as_str(),
            )),
            _ => None,
        })
    }

    fn to_tsv(&self) -> String {
        let (package_version, release_label) = self.last_engine_identity().unwrap_or(("-", "-"));
        let mut output = format!(
            "# sakura-input-history-format: {}\n\
# package-version: {package_version}\n\
# release-label: {release_label}\n\
# records are DPAPI-protected on disk\n\
kind\tsequence\ttimestamp-ms\tsession\tscope\tkey-code\tcharacter\tmodifiers\t\
repeat\tconsumed\tstate-before\tstate-after\tmode-before\tmode-after\tpreedit-before\t\
preedit-after\tcommit\tdelete-before\tbeep\taction\tdropped-before\treading\tsurface\t\
left-context\tright-context\tai-operation\tai-status\tai-source\tai-result\tai-model\t\
ai-provider\tai-style\tai-error-code\tai-latency-ms\tai-input-tokens\tai-output-tokens\t\
ai-cached-tokens\tai-http-attempts\tengine-package-version\tengine-release-label\t\
commit-origin\tdiag-name\tdiag-a\tdiag-b\tdiag-c\tdiag-d\tdiag-e\n",
            self.format_version
        );
        for record in &self.records {
            match record {
                InputHistoryRecord::Key(record) => {
                    let mut fields = vec![
                        "key".to_owned(),
                        record.sequence.to_string(),
                        record.timestamp_ms.to_string(),
                        record.session.to_string(),
                        record.scope.name().to_owned(),
                        record.key_code.to_string(),
                        record
                            .character
                            .map_or_else(String::new, |c| escape(&c.to_string())),
                        record.modifiers.to_string(),
                        record.repeat.to_string(),
                        record.consumed.to_string(),
                        record.state_before.to_string(),
                        record.state_after.to_string(),
                        record.mode_before.to_string(),
                        record.mode_after.to_string(),
                        escape(&record.preedit_before),
                        escape(&record.preedit_after),
                        escape(&record.commit),
                        record.delete_before.to_string(),
                        record.beep.to_string(),
                        escape(&record.action),
                        record.dropped_before.to_string(),
                    ];
                    fields.extend((0..24).map(|_| String::new()));
                    fields.push(String::new());
                    fields.push(String::new());
                    output.push_str(&fields.join("\t"));
                    output.push('\n');
                }
                InputHistoryRecord::Commit(record) => {
                    let mut fields = vec![
                        "commit".to_owned(),
                        record.sequence.to_string(),
                        record.timestamp_ms.to_string(),
                        record.session.to_string(),
                        record.scope.name().to_owned(),
                    ];
                    fields.extend((0..16).map(|_| String::new()));
                    fields.extend([
                        escape(&record.reading),
                        escape(&record.surface),
                        record.left_context.to_string(),
                        record.right_context.to_string(),
                    ]);
                    fields.extend((0..13).map(|_| String::new()));
                    fields.push(String::new());
                    fields.push(String::new());
                    fields.push(record.origin.to_string());
                    fields.extend((0..6).map(|_| String::new()));
                    output.push_str(&fields.join("\t"));
                    output.push('\n');
                }
                InputHistoryRecord::Diag(record) => {
                    let mut fields = vec![
                        "diag".to_owned(),
                        record.sequence.to_string(),
                        record.timestamp_ms.to_string(),
                        record.session.to_string(),
                        record.scope.name().to_owned(),
                    ];
                    fields.extend((0..33).map(|_| String::new()));
                    fields.push(String::new());
                    fields.push(String::new());
                    fields.push(String::new());
                    fields.push(record.name.to_string());
                    fields.push(record.value_a.to_string());
                    fields.push(record.value_b.to_string());
                    fields.push(record.value_c.to_string());
                    fields.push(record.value_d.to_string());
                    fields.push(record.value_e.to_string());
                    output.push_str(&fields.join("\t"));
                    output.push('\n');
                }
                InputHistoryRecord::AiText(record) => {
                    let mut fields = vec![
                        "ai-text".to_owned(),
                        record.sequence.to_string(),
                        record.timestamp_ms.to_string(),
                        record.session.to_string(),
                        record.scope.name().to_owned(),
                    ];
                    fields.extend((0..20).map(|_| String::new()));
                    fields.extend([
                        ai_operation_name(record.operation).to_owned(),
                        ai_status_name(record.status).to_owned(),
                        escape(&record.source),
                        escape(&record.result),
                        escape(&record.model),
                        escape(&record.provider),
                        escape(&record.style),
                        escape(&record.error_code),
                        record.latency_ms.to_string(),
                        record.input_tokens.to_string(),
                        record.output_tokens.to_string(),
                        record.cached_tokens.to_string(),
                        record.attempts.to_string(),
                    ]);
                    fields.push(String::new());
                    fields.push(String::new());
                    fields.extend((0..7).map(|_| String::new()));
                    output.push_str(&fields.join("\t"));
                    output.push('\n');
                }
                InputHistoryRecord::Engine(record) => {
                    let mut fields = vec![
                        "engine".to_owned(),
                        record.sequence.to_string(),
                        record.timestamp_ms.to_string(),
                        record.session.to_string(),
                        record.scope.name().to_owned(),
                    ];
                    fields.extend((0..33).map(|_| String::new()));
                    fields.push(escape(&record.package_version));
                    fields.push(escape(&record.release_label));
                    fields.extend((0..7).map(|_| String::new()));
                    output.push_str(&fields.join("\t"));
                    output.push('\n');
                }
            }
        }
        output
    }
}

fn excludes(stats: &InputHistoryStats, scope: ScopeClass, test_only: bool) -> bool {
    if test_only {
        stats.record_excluded_test_only();
        return true;
    }
    match scope {
        ScopeClass::Normal => false,
        ScopeClass::Unclassified => {
            stats.record_excluded_unclassified();
            true
        }
        ScopeClass::Sensitive => {
            stats.record_excluded_sensitive();
            true
        }
    }
}

enum Command {
    Append {
        epoch: u64,
        timestamp_ms: u64,
        payload: Vec<u8>,
    },
    Flush {
        reply: mpsc::Sender<io::Result<()>>,
    },
    Clear {
        epoch: u64,
        reply: mpsc::Sender<io::Result<u64>>,
    },
    Shutdown {
        reply: mpsc::Sender<io::Result<()>>,
    },
}

/// Process-wide developer history service shared by all pipe workers.
pub struct InputHistoryService {
    path: PathBuf,
    sender: SyncSender<Command>,
    stats: Arc<InputHistoryStats>,
    next_sequence: AtomicU64,
    next_session_id: AtomicU64,
    epoch: AtomicU64,
    worker: Mutex<WriterShutdown>,
}

/// Only stop callers take this mutex. Key-path admission never waits for it.
struct WriterShutdown {
    handle: Option<JoinHandle<()>>,
    outcome: Option<Result<(), ShutdownFailure>>,
}

struct ShutdownFailure {
    kind: io::ErrorKind,
    raw_os_error: Option<i32>,
    message: String,
}

impl ShutdownFailure {
    fn capture(error: io::Error) -> Self {
        Self {
            kind: error.kind(),
            raw_os_error: error.raw_os_error(),
            message: error.to_string(),
        }
    }

    fn error(&self) -> io::Error {
        self.raw_os_error.map_or_else(
            || io::Error::new(self.kind, self.message.clone()),
            io::Error::from_raw_os_error,
        )
    }
}

impl fmt::Debug for InputHistoryService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stats = self.stats.snapshot();
        formatter
            .debug_struct("InputHistoryService")
            .field("path", &self.path)
            .field("dropped_events", &self.stats.dropped_events())
            .field("persistence_failures", &self.stats.persistence_failures())
            .field(
                "excluded_unclassified_events",
                &stats.excluded_unclassified_events,
            )
            .field(
                "excluded_sensitive_events",
                &stats.excluded_sensitive_events,
            )
            .field(
                "excluded_test_only_events",
                &stats.excluded_test_only_events,
            )
            .finish()
    }
}

impl InputHistoryService {
    pub fn open(path: &Path) -> io::Result<Arc<Self>> {
        let store_owner = acquire_store_owner(path)?;
        let recovery = recover_compaction(path)?;
        ensure_file(path)?;
        // Recovery already validates the complete chosen image under the same
        // store ownership. Reuse its identifier/retention summary instead of
        // decrypting a full history again before the writer can start.
        let recovered = match recovery {
            Some(summary) => summary,
            None => repair_file(path)?,
        };
        if recovered.last_sequence == u64::MAX || recovered.last_session == u64::MAX {
            return Err(invalid_data("input history stored identifiers exhausted"));
        }
        // Legacy migration is the explicit exception to no startup rewrite:
        // do not append current-format markers beneath a legacy header.
        // Recover IDs before migration can remove expired records.
        let retention = if recovered.format_version != INPUT_HISTORY_FORMAT_VERSION {
            compact_file(path)?
        } else {
            recovered.retention
        };
        // Complete every fallible mandatory step before starting a worker.
        // Retention belongs to viewing/maintenance, not ID recovery: expired
        // records still carry high-watermarks in this existing store.
        let append_file = open_append(path)?;

        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let stats = Arc::new(InputHistoryStats::default());
        let writer_stats = Arc::clone(&stats);
        let writer_path = path.to_owned();
        let worker = thread::Builder::new()
            .name("sakura-input-history".to_owned())
            .spawn(move || {
                // Ownership follows the actual worker, including a delayed
                // exit or unwind, rather than a caller's stop observation.
                let _store_owner = store_owner;
                writer_loop(writer_path, receiver, writer_stats, append_file, retention);
            })
            .map_err(|error| io::Error::other(format!("start input history writer: {error}")))?;

        let service = Arc::new(Self {
            path: path.to_owned(),
            sender,
            stats,
            next_sequence: AtomicU64::new(recovered.last_sequence),
            next_session_id: AtomicU64::new(recovered.last_session),
            epoch: AtomicU64::new(0),
            worker: Mutex::new(WriterShutdown {
                handle: Some(worker),
                outcome: None,
            }),
        });
        service.record_engine_start();
        Ok(service)
    }

    pub fn path(&self) -> Option<PathBuf> {
        Some(self.path.clone())
    }

    pub fn stats(&self) -> &InputHistoryStats {
        &self.stats
    }

    /// Allocates an ID shared by every dispatcher using this process-wide
    /// history service. The ordinary protocol session ID is local to one pipe
    /// worker and can otherwise collide in a multi-client history stream.
    /// Returns None on exhaustion; it never wraps or repeats the final ID.
    pub fn allocate_session_id(&self) -> Option<u64> {
        self.allocate_counter(&self.next_session_id, Ordering::Relaxed)
    }

    fn allocate_counter(&self, counter: &AtomicU64, order: Ordering) -> Option<u64> {
        match counter.fetch_update(order, Ordering::Relaxed, |value| value.checked_add(1)) {
            Ok(previous) => Some(previous + 1),
            Err(_) => {
                self.stats.record_persistence_failure();
                None
            }
        }
    }

    // Zero is reserved for engine markers and unavailable history sessions.
    // Ordinary protocol input can continue after history allocation fails.
    fn excludes_session(&self, session: u64) -> bool {
        if session == 0 {
            self.stats.record_drop();
            true
        } else {
            false
        }
    }

    /// Records which engine build is about to append developer-history events.
    ///
    /// Called once when the service starts. Not subject to scope exclusion:
    /// this marker contains only package/release identity, never key content.
    fn record_engine_start(&self) {
        let epoch = self.epoch.load(Ordering::Acquire);
        let (package_version, release_label) = current_engine_identity();
        let Some(sequence) = self.allocate_counter(&self.next_sequence, Ordering::Relaxed) else {
            return;
        };
        self.enqueue(
            epoch,
            InputHistoryRecord::Engine(EngineHistoryRecord {
                sequence,
                timestamp_ms: now_ms(),
                session: 0,
                scope: HistoryScope::Normal,
                package_version,
                release_label,
            }),
        );
    }

    fn enqueue(&self, epoch: u64, record: InputHistoryRecord) {
        #[cfg(test)]
        tests::BEFORE_ENQUEUE.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        let timestamp_ms = record.timestamp_ms();
        let Ok(payload) = record.encode() else {
            self.stats.record_persistence_failure();
            return;
        };
        let command = Command::Append {
            epoch,
            timestamp_ms,
            payload,
        };
        match self.sender.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.stats.record_drop();
            }
            Err(TrySendError::Disconnected(_)) => {
                self.stats.record_persistence_failure();
            }
        }
    }

    /// Enqueues a key event without performing disk I/O or waiting for the
    /// writer. Only positively classified normal scopes are recorded. Both
    /// sensitive and unclassified scopes are rejected here as a second
    /// defense even when a caller accidentally bypasses the dispatcher guard.
    #[allow(clippy::too_many_arguments)]
    pub fn record_key(
        &self,
        session: u64,
        scope: ScopeClass,
        key_code: u16,
        character: Option<char>,
        modifiers: u8,
        repeat: bool,
        test_only: bool,
        consumed: bool,
        state_before: u8,
        state_after: u8,
        mode_before: u8,
        mode_after: u8,
        preedit_before: &str,
        preedit_after: &str,
        commit: &str,
        delete_before: u16,
        beep: bool,
        action: &str,
    ) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if excludes(&self.stats, scope, test_only) {
            return;
        }
        if self.excludes_session(session) {
            return;
        }
        let Some(sequence) = self.allocate_counter(&self.next_sequence, Ordering::Relaxed) else {
            return;
        };
        // Keep this cumulative. A swap before encoding/enqueueing loses the
        // count when the record itself is malformed or the bounded queue is
        // full. The live stats endpoint and every later record remain able to
        // explain what was dropped.
        let dropped_before = self.stats.dropped_events();
        let record = InputHistoryRecord::Key(KeyHistoryRecord {
            sequence,
            timestamp_ms: now_ms(),
            session,
            scope: scope.into(),
            key_code,
            character,
            modifiers,
            repeat,
            consumed,
            state_before,
            state_after,
            mode_before,
            mode_after,
            preedit_before: preedit_before.to_owned(),
            preedit_after: preedit_after.to_owned(),
            commit: commit.to_owned(),
            delete_before,
            beep,
            action: action.to_owned(),
            dropped_before,
        });
        self.enqueue(epoch, record);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_commit(
        &self,
        session: u64,
        scope: ScopeClass,
        reading: &str,
        surface: &str,
        left_context: u16,
        right_context: u16,
        origin: u8,
    ) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if excludes(&self.stats, scope, false) || reading.is_empty() || surface.is_empty() {
            return;
        }
        if self.excludes_session(session) {
            return;
        }
        let Some(sequence) = self.allocate_counter(&self.next_sequence, Ordering::Relaxed) else {
            return;
        };
        let record = InputHistoryRecord::Commit(CommitHistoryRecord {
            sequence,
            timestamp_ms: now_ms(),
            session,
            scope: scope.into(),
            reading: reading.to_owned(),
            surface: surface.to_owned(),
            left_context,
            right_context,
            origin,
        });
        self.enqueue(epoch, record);
    }

    /// Records a bounded, content-free diagnostic event (Issue #457). The
    /// values carry no text, so this is deliberately outside the reading /
    /// surface retention rules: a slow request still leaves evidence about
    /// *where* the engine spent the key's budget.
    #[allow(clippy::too_many_arguments)]
    pub fn record_diag(
        &self,
        session: u64,
        scope: ScopeClass,
        name: DiagName,
        value_a: u64,
        value_b: u64,
        value_c: u64,
        value_d: u64,
        value_e: u64,
    ) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if excludes(&self.stats, scope, false) {
            return;
        }
        if self.excludes_session(session) {
            return;
        }
        let Some(sequence) = self.allocate_counter(&self.next_sequence, Ordering::Relaxed) else {
            return;
        };
        let record = InputHistoryRecord::Diag(DiagHistoryRecord {
            sequence,
            timestamp_ms: now_ms(),
            session,
            scope: scope.into(),
            name: name as u16,
            value_a,
            value_b,
            value_c,
            value_d,
            value_e,
        });
        self.enqueue(epoch, record);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_ai_text(
        &self,
        session: u64,
        scope: ScopeClass,
        operation: AiTextOperation,
        status: AiTextStatus,
        source: &str,
        result: &str,
        model: &str,
        provider: &str,
        style: &str,
        error_code: &str,
        latency_ms: u64,
        input_tokens: u32,
        output_tokens: u32,
        cached_tokens: u32,
        attempts: u32,
        test_only: bool,
    ) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if excludes(&self.stats, scope, test_only) || source.is_empty() {
            return;
        }
        if self.excludes_session(session) {
            return;
        }
        self.stats
            .record_ai_usage(attempts, input_tokens, output_tokens, cached_tokens);
        let Some(sequence) = self.allocate_counter(&self.next_sequence, Ordering::Relaxed) else {
            return;
        };
        let record = InputHistoryRecord::AiText(AiTextHistoryRecord {
            sequence,
            timestamp_ms: now_ms(),
            session,
            scope: scope.into(),
            operation,
            status,
            source: source.to_owned(),
            result: result.to_owned(),
            model: model.to_owned(),
            provider: provider.to_owned(),
            style: style.to_owned(),
            error_code: error_code.to_owned(),
            latency_ms,
            input_tokens,
            output_tokens,
            cached_tokens,
            attempts,
        });
        self.enqueue(epoch, record);
    }

    /// FIFO barrier for preceding accepted appends, followed by explicit file
    /// synchronization. Does not compact; prior queued maintenance can still
    /// delay completion. Admission drops remain separately observable in stats.
    pub fn flush(&self) -> io::Result<()> {
        let (reply, receiver) = mpsc::channel();
        self.sender.send(Command::Flush { reply }).map_err(|_| {
            self.stats.record_persistence_failure();
            io::Error::new(io::ErrorKind::BrokenPipe, "input history writer stopped")
        })?;
        receiver.recv().map_err(|_| {
            self.stats.record_persistence_failure();
            io::Error::new(io::ErrorKind::BrokenPipe, "input history writer stopped")
        })?
    }

    /// Clears all queued and durable records. Epoch tagging prevents a record
    /// that raced with the clear command from being written afterwards.
    pub fn clear(&self) -> io::Result<u64> {
        let epoch = self
            .allocate_counter(&self.epoch, Ordering::AcqRel)
            .ok_or_else(|| io::Error::other("input history Clear epoch exhausted"))?;
        let (reply, receiver) = mpsc::channel();
        self.sender
            .send(Command::Clear { epoch, reply })
            .map_err(|_| {
                self.stats.record_persistence_failure();
                io::Error::new(io::ErrorKind::BrokenPipe, "input history writer stopped")
            })?;
        receiver.recv().map_err(|_| {
            self.stats.record_persistence_failure();
            io::Error::new(io::ErrorKind::BrokenPipe, "input history writer stopped")
        })?
    }

    pub fn stop(&self) -> io::Result<()> {
        // One caller sends Shutdown and joins; duplicates wait for and replay
        // the same terminal outcome. A lost reply must never skip the join.
        let mut shutdown = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(outcome) = &shutdown.outcome {
            return outcome.as_ref().copied().map_err(ShutdownFailure::error);
        }
        let (reply, receiver) = mpsc::channel();
        let send = self.sender.send(Command::Shutdown { reply });
        let mut result = match send {
            Ok(()) => receiver.recv().unwrap_or_else(|_| {
                self.stats.record_persistence_failure();
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "input history writer stopped",
                ))
            }),
            Err(_) => {
                self.stats.record_persistence_failure();
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "input history writer stopped",
                ))
            }
        };
        if let Some(worker) = shutdown.handle.take() {
            if worker.join().is_err() {
                self.stats.record_persistence_failure();
                result = Err(io::Error::other("input history writer panicked"));
            }
        }
        shutdown.outcome = Some(result.map_err(ShutdownFailure::capture));
        shutdown
            .outcome
            .as_ref()
            .expect("joined terminal outcome")
            .as_ref()
            .copied()
            .map_err(ShutdownFailure::error)
    }
}

impl Drop for InputHistoryService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub fn read_snapshot(path: &Path) -> io::Result<InputHistorySnapshot> {
    require_no_compaction_transaction(path)?;
    let metadata = fs::metadata(path)?;
    if metadata.len() > MAX_INPUT_HISTORY_BYTES {
        return Err(invalid_data("input history exceeds its hard size bound"));
    }
    let bytes = fs::read(path)?;
    scan_snapshot(&bytes)
}

pub fn clear_path(path: &Path) -> io::Result<u64> {
    let _store_owner = acquire_store_owner(path)?;
    clear_owned_path(path)
}

/// Caller already owns the separate writer lock (or an isolated unit fixture).
fn clear_owned_path(path: &Path) -> io::Result<u64> {
    require_no_compaction_transaction(path)?;
    if !path.exists() {
        return Ok(0);
    }
    let before = read_snapshot(path)
        .map(|snapshot| snapshot.records.len() as u64)
        .unwrap_or(0);
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    write_cleared_header(&mut file)?;
    Ok(before)
}

/// The lock object is permanent and normally stays empty: ownership is the
/// exclusive handle itself, never the file's existence. An empty lock whose
/// owner died is therefore re-acquired instead of refusing the next start.
/// Anything this store did not create (a reparse point, a non-regular file,
/// or one holding foreign bytes) is rejected without modification; manual
/// recovery deletes such an object explicitly. Two owners of the same
/// logical path can never coexist: the surviving old protocol (exclusive
/// existence claim) and this one exclude each other in both directions.
fn acquire_store_owner(path: &Path) -> io::Result<File> {
    let mut name = path
        .file_name()
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "history path has no file name")
        })?
        .to_os_string();
    name.push(".writer.lock");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        // Open or create: the exclusive handle is the ownership claim, so a
        // lock a dead owner left behind is re-acquired here. Keep
        // OPEN_REPARSE_POINT so a reparse point is opened (and rejected)
        // itself rather than silently followed into its target.
        .create(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path.with_file_name(name))?;
    // Fail closed on anything we did not create. The check reads the opened
    // handle's own attributes, so a reparse point cannot launder its target.
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || !metadata.is_file()
        || metadata.len() != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidFilename,
            "input history lock is not a regular empty file",
        ));
    }
    Ok(file)
}

fn writer_loop(
    path: PathBuf,
    receiver: Receiver<Command>,
    stats: Arc<InputHistoryStats>,
    file: File,
    retention: RetentionPlan,
) {
    writer_loop_with_file(
        path,
        receiver,
        stats,
        Some(file),
        COMPACTION_INTERVAL,
        retention,
    );
}

#[cfg(test)]
fn writer_loop_with_interval(
    path: PathBuf,
    receiver: Receiver<Command>,
    stats: Arc<InputHistoryStats>,
    compaction_interval: Duration,
) {
    let file = open_append(&path).ok();
    let snapshot = read_snapshot(&path).expect("validated synthetic worker fixture");
    let mut retention = RetentionPlan::default();
    for record in snapshot.records {
        retention.observe(record.timestamp_ms());
    }
    writer_loop_with_file(path, receiver, stats, file, compaction_interval, retention);
}

fn writer_loop_with_file(
    path: PathBuf,
    receiver: Receiver<Command>,
    stats: Arc<InputHistoryStats>,
    mut file: Option<File>,
    compaction_interval: Duration,
    mut retention: RetentionPlan,
) {
    let mut cleared_epoch = 0;
    let mut last_compaction = Instant::now();
    let mut appends_since_compaction = 0u32;
    // A later successful sync cannot recover an earlier failed append. Keep
    // that loss observable at barriers until a successful explicit Clear.
    let mut append_failed = false;
    // A failed rollback leaves an uncertain frame boundary. Only a successful
    // Clear or a validated service reopen may permit writes again.
    let mut append_blocked = false;
    loop {
        let wait = compaction_interval.saturating_sub(last_compaction.elapsed());
        let command = match receiver.recv_timeout(wait) {
            Ok(command) => command,
            Err(RecvTimeoutError::Timeout) => {
                if !append_blocked && retention.is_due(now_ms()) {
                    match compact_writer_file(&path, &mut file) {
                        Ok(updated) => retention = updated,
                        Err(_) => {
                            stats.record_persistence_failure();
                        }
                    }
                }
                appends_since_compaction = 0;
                last_compaction = Instant::now();
                #[cfg(test)]
                tests::after_maintenance_check();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match command {
            Command::Append {
                epoch,
                timestamp_ms,
                payload,
            } => {
                if epoch < cleared_epoch {
                    continue;
                }
                let result = append_payload(
                    &path,
                    &mut file,
                    &payload,
                    timestamp_ms,
                    &mut retention,
                    &mut append_blocked,
                );
                match result {
                    Ok(()) => {
                        appends_since_compaction = appends_since_compaction.saturating_add(1);
                        if appends_since_compaction >= COMPACTION_APPEND_LIMIT
                            || last_compaction.elapsed() >= COMPACTION_INTERVAL
                        {
                            if retention.is_due(now_ms()) {
                                match compact_writer_file(&path, &mut file) {
                                    Ok(updated) => retention = updated,
                                    Err(_) => {
                                        stats.record_persistence_failure();
                                    }
                                }
                            }
                            appends_since_compaction = 0;
                            last_compaction = Instant::now();
                        }
                    }
                    Err(_) => {
                        append_failed = true;
                        stats.record_persistence_failure();
                    }
                }
            }
            Command::Flush { reply } => {
                let result = sync_writer_file(&file, append_failed);
                if result.is_err() {
                    stats.record_persistence_failure();
                }
                let _ = reply.send(result);
            }
            Command::Clear { epoch, reply } => {
                cleared_epoch = cleared_epoch.max(epoch);
                let result = clear_writer_file(&path, &mut file);
                if result.is_err() {
                    stats.record_persistence_failure();
                    if file.is_none() {
                        // Clear relinquished the old handle and may have left
                        // an incomplete header. Reopening is not validation.
                        append_failed = true;
                        append_blocked = true;
                    }
                } else {
                    append_failed = false;
                    append_blocked = false;
                    retention = RetentionPlan::default();
                }
                let _ = reply.send(result);
                appends_since_compaction = 0;
                last_compaction = Instant::now();
            }
            Command::Shutdown { reply } => {
                let result = sync_writer_file(&file, append_failed);
                if result.is_err() {
                    stats.record_persistence_failure();
                }
                let _ = reply.send(result);
                break;
            }
        }
    }
}

fn sync_writer_file(file: &Option<File>, append_failed: bool) -> io::Result<()> {
    let file = file.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotConnected,
            "input history writer has no file",
        )
    })?;
    file.sync_all()?;
    if append_failed {
        return Err(io::Error::other("input history preceding append failed"));
    }
    Ok(())
}

/// Compacts under store ownership after closing this writer's append handle.
/// Errors before a transaction can reopen the verified canonical; unresolved
/// publication leaves the handle absent and every later open fails closed.
fn compact_writer_file(path: &Path, file: &mut Option<File>) -> io::Result<RetentionPlan> {
    if let Some(mut previous) = file.take() {
        previous.flush()?;
    }
    let compaction = compact_file(path);
    let reopened = open_append(path);
    match (compaction, reopened) {
        (Ok(retention), Ok(handle)) => {
            *file = Some(handle);
            Ok(retention)
        }
        (Err(error), Ok(handle)) => {
            *file = Some(handle);
            Err(error)
        }
        (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(_)) => Err(error),
    }
}

fn append_payload(
    path: &Path,
    file: &mut Option<File>,
    payload: &[u8],
    timestamp_ms: u64,
    retention: &mut RetentionPlan,
    append_blocked: &mut bool,
) -> io::Result<()> {
    if *append_blocked {
        return Err(io::Error::other(
            "input history append requires Clear or reopen",
        ));
    }
    if payload.len() > MAX_RECORD_BYTES {
        return Err(invalid_data("input history record is too large"));
    }
    let protected = protect(payload)?;
    let frame_len = FRAME_HEADER_LEN as u64 + protected.len() as u64;
    let current_len = file
        .as_ref()
        .and_then(|handle| handle.metadata().ok())
        .map_or(0, |metadata| metadata.len());
    if exceeds_history_size(current_len, frame_len) {
        if let Some(mut previous) = file.take() {
            previous.flush()?;
        }
        // Reclaim a batch, not just this frame: otherwise a full unexpired
        // history is rewritten and rejects every subsequent key forever.
        let headroom = (MAX_INPUT_HISTORY_BYTES / 8).max(frame_len);
        *retention = compact_file_to_limit(path, MAX_INPUT_HISTORY_BYTES - headroom)?;
        *file = Some(open_append(path)?);
    }
    if file.is_none() {
        *file = Some(open_append(path)?);
    }
    let file = file.as_mut().expect("input history writer opened the file");
    let current_len = file.metadata()?.len();
    if exceeds_history_size(current_len, frame_len) {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "input history retention limit reached",
        ));
    }
    // An I/O error can follow a complete write. Track possible expiry once
    // writing begins, but do not schedule maintenance for pre-write rejection.
    retention.observe(timestamp_ms);
    if let Err(error) = append_encrypted(file, &protected) {
        // Never append a later frame behind a partial header or ciphertext.
        // Restoring the cursor also covers the non-append handle from Clear.
        *append_blocked = rollback_append(file, current_len).is_err();
        return Err(error);
    }
    #[cfg(test)]
    if tests::FAIL_AFTER_APPEND.with(|fail| fail.replace(false)) {
        return Err(io::Error::other("synthetic post-write failure"));
    }
    Ok(())
}

fn rollback_append(file: &mut File, original_len: u64) -> io::Result<()> {
    #[cfg(test)]
    if tests::FAIL_APPEND_ROLLBACK.with(|fail| fail.replace(false)) {
        return Err(io::Error::other("synthetic history rollback failure"));
    }
    file.set_len(original_len)?;
    file.seek(SeekFrom::Start(original_len))?;
    Ok(())
}

fn append_encrypted(file: &mut File, protected: &[u8]) -> io::Result<()> {
    #[cfg(test)]
    let mut fault = tests::HistoryWriteFault::append(file);
    #[cfg(test)]
    let file = &mut fault;
    let length = u32::try_from(protected.len())
        .map_err(|_| invalid_data("protected input history record is too large"))?;
    file.write_all(&length.to_le_bytes())?;
    file.write_all(&crc32(protected).to_le_bytes())?;
    file.write_all(protected)?;
    file.flush()
}

fn clear_writer_file(path: &Path, file: &mut Option<File>) -> io::Result<u64> {
    require_no_compaction_transaction(path)?;
    if let Some(previous) = file.as_mut() {
        previous.flush()?;
    }
    let cleared = read_snapshot(path)
        .map(|snapshot| snapshot.records.len() as u64)
        .unwrap_or(0);
    let _ = file.take();
    let mut replacement = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    write_cleared_header(&mut replacement)?;
    *file = Some(replacement);
    Ok(cleared)
}

fn write_cleared_header(file: &mut File) -> io::Result<()> {
    #[cfg(test)]
    let mut fault = tests::HistoryWriteFault::clear(file);
    #[cfg(test)]
    let file = &mut fault;
    file.write_all(&header())?;
    file.flush()?;
    file.sync_all()
}

fn ensure_file(path: &Path) -> io::Result<()> {
    require_no_compaction_transaction(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    if file.metadata()?.len() == 0 {
        file.write_all(&header())?;
        file.flush()?;
    }
    Ok(())
}

fn open_append(path: &Path) -> io::Result<File> {
    ensure_file(path)?;
    // Windows append-only handles cannot truncate a failed frame. The store's
    // sole writer owns this read/write handle and starts at the validated EOF.
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.seek(SeekFrom::End(0))?;
    Ok(file)
}

fn repair_file(path: &Path) -> io::Result<ScanSummary> {
    // Every append enforces MAX_INPUT_HISTORY_BYTES, so bytes past the cap
    // can only be corruption or external tampering. Reading is bounded to
    // the cap so an oversized file cannot force an unbounded allocation at
    // engine startup; the scan then truncates to the last valid frame,
    // which also discards the entire over-cap tail.
    let file_len = fs::metadata(path)?.len();
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_INPUT_HISTORY_BYTES)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        ensure_file(path)?;
        return scan_frames(&header(), None);
    }
    // Recover IDs during the same validation pass; do not materialize a full
    // record vector or decrypt the file again merely to recover two maxima.
    let summary = scan_frames(&bytes, None)?;
    if (summary.valid_end as u64) < file_len {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(summary.valid_end as u64)?;
        file.sync_all()?;
    }
    Ok(summary)
}

#[derive(Debug)]
struct ScanSummary {
    format_version: u16,
    valid_end: usize,
    last_sequence: u64,
    last_session: u64,
    retention: RetentionPlan,
}

#[derive(Debug, Default, Clone, Copy)]
struct RetentionPlan {
    oldest_timestamp_ms: Option<u64>,
}

impl RetentionPlan {
    fn observe(&mut self, timestamp_ms: u64) {
        self.oldest_timestamp_ms = Some(
            self.oldest_timestamp_ms
                .map_or(timestamp_ms, |old| old.min(timestamp_ms)),
        );
    }

    fn is_due(self, now: u64) -> bool {
        self.oldest_timestamp_ms
            .is_some_and(|oldest| oldest < now.saturating_sub(RETENTION.as_millis() as u64))
    }
}

fn scan_snapshot(bytes: &[u8]) -> io::Result<InputHistorySnapshot> {
    let (format_version, records, valid_end) = scan_bytes(bytes)?;
    Ok(InputHistorySnapshot {
        format_version,
        records,
        ignored_tail_bytes: bytes.len().saturating_sub(valid_end),
    })
}

fn scan_bytes(bytes: &[u8]) -> io::Result<(u16, Vec<InputHistoryRecord>, usize)> {
    let mut records = Vec::new();
    let summary = scan_frames(bytes, Some(&mut records))?;
    Ok((summary.format_version, records, summary.valid_end))
}

/// Walks the frames and returns the offset one past the last valid one.
///
/// `records` is where the decoded records go when the caller wants them.
/// Passing `None` decodes and drops each one instead, which is what
/// [`repair_file`] needs: it uses only the boundary/ID summary, and materializing a
/// 64 MiB file's worth of records — hundreds of megabytes of `String`s —
/// just to ask where the damage starts is an allocation spike at engine
/// startup for an answer nobody reads. Complete checksum-valid frames whose
/// content cannot be decrypted or decoded return an error: an unavailable
/// key or unsupported record is not evidence of a torn tail. In particular,
/// repair must not truncate opaque data or silently discard later frames.
fn scan_frames(
    bytes: &[u8],
    mut records: Option<&mut Vec<InputHistoryRecord>>,
) -> io::Result<ScanSummary> {
    scan_frames_with(bytes, |record, _| {
        if let Some(records) = records.as_deref_mut() {
            records.push(record);
        }
        Ok(())
    })
}

fn scan_frames_with(
    bytes: &[u8],
    mut visit: impl FnMut(InputHistoryRecord, std::ops::Range<usize>) -> io::Result<()>,
) -> io::Result<ScanSummary> {
    if bytes.len() < HEADER_LEN || &bytes[..4] != MAGIC {
        return Err(invalid_data("invalid input history header"));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if !(INPUT_HISTORY_FORMAT_VERSION_MIN..=INPUT_HISTORY_FORMAT_VERSION).contains(&version) {
        return Err(invalid_data("unsupported input history format"));
    }
    let mut offset = HEADER_LEN;
    let mut last_sequence = 0;
    let mut last_session = 0;
    let mut retention = RetentionPlan::default();
    while offset + FRAME_HEADER_LEN <= bytes.len() {
        let length = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        let payload_start = offset + FRAME_HEADER_LEN;
        let Some(payload_end) = payload_start.checked_add(length) else {
            break;
        };
        if length == 0 || length > MAX_RECORD_BYTES * 2 || payload_end > bytes.len() {
            break;
        }
        let encrypted = &bytes[payload_start..payload_end];
        if crc32(encrypted) != expected_crc {
            break;
        }
        let payload = unprotect(encrypted)?;
        let record = InputHistoryRecord::decode(&payload)?;
        last_sequence = last_sequence.max(record.sequence());
        last_session = last_session.max(record.session());
        retention.observe(record.timestamp_ms());
        visit(record, offset..payload_end)?;
        offset = payload_end;
    }
    Ok(ScanSummary {
        format_version: version,
        valid_end: offset,
        last_sequence,
        last_session,
        retention,
    })
}

fn compact_file(path: &Path) -> io::Result<RetentionPlan> {
    compact_file_to_limit(path, MAX_INPUT_HISTORY_BYTES)
}

fn compact_file_to_limit(path: &Path, limit: u64) -> io::Result<RetentionPlan> {
    if !(HEADER_LEN as u64..=MAX_INPUT_HISTORY_BYTES).contains(&limit) {
        return Err(invalid_data("invalid history compaction limit"));
    }
    require_no_compaction_transaction(path)?;
    let bytes = match read_bounded_history(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RetentionPlan::default())
        }
        Err(error) => return Err(error),
    };
    let cutoff = retention_cutoff(now_ms());
    let current_format = bytes.get(4..6) == Some(&INPUT_HISTORY_FORMAT_VERSION.to_le_bytes());
    let mut frames = Vec::new();
    scan_frames_with(&bytes, |record, range| {
        if record.timestamp_ms() >= cutoff {
            let frame = if current_format {
                // Validated ciphertext is reusable. Avoid retaining every
                // decoded String and re-protecting the entire 64 MiB store.
                Cow::Borrowed(&bytes[range])
            } else {
                let protected = protect(&record.encode()?)?;
                let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + protected.len());
                frame.extend_from_slice(&(protected.len() as u32).to_le_bytes());
                frame.extend_from_slice(&crc32(&protected).to_le_bytes());
                frame.extend_from_slice(&protected);
                Cow::Owned(frame)
            };
            frames.push((record.sequence(), record.timestamp_ms(), frame));
        }
        Ok(())
    })?;
    frames.sort_by_key(|frame| frame.0);
    let mut total = HEADER_LEN as u64;
    let mut retention = RetentionPlan::default();
    let mut first = frames.len();
    for (_, timestamp, frame) in frames.iter().rev() {
        if total.saturating_add(frame.len() as u64) > limit {
            break;
        }
        total += frame.len() as u64;
        retention.observe(*timestamp);
        first -= 1;
    }
    let mut digest = Sha256::new()?;
    digest.update(&header())?;
    for (_, _, frame) in &frames[first..] {
        digest.update(frame)?;
    }
    let expected = digest.finish()?;
    // This exclusive directory is also the unresolved-transaction marker.
    // A pending directory is handled only by validated startup recovery.
    // Compaction itself never adopts or overwrites an existing transaction.
    let transaction = compaction_transaction_path(path)?;
    fs::create_dir(&transaction)?;
    let temp = transaction.join("replacement.bin");
    let backup = transaction.join("previous.bin");
    let manifest = transaction.join("publication.bin");
    let mut plan = b"SKCP0001".to_vec();
    plan.extend_from_slice(&Sha256::digest(&bytes)?);
    plan.extend_from_slice(&expected);
    let mut plan_file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&manifest)?;
    plan_file.write_all(&protect(&plan)?)?;
    plan_file.sync_all()?;
    drop(plan_file);
    let mut replacement = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&temp)?;
    replacement.write_all(&header())?;
    for (_, _, frame) in &frames[first..] {
        replacement.write_all(frame)?;
    }
    #[cfg(test)]
    tests::publication_cut("temp_written")?;
    replacement.sync_all()?;
    #[cfg(test)]
    tests::publication_cut("temp_synced")?;
    drop(replacement);
    #[cfg(test)]
    capacity_tests::corrupt_replacement_if_requested(&temp);
    verify_compaction_image(&temp, total, &expected)?;
    #[cfg(test)]
    let _publication_guard = tests::lock_replacement_if_requested(&temp);
    replace_history_file(path, &temp, &backup)?;
    #[cfg(test)]
    tests::publication_cut("replaced")?;
    // Preserve candidates until canonical is synced and validated. Subsequent
    // cleanup errors retain the marker and the validated new canonical, even
    // if the obsolete backup has already been removed.
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()?;
    #[cfg(test)]
    tests::publication_cut("canonical_synced")?;
    #[cfg(test)]
    capacity_tests::corrupt_canonical_if_requested(path);
    verify_compaction_image(path, total, &expected)?;
    fs::remove_file(&backup)?;
    #[cfg(test)]
    tests::publication_cut("backup_removed")?;
    fs::remove_file(&manifest)?;
    fs::remove_dir(&transaction)?;
    Ok(retention)
}

fn require_no_compaction_transaction(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(compaction_transaction_path(path)?) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::other(
            "input history recovery required: unresolved compaction",
        )),
    }
}

fn read_bounded_history(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_INPUT_HISTORY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT_HISTORY_BYTES {
        return Err(invalid_data("input history exceeds hard size bound"));
    }
    Ok(bytes)
}

/// Proves that a durable publication is exactly the image constructed from
/// the authenticated source scan. The source scan has already DPAPI-opened
/// and decoded every retained frame; repeating that expensive operation for
/// the temporary and canonical copies adds no stronger identity guarantee.
fn verify_compaction_image(path: &Path, expected_len: u64, expected: &[u8; 32]) -> io::Result<()> {
    if expected_len > MAX_INPUT_HISTORY_BYTES {
        return Err(invalid_data(
            "input history replacement exceeds hard size bound",
        ));
    }
    let mut file = File::open(path)?;
    if file.metadata()?.len() != expected_len {
        return Err(invalid_data("input history replacement length mismatch"));
    }
    verify_compaction_reader(&mut file, expected_len, expected)
}

fn verify_compaction_reader(
    reader: &mut impl Read,
    expected_len: u64,
    expected: &[u8; 32],
) -> io::Result<()> {
    let mut digest = Sha256::new()?;
    let mut observed_len = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        observed_len = observed_len.saturating_add(read as u64);
        if observed_len > expected_len {
            return Err(invalid_data("input history replacement length mismatch"));
        }
        digest.update(&buffer[..read])?;
    }
    if observed_len != expected_len || digest.finish()? != *expected {
        return Err(invalid_data("input history published replacement mismatch"));
    }
    Ok(())
}

struct RecoveryImage {
    hash: [u8; 32],
    logical: [u8; 32],
    summary: ScanSummary,
}

enum RecoveryReplacement {
    Missing,
    Complete(RecoveryImage),
    Interrupted,
}

enum RecoveryImageScan {
    Complete(RecoveryImage),
    Incomplete,
}

fn read_recovery_participant(file: &Path) -> io::Result<Option<Vec<u8>>> {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    match fs::symlink_metadata(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(metadata) if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 => {
            return Err(invalid_data("unsafe history recovery file"));
        }
        Ok(_) => {}
    }
    read_bounded_history(file).map(Some)
}

fn scan_recovery_image(bytes: &[u8]) -> io::Result<RecoveryImageScan> {
    let mut logical = Sha256::new()?;
    let summary = scan_frames_with(bytes, |record, _| {
        let encoded = record.encode()?;
        logical.update(&(encoded.len() as u64).to_le_bytes())?;
        logical.update(&encoded)?;
        Ok(())
    })?;
    if summary.valid_end != bytes.len() {
        return Ok(RecoveryImageScan::Incomplete);
    }
    Ok(RecoveryImageScan::Complete(RecoveryImage {
        hash: Sha256::digest(bytes)?,
        logical: logical.finish()?,
        summary,
    }))
}

fn decode_recovery_image(bytes: &[u8]) -> io::Result<RecoveryImage> {
    match scan_recovery_image(bytes)? {
        RecoveryImageScan::Complete(image) => Ok(image),
        RecoveryImageScan::Incomplete => Err(invalid_data("incomplete history recovery file")),
    }
}

fn load_recovery_image(file: &Path) -> io::Result<Option<RecoveryImage>> {
    read_recovery_participant(file)?
        .as_deref()
        .map(decode_recovery_image)
        .transpose()
}

fn load_recovery_replacement(file: &Path, expected_hash: &[u8]) -> io::Result<RecoveryReplacement> {
    let Some(bytes) = read_recovery_participant(file)? else {
        return Ok(RecoveryReplacement::Missing);
    };
    if bytes.len() < HEADER_LEN {
        return Ok(RecoveryReplacement::Interrupted);
    }
    let image = match scan_recovery_image(&bytes)? {
        RecoveryImageScan::Complete(image) => image,
        RecoveryImageScan::Incomplete => {
            return Ok(RecoveryReplacement::Interrupted);
        }
    };
    if image.hash != expected_hash && bytes.len() == HEADER_LEN {
        return Ok(RecoveryReplacement::Interrupted);
    }
    Ok(RecoveryReplacement::Complete(image))
}

/// Only the store owner may recover. Existing images are fully validated
/// before mutation, except that an unfinished replacement may be discarded
/// when the authenticated plan proves the intact canonical is the old image
/// and no backup exists. Unknown files, opaque complete images and ambiguous
/// generations remain intact. The DPAPI-protected plan binds both images by
/// SHA-256, independently of per-frame CRC checks and randomized encryption.
fn recover_compaction(path: &Path) -> io::Result<Option<ScanSummary>> {
    let transaction = compaction_transaction_path(path)?;
    let metadata = match fs::symlink_metadata(&transaction) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(invalid_data("unsafe history transaction directory"));
    }
    for entry in fs::read_dir(&transaction)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if !matches!(
            entry.file_name().to_str(),
            Some("publication.bin" | "replacement.bin" | "previous.bin")
        ) || !metadata.is_file()
            || metadata.file_attributes() & REPARSE_POINT != 0
        {
            return Err(invalid_data("unknown history transaction participant"));
        }
    }
    let canonical = load_recovery_image(path)?;
    let backup_path = transaction.join("previous.bin");
    let temp_path = transaction.join("replacement.bin");
    let backup = load_recovery_image(&backup_path)?;
    let manifest_path = transaction.join("publication.bin");
    let manifest = match File::open(&manifest_path) {
        Ok(file) => {
            let mut protected = Vec::new();
            file.take(4097).read_to_end(&mut protected)?;
            if protected.len() > 4096 {
                return Err(invalid_data("oversized history recovery plan"));
            }
            let plan = unprotect(&protected)?;
            if plan.len() != 72 || &plan[..8] != b"SKCP0001" {
                return Err(invalid_data("invalid history recovery plan"));
            }
            Some(plan)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(plan) = manifest.as_ref() {
        let old = &plan[8..40];
        let new = &plan[40..72];
        let temp = match load_recovery_replacement(&temp_path, new)? {
            RecoveryReplacement::Missing => None,
            RecoveryReplacement::Complete(image) => Some(image),
            RecoveryReplacement::Interrupted => {
                let canonical_matches_old =
                    canonical.as_ref().is_some_and(|image| image.hash == old);
                let backup_absent = backup.is_none();
                if !(canonical_matches_old && backup_absent) {
                    return Err(invalid_data("ambiguous interrupted history replacement"));
                }
                None
            }
        };
        if backup.as_ref().is_some_and(|image| image.hash != old)
            || temp.as_ref().is_some_and(|image| image.hash != new)
        {
            return Err(invalid_data("history recovery participant mismatch"));
        }
        match canonical.as_ref() {
            Some(image) if image.hash == old || image.hash == new => {}
            None if backup.is_some() => fs::rename(&backup_path, path)?,
            _ => return Err(invalid_data("ambiguous history canonical generation")),
        }
    } else {
        // Older versions had no plan. Only discard redundant images whose
        // complete decoded records equal canonical, including frame order.
        // An empty marker left after successful cleanup is also unambiguous.
        let Some(image) = canonical.as_ref() else {
            return Err(invalid_data(
                "missing canonical for legacy history recovery",
            ));
        };
        let temp = load_recovery_image(&temp_path)?;
        if backup
            .as_ref()
            .is_some_and(|other| other.logical != image.logical)
            || temp
                .as_ref()
                .is_some_and(|other| other.logical != image.logical)
        {
            return Err(invalid_data("ambiguous legacy history transaction"));
        }
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()?;
    for file in [&backup_path, &temp_path, &manifest_path] {
        match fs::remove_file(file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    fs::remove_dir(transaction)?;
    Ok(canonical.or(backup).map(|image| image.summary))
}

/// Bounded complete schema/CRC/DPAPI validation; CRC here is an integrity
/// comparison, not cryptographic authentication or a recovery generation.
#[cfg(test)]
fn validate_compaction_file(path: &Path) -> io::Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_INPUT_HISTORY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT_HISTORY_BYTES {
        return Err(invalid_data(
            "input history replacement exceeds hard size bound",
        ));
    }
    let summary = scan_frames(&bytes, None)?;
    if summary.valid_end != bytes.len() || summary.format_version != INPUT_HISTORY_FORMAT_VERSION {
        return Err(invalid_data("input history replacement is incomplete"));
    }
    Ok(())
}

fn replace_history_file(path: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(code) = tests::PARTIAL_REPLACE_ERROR.with(|failure| failure.take()) {
        if code == 1177 {
            fs::rename(path, backup)?;
        }
        return Err(io::Error::from_raw_os_error(code));
    }
    store_replace_history_file(path, temp, backup)
}

/// Package version and installed release label for the running engine.
///
/// Installed builds use the parent directory name
/// `versions/<version>-<16-hex-build-id>`. Unpackaged local builds fall back
/// to `<package> (unpackaged)` so history exports still show an identity.
pub fn current_engine_identity() -> (String, String) {
    let package_version = ENGINE_PACKAGE_VERSION.to_owned();
    let release_label = release_label_from_current_exe()
        .unwrap_or_else(|| format!("{package_version} (unpackaged)"));
    (package_version, release_label)
}

fn release_label_from_current_exe() -> Option<String> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    let name = directory.file_name()?.to_str()?;
    is_installed_release_dir(name).then(|| name.to_owned())
}

fn is_installed_release_dir(name: &str) -> bool {
    let Some((version, build_id)) = name.rsplit_once('-') else {
        return false;
    };
    !version.is_empty()
        && build_id.len() == VERSION_BUILD_ID_LENGTH
        && build_id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn header() -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(MAGIC);
    header[4..6].copy_from_slice(&INPUT_HISTORY_FORMAT_VERSION.to_le_bytes());
    header
}

fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    DpapiSealer.seal(bytes)
}

fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    DpapiSealer.open(bytes)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
#[path = "input_history_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "input_history/capacity_tests.rs"]
mod capacity_tests;

#[cfg(test)]
#[path = "input_history/recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "input_history/ownership_tests.rs"]
mod ownership_tests;
