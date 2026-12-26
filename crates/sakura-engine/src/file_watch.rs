//! One observation per stable file version. Parse errors belong to that
//! version. An I/O failure belongs to the attempt and must not consume it.
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, SystemTime};

const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fingerprint {
    Missing,
    Present {
        bytes: u64,
        modified: Option<SystemTime>,
        created: Option<SystemTime>,
    },
}

fn fingerprint(path: &Path) -> io::Result<Fingerprint> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Fingerprint::Present {
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Fingerprint::Missing),
        Err(error) => Err(error),
    }
}

/// A watcher owns one serial polling loop. The caller may also take the
/// initial observation synchronously before transferring it to the thread.
pub(crate) struct FileWatch {
    interval: Duration,
    backoff: Duration,
    settled: Option<Fingerprint>,
}

impl FileWatch {
    pub(crate) fn new(interval: Duration) -> Self {
        Self {
            interval,
            backoff: interval,
            settled: None,
        }
    }

    fn delay(&self) -> Duration {
        if self.backoff == self.interval {
            return self.interval;
        }
        // Disperse retries even after reaching the cap. No sleeping on
        // the input path, and the stop channel interrupts the entire delay.
        let jitter = RandomState::new().hash_one(self.backoff) % 251;
        self.backoff.mul_f64(0.75 + jitter as f64 / 1000.0)
    }

    fn failed(&mut self) {
        self.backoff = self.backoff.saturating_mul(2).min(MAX_BACKOFF);
    }

    pub(crate) fn observe<T, E: From<io::Error>>(
        &mut self,
        path: &Path,
        read: impl FnOnce(&Path) -> Result<T, E>,
        retryable: fn(&E) -> bool,
    ) -> Option<Result<T, E>> {
        let before = match fingerprint(path) {
            Ok(version) => version,
            Err(error) => {
                self.failed();
                return Some(Err(error.into()));
            }
        };
        if self.settled == Some(before) {
            self.backoff = self.interval;
            return None;
        }
        let result = read(path);
        if result.as_ref().is_err_and(retryable) {
            self.failed();
            return Some(result);
        }
        match fingerprint(path) {
            Err(error) => {
                self.failed();
                Some(Err(error.into()))
            }
            Ok(after) if after != before => {
                // No stable version was read. Reconsider the current file on
                // the next ordinary tick, without publishing a stale snapshot.
                self.backoff = self.interval;
                None
            }
            Ok(_) => {
                self.backoff = self.interval;
                self.settled = Some(before);
                Some(result)
            }
        }
    }

    pub(crate) fn run(mut self, stop: Receiver<()>, mut poll: impl FnMut(&mut Self)) {
        while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(self.delay()) {
            poll(&mut self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stable_content_is_settled_and_stop_interrupts_backoff() {
        let path = std::env::temp_dir().join(format!("sakura-watch-{}", std::process::id()));
        let interval = Duration::from_millis(10);
        let mut watch = FileWatch::new(interval);
        fs::write(&path, "first").unwrap();
        let stale = watch.observe(
            &path,
            |p| {
                let old = fs::read(p)?;
                fs::write(p, "replacement")?;
                Ok::<_, io::Error>(old)
            },
            |_| true,
        );
        assert!(stale.is_none());
        let fail = |_: &Path| Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied));
        for _ in 0..20 {
            assert!(watch.observe(&path, fail, |_| true).unwrap().is_err());
            assert!(watch.delay() > interval && watch.delay() <= MAX_BACKOFF);
        }
        assert_eq!(watch.backoff, MAX_BACKOFF);
        assert_eq!(
            watch
                .observe(&path, |p| fs::read(p), |_| true)
                .unwrap()
                .unwrap(),
            b"replacement"
        );
        assert_eq!(watch.delay(), interval);
        assert!(watch.observe(&path, fail, |_| true).is_none());
        fs::write(&path, "bad").unwrap();
        assert!(watch.observe(&path, fail, |_| false).unwrap().is_err());
        assert!(watch.observe(&path, fail, |_| true).is_none());
        fs::remove_file(&path).unwrap();
        assert!(watch.observe(&path, fail, |_| true).unwrap().is_err());
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(()).unwrap();
        watch.run(rx, |_| panic!("stop must win"));
    }
}
