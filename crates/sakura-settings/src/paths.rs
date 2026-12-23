//! Canonical per-user settings paths.

use std::io;
use std::path::PathBuf;

fn local_root() -> io::Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "LOCALAPPDATA is unavailable for Sakura Input settings",
        )
    })?;
    Ok(PathBuf::from(local).join("SakuraInput"))
}

pub fn configuration() -> io::Result<PathBuf> {
    Ok(local_root()?.join("config").join("config.toml"))
}

pub fn user_dictionary() -> io::Result<PathBuf> {
    Ok(local_root()?.join(sakura_store::USER_DICTIONARY_RELATIVE_PATH))
}

pub fn learning() -> io::Result<PathBuf> {
    Ok(local_root()?.join("learning").join("log.bin"))
}

pub fn input_history() -> io::Result<PathBuf> {
    Ok(local_root()?.join("history").join("input.bin"))
}

pub fn timeout_diagnostics() -> io::Result<PathBuf> {
    Ok(local_root()?.join("diagnostics").join("ipc-timeouts.bin"))
}

/// Must stay in step with `sakura_ipc::diagnostics::default_disconnect_log_path`,
/// which is what the TSF DLL writes through. A settings build reading a
/// different file would report zero resets and look like a fixed product.
pub fn disconnect_diagnostics() -> io::Result<PathBuf> {
    Ok(local_root()?
        .join("diagnostics")
        .join("ipc-disconnects.bin"))
}

pub fn debug_trace() -> io::Result<PathBuf> {
    Ok(local_root()?.join("logs").join("debug.tsv"))
}

pub fn update_preferences() -> io::Result<PathBuf> {
    Ok(local_root()?.join("update").join("settings.txt"))
}

pub fn update_installer() -> io::Result<PathBuf> {
    Ok(local_root()?
        .join("update")
        .join("sakura_setup.pending.exe"))
}

pub fn update_log() -> io::Result<PathBuf> {
    Ok(local_root()?.join("update").join("install.log"))
}

#[cfg(test)]
mod tests {
    /// Settings' half of #530; the engine's half is the real-process test
    /// `a_running_engine_converts_with_a_word_saved_to_the_documented_user_dictionary`.
    #[test]
    fn user_dictionary_is_saved_to_the_documented_path() {
        let path = super::user_dictionary().expect("LOCALAPPDATA");
        assert!(
            path.ends_with(r"SakuraInput\userdict\user.tsv"),
            "{}",
            path.display()
        );
    }
}
