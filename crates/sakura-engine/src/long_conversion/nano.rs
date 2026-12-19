//! A single independent Mitsume lane. Only the latest pending reading is
//! retained. Neither the reranker nor a key dispatcher waits for generation.
use super::transport::Client;
use super::{
    lock, retry_delay, LongConversionService, RequestKey, RerankInput, Shared, WorkRequest,
};
use crate::digest::Sha256;
use sakura_proto::SessionId;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const PINS: &str = include_str!("../../../../models/mitsume/runtime.sha256");
const RESPONSE_LIMIT: usize = 3 + 6 * (1 + 1536);

struct Reading {
    key: RequestKey,
    text: String,
}

#[derive(Default)]
pub(super) struct Results(Mutex<Option<(Reading, Vec<String>)>>);

impl std::fmt::Debug for Results {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Results(<redacted>)")
    }
}

impl LongConversionService {
    pub(crate) fn generated(
        &self,
        owner: u64,
        session: SessionId,
        generation: u64,
        input: RerankInput<'_>,
    ) -> Option<Vec<String>> {
        self.with_generated(owner, session, generation, input, |rows| {
            Some(rows.to_vec())
        })
    }

    #[cfg(all(test, feature = "dev-fixtures"))]
    pub(crate) fn generated_top(
        &self,
        owner: u64,
        session: SessionId,
        generation: u64,
        input: RerankInput<'_>,
    ) -> Option<String> {
        self.with_generated(owner, session, generation, input, |rows| {
            rows.first().cloned()
        })
    }

    fn with_generated<T>(
        &self,
        owner: u64,
        session: SessionId,
        generation: u64,
        input: RerankInput<'_>,
        select: impl FnOnce(&[String]) -> Option<T>,
    ) -> Option<T> {
        if !input.generate {
            return None;
        }
        let results = lock(&self.shared.generated.0);
        let (request, rows) = results.as_ref()?;
        let key = &request.key;
        (key.owner == owner
            && key.session == session
            && key.generation == generation
            && request.text == input.reading
            && key.context_hash == input.context_hash())
        .then(|| select(rows))
        .flatten()
    }
}

pub(super) struct Generator {
    pending: Arc<Mutex<Option<Reading>>>,
    wake: Option<mpsc::SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Generator {
    pub(super) fn start(shared: &Arc<Shared>) -> Option<Self> {
        let root = shared.worker_path.parent()?.join("mitsume");
        if !root.join("sakura_nano_worker.exe").is_file() || !supported() {
            return None;
        }
        let pending = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&pending);
        let shared = Arc::clone(shared);
        let (wake, rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("sakura-nano".into())
            .spawn(move || {
                run(root, &shared, &slot, rx);
            })
            .ok()?;
        Some(Self {
            pending,
            wake: Some(wake),
            thread: Some(thread),
        })
    }

    pub(super) fn submit(&self, work: &WorkRequest) {
        if !(1..=128).contains(&work.reading.chars().count())
            || work.reading.chars().any(char::is_control)
        {
            return;
        }
        *lock(&self.pending) = Some(Reading {
            key: work.key.clone(),
            text: work.reading.clone(),
        });
        // A full channel already owns a wake-up for the overwritten slot.
        if let Some(wake) = &self.wake {
            if matches!(wake.try_send(()), Err(mpsc::TrySendError::Disconnected(_))) {
                lock(&self.pending).take();
            }
        }
    }
}

impl Drop for Generator {
    fn drop(&mut self) {
        lock(&self.pending).take();
        self.wake.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("f16c")
            && std::is_x86_feature_detected!("fma")
            && std::is_x86_feature_detected!("bmi2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn run(root: PathBuf, shared: &Shared, pending: &Mutex<Option<Reading>>, wake: mpsc::Receiver<()>) {
    let mut worker = None;
    let mut failures = 0u32;
    let mut retry_after = Instant::now();
    let mut last = None;
    loop {
        match wake.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                *lock(&shared.generated.0) = None;
                last = None;
                worker = None;
                continue;
            }
        }
        let Some(mut request) = lock(pending).take() else {
            continue;
        };
        if Instant::now() < retry_after || last.as_ref() == Some(&request.key) {
            continue;
        }
        *lock(&shared.generated.0) = None;
        if worker.is_none() {
            worker = Worker::open(&root);
            // Loading is much slower than a keystroke. Prefer the latest
            // eligible reading even on the first inference.
            if let Some(newer) = lock(pending).take() {
                request = newer;
            }
        }
        if shared.shutdown.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        if let Some(rows) = worker.as_mut().and_then(|w| w.generate(&request.text)) {
            failures = 0;
            last = Some(request.key.clone());
            *lock(&shared.generated.0) = Some((request, rows));
        } else {
            worker = None;
            last = None;
            failures = failures.saturating_add(1);
            retry_after = Instant::now() + retry_delay(failures, request.key.generation);
        }
    }
}

struct Worker {
    client: Client<String>,
    _verified: Vec<File>,
}

impl Worker {
    fn open(root: &Path) -> Option<Self> {
        let verified = verify(root).ok()?;
        let client = Client::spawn(
            &mut Command::new(root.join("sakura_nano_worker.exe")),
            read_line,
        )
        .ok()?;
        if client.receive(Duration::from_secs(5)).ok()? != "READY" {
            return None;
        }
        Some(Self {
            client,
            _verified: verified,
        })
    }

