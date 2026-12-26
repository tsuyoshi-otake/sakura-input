use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Serializes cooperating writers across processes, including first creation.
/// The OS releases the lock on process exit. The sidecar stays in place so
/// contenders always lock the same file even when the destination is replaced.
/// Returns WouldBlock on contention. Callers own their wait policy and must
/// retain the returned handle from before reading through final publication.
pub fn try_lock_file_for_update(path: &Path) -> io::Result<File> {
    let mut name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "update path has no filename"))?
        .to_os_string();
    name.push(".writer.lock");
    let lock_path = path.with_file_name(name);
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Disallow replacing the lock file while any participant has it open.
        options.share_mode(0x0001 | 0x0002); // FILE_SHARE_READ | FILE_SHARE_WRITE
    }
    let lock_file = options.open(lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => Ok(lock_file),
        Err(TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
        Err(TryLockError::Error(error)) => Err(error),
    }
}
