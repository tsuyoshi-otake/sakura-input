//! Interactive offline comparison only. Waiting here is never part of key dispatch.
use super::*;
use crate::dictionary;

pub struct Comparison {
    pub local: String,
    pub selected: String,
    pub state: RerankState,
}

impl std::fmt::Debug for Comparison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Comparison")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Preview {
    runtime: LongConversionRuntime,
    generation: u64,
}

impl Preview {
    pub fn open() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let directory = exe
            .parent()
            .ok_or_else(|| io::Error::other("missing directory"))?;
        let conversion = dictionary::open(&directory.join("dict").join("system.dic"))
            .map_err(|_| io::Error::other("dictionary unavailable"))?;
        let runtime = LongConversionRuntime::discover(conversion)?
            .filter(|runtime| preview_only(&runtime.service.shared.model_directory))
            .ok_or_else(|| io::Error::other("preview unavailable"))?;
        Ok(Self {
            runtime,
            generation: 0,
        })
    }

    /// Caller supplies an explicit example. No normal profile, learning or host access.
    pub fn compare(&mut self, previous: &str, reading: &str) -> io::Result<Comparison> {
        if previous.chars().count() > 64
            || previous.chars().any(char::is_control)
            || reading.is_empty()
            || reading.chars().count() > 32
            || !reading.chars().all(|ch| matches!(ch, 'ぁ'..='ゖ' | 'ー'))
        {
            return Err(io::Error::other("invalid example"));
        }
        let service = &self.runtime.service;
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| io::Error::other("session exhausted"))?;
        let generation = self.generation;
        let left = Left::from_commit(previous);
        let options = ConversionOptions {
            max_candidates: Limits::MAX_CANDIDATES,
            ..ConversionOptions::default()
        };
        let input = || RerankInput {
            reading,
            left,
            generate: false,
        };
        let mut state = service.schedule(1, 1, generation, input(), options, true);
        if state == RerankState::Queued {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut interval = Duration::from_millis(1);
            loop {
                if let Some(result) = lock(&service.shared.result)
                    .as_ref()
                    .filter(|r| r.key.generation == generation)
                {
                    state = result.state;
                    break;
                }
                if Instant::now() >= deadline {
                    state = RerankState::TimedOut;
                    break;
                }
                thread::sleep(interval);
                interval = (interval * 2).min(Duration::from_millis(32));
            }
        }
        service
            .shared
            .conversion
            .with_candidates(reading, options, |candidates| {
                let local = candidates.first()?.text().to_owned();
                let slot = if state == RerankState::Ready {
                    let chosen = service.selection(1, 1, generation, input(), 0, candidates);
                    state = lock(&service.shared.result)
                        .as_ref()
                        .map(|r| r.state)
                        .filter(|s| *s != RerankState::Ready)
                        .unwrap_or(RerankState::Stale);
                    chosen.unwrap_or(0)
                } else {
                    0
                };
                Some(Comparison {
                    local,
                    selected: candidates[slot].text().to_owned(),
                    state,
                })
            })
            .ok()
            .flatten()
            .ok_or_else(|| io::Error::other("conversion unavailable"))
    }
}
