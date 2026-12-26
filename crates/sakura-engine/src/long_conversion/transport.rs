//! One request at a time. Dropping a failed client retires the child before
//! joining its reader, so a late frame cannot be used by a new request.
use super::{CandidateScore, ModelCandidate, RerankState, WORKER_RESPONSE_TIMEOUT};
use sakura_rerank_proto::{Candidate as WireCandidate, Frame, Limits};
use std::borrow::Cow;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

// The stdio reranker loads both models before reading its first request.
// Unlike Mitsume it sends no READY frame. Allow that startup on the
// background thread once per child, then charge only the inference budget.
const RERANKER_FIRST_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Client<T> {
    child: Child,
    input: ChildStdin,
    responses: mpsc::Receiver<io::Result<T>>,
    reader: Option<JoinHandle<()>>,
    next_response_timeout: Duration,
}

impl<T: Send + 'static> Client<T> {
    pub(super) fn spawn(
        command: &mut Command,
        read: fn(&mut BufReader<ChildStdout>) -> io::Result<T>,
    ) -> io::Result<Self> {
        use std::os::windows::process::CommandExt;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(crate::process_priority::INFERENCE_CREATION_FLAGS)
            .spawn()?;
        let Some(input) = child.stdin.take() else {
            terminate_child(&mut child);
            return Err(io::Error::other("neural worker stdin was not piped"));
        };
        let Some(output) = child.stdout.take() else {
            terminate_child(&mut child);
            return Err(io::Error::other("neural worker stdout was not piped"));
        };
        let mut output = BufReader::new(output);
        let (send, responses) = mpsc::sync_channel(2);
        let reader = match thread::Builder::new()
            .name("sakura-neural-response".to_owned())
            .spawn(move || loop {
                let response = read(&mut output);
                let terminal = response.is_err();
                if send.try_send(response).is_err() || terminal {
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
            next_response_timeout: WORKER_RESPONSE_TIMEOUT,
        })
    }

    pub(super) fn receive(&self, timeout: Duration) -> Result<T, RerankState> {
        match self.responses.recv_timeout(timeout) {
            Ok(Ok(value)) => Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RerankState::TimedOut),
            _ => Err(RerankState::Failed),
        }
    }

    pub(super) fn exchange(&mut self, frame: &[u8]) -> Result<T, RerankState> {
        self.input
            .write_all(frame)
            .and_then(|_| self.input.flush())
            .map_err(|_| RerankState::Failed)?;
        let timeout = std::mem::replace(&mut self.next_response_timeout, WORKER_RESPONSE_TIMEOUT);
        self.receive(timeout)
    }
}

pub(super) type ProcessClient = Client<WorkerResponse>;

impl ProcessClient {
    pub(super) fn start(worker_path: &Path, model_directory: &Path) -> io::Result<Self> {
        let mode = "--stdio";
        #[cfg(feature = "continuation-preview")]
        let mode = if super::preview_only(model_directory) {
            "--preview-stdio"
        } else {
            mode
        };

        let mut client = Self::spawn(
            Command::new(worker_path)
                .arg(mode)
                .arg("--model-dir")
                .arg(model_directory),
            read_worker_response,
        )?;
        client.next_response_timeout = RERANKER_FIRST_RESPONSE_TIMEOUT;
        Ok(client)
    }

    pub(super) fn score(
        &mut self,
        request_id: u64,
        candidates: &[ModelCandidate],
        context: &[u8],
    ) -> Result<Vec<CandidateScore>, RerankState> {
        let frame =
            encode_request(request_id, candidates, context).map_err(|_| RerankState::Failed)?;
        let response = self.exchange(&frame)?;
        if response.request_id != request_id || response.status != 0 {
            return Err(RerankState::Failed);
        }
        Ok(response.scores)
    }
}

impl<T> Drop for Client<T> {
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
pub(super) struct WorkerResponse {
    request_id: u64,
    status: u16,
    scores: Vec<CandidateScore>,
}

pub(super) fn encode_request(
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
pub(super) fn read_worker_response(input: &mut impl Read) -> io::Result<WorkerResponse> {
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