    fn generate(&mut self, reading: &str) -> Option<Vec<String>> {
        // The first field is deliberately empty. Previous commits never
        // cross this pipe, even when research.5 uses encoded context.
        let line = self
            .client
            .exchange(format!("\t{reading}\n").as_bytes())
            .ok()?;
        parse(&line)
    }
}

fn verify(root: &Path) -> io::Result<Vec<File>> {
    let mut handles = Vec::new();
    let mut buffer = vec![0; 64 * 1024];
    for entry in PINS.lines() {
        let (expected, path) = entry.split_once("  ").ok_or(io::ErrorKind::InvalidData)?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(root.join(path))?;
        let mut digest = Sha256::new()?;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count])?;
        }
        let actual: String = digest
            .finish()?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if actual != expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        handles.push(file);
    }
    if handles.len() != 6 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(handles)
}

fn read_line(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input
        .take((RESPONSE_LIMIT + 1) as u64)
        .read_line(&mut line)?;
    if line.pop() != Some('\n') || line.len() >= RESPONSE_LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(line)
}

fn parse(line: &str) -> Option<Vec<String>> {
    let mut rows = Vec::new();
    for text in line.strip_prefix("OK\t")?.split('\t') {
        if rows.len() == 6
            || text.is_empty()
            || text.len() > 1536
            || text.chars().any(char::is_control)
        {
            return None;
        }
        rows.push(text.to_owned());
    }
    Some(rows)
}

#[cfg(all(test, feature = "dev-fixtures"))]
impl LongConversionService {
    /// Satisfy only a request admitted by the real key path. There is no
    /// background consumer or reliance on thread timing in these tests.
    pub(crate) fn test_nano_service() -> Arc<Self> {
        Arc::new(super::gate_tests::service())
    }

    pub(crate) fn test_finish_nano(&self, surface: &str) -> bool {
        let Some(work) = lock(&self.shared.pending).take().filter(|w| w.generate) else {
            return false;
        };
        *lock(&self.shared.generated.0) = Some((
            Reading {
                key: work.key,
                text: work.reading,
            },
            vec![surface.into()],
        ));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_responses_are_terminal() {
        assert_eq!(parse("OK\t東京\t東亰").unwrap(), ["東京", "東亰"]);
        for bad in [
            "ERR",
            "OK\t",
            "OK\t有効\t",
            "OK\ta\rb",
            "OK\t1\t2\t3\t4\t5\t6\t7",
        ] {
            assert!(parse(bad).is_none());
        }
        assert!(read_line(&mut b"OK\ttorn".as_slice()).is_err());
        assert!(read_line(&mut vec![b'x'; RESPONSE_LIMIT + 2].as_slice()).is_err());
    }
}
