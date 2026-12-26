//! Per-user configuration loading and loss-aware format upgrades.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::file_watch::FileWatch;

use sakura_core::{
    default_app_profiles, parse_preferences, serialize_preferences_with_profiles, AppProfile,
    AppearanceTheme, ParseError, Preferences, CONFIG_FORMAT_VERSION,
};

/// The appearance preference is independent of per-session input state, so it
/// can be safely reloaded without rebuilding pipe workers or their dispatchers.
const APPEARANCE_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    Parse(ParseError),
}

impl core::fmt::Display for LoadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "configuration file: {error}"),
            Self::Parse(error) => write!(f, "configuration syntax: {error}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ParseError> for LoadError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfiguration {
    pub preferences: Preferences,
    pub profiles: Vec<AppProfile>,
    pub source_version: u16,
    /// Original previous-version file retained during an automatic upgrade.
    pub backup: Option<PathBuf>,
}

pub fn load(path: &Path) -> Result<LoadedConfiguration, LoadError> {
    let mut configuration = load_runtime(path)?;
    if configuration.source_version < CONFIG_FORMAT_VERSION {
        let _update = match sakura_store::try_lock_file_for_update(path) {
            Ok(guard) => guard,
            // A settings writer already owns publication. Start with the last
            // readable snapshot and defer migration to a later startup.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(configuration),
            Err(error) => return Err(error.into()),
        };
        // Settings or another engine may have published after our first read.
        configuration = load_runtime(path)?;
        if configuration.source_version < CONFIG_FORMAT_VERSION {
            configuration.backup = Some(upgrade(
                path,
                configuration.preferences,
                &configuration.profiles,
                configuration.source_version,
            )?);
        }
    }
    Ok(configuration)
}

/// Loads a configuration snapshot for a live engine without performing the
/// one-time format upgrade used during startup. A background watcher must not
/// rewrite a file merely because it observed a new fingerprint; it either
/// publishes this complete, valid snapshot or keeps the last one active.
pub fn load_runtime(path: &Path) -> Result<LoadedConfiguration, LoadError> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let preferences = Preferences::default();
            return Ok(LoadedConfiguration {
                preferences,
                profiles: default_app_profiles(preferences),
                source_version: CONFIG_FORMAT_VERSION,
                backup: None,
            });
        }
        Err(error) => return Err(error.into()),
    };
    let parsed = parse_preferences(&source)?;
    Ok(LoadedConfiguration {
        preferences: parsed.preferences,
        profiles: parsed.profiles,
        source_version: parsed.source_version,
        backup: None,
    })
}

/// Loads only the appearance field without applying a format upgrade. A
/// background watcher must never rewrite a user file merely because it
/// noticed a change; a malformed or inaccessible file is reported to its
/// caller so the last published theme can remain active.
pub fn load_appearance(path: &Path) -> Result<AppearanceTheme, LoadError> {
    Ok(load_runtime(path)?.preferences.appearance_theme)
}

fn retryable(error: &LoadError) -> bool {
    matches!(error, LoadError::Io(e) if e.kind() != io::ErrorKind::InvalidData)
}

/// Owns the bounded background reload path for the global renderer appearance.
/// A successful load calls `publish`; failed loads deliberately leave the last
/// valid UI state untouched. Dropping the watcher always signals and joins its
/// thread, so it cannot survive the engine that owns the published state.
#[derive(Debug)]
pub struct AppearanceWatcher {
    stop: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl AppearanceWatcher {
    pub fn start<F>(path: PathBuf, publish: F) -> io::Result<Self>
    where
        F: Fn(AppearanceTheme) + Send + 'static,
    {
        Self::start_with_interval(path, publish, APPEARANCE_POLL_INTERVAL)
    }

    fn start_with_interval<F>(path: PathBuf, publish: F, interval: Duration) -> io::Result<Self>
    where
        F: Fn(AppearanceTheme) + Send + 'static,
    {
        let (stop, stopped) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("sakura-appearance".to_owned())
            .spawn(move || {
                FileWatch::new(interval).run(stopped, |watch| {
                    if let Some(Ok(value)) = watch.observe(&path, load_appearance, retryable) {
                        publish(value);
                    }
                });
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) -> thread::Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> thread::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.try_send(());
        }
        match self.thread.take() {
            Some(thread) => thread.join(),
            None => Ok(()),
        }
    }
}

impl Drop for AppearanceWatcher {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

/// Watches the complete user configuration for live input-setting changes.
///
/// The callback receives an immutable, fully parsed snapshot. A malformed or
/// inaccessible replacement never reaches the engine, and dropping the
/// watcher always signals and joins its thread before the owner can terminate.
#[derive(Debug)]
pub struct ConfigurationWatcher {
    stop: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigurationWatcher {
    pub fn start<F>(path: PathBuf, publish: F) -> io::Result<Self>
    where
        F: Fn(Preferences, Vec<AppProfile>) + Send + 'static,
    {
        Self::start_with_interval(path, publish, APPEARANCE_POLL_INTERVAL)
    }

    fn start_with_interval<F>(path: PathBuf, publish: F, interval: Duration) -> io::Result<Self>
    where
        F: Fn(Preferences, Vec<AppProfile>) + Send + 'static,
    {
        let (stop, stopped) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("sakura-configuration".to_owned())
            .spawn(move || {
                FileWatch::new(interval).run(stopped, |watch| {
                    if let Some(Ok(value)) = watch.observe(&path, load_runtime, retryable) {
                        publish(value.preferences, value.profiles);
                    }
                });
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) -> thread::Result<()> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> thread::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.try_send(());
        }
        match self.thread.take() {
            Some(thread) => thread.join(),
            None => Ok(()),
        }
    }
}

impl Drop for ConfigurationWatcher {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

pub fn default_path() -> io::Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "LOCALAPPDATA is unavailable for the per-user configuration",
        )
    })?;
    Ok(PathBuf::from(local)
        .join("SakuraInput")
        .join("config")
        .join("config.toml"))
}

fn upgrade(
    path: &Path,
    preferences: Preferences,
    profiles: &[AppProfile],
    source_version: u16,
) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "config path has no parent"))?;
    fs::create_dir_all(parent)?;
    let temporary = unique_sibling(path, "upgrade.tmp");
    let backup = unique_sibling(path, &format!("v{source_version}.bak"));

    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(serialize_preferences_with_profiles(preferences, profiles).as_bytes())?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }

    // The retained upgrade backup is a synced copy: the canonical file is
    // never renamed away, so it cannot be missing at any instant (#360 A4).
    if let Err(error) = copy_synced(path, &backup) {
        let _ = fs::remove_file(&backup);
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(backup)
}

fn copy_synced(source: &Path, destination: &Path) -> io::Result<()> {
    take_backup_copy_fault(destination)?;
    fs::copy(source, destination)?;
    OpenOptions::new().write(true).open(destination)?.sync_all()
}

// Test-only fault: the backup copy fails after a partial backup file
// exists, exercising the caller's cleanup of both partial artifacts.
#[cfg(test)]
thread_local! {
    static UPGRADE_BACKUP_COPY_FAULT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn take_backup_copy_fault(destination: &Path) -> io::Result<()> {
    if UPGRADE_BACKUP_COPY_FAULT.with(|flag| flag.replace(false)) {
        fs::write(destination, b"partial backup")?;
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected config upgrade backup copy fault",
        ));
    }
    Ok(())
}

#[cfg(not(test))]
fn take_backup_copy_fault(_destination: &Path) -> io::Result<()> {
    Ok(())
}

fn unique_sibling(path: &Path, suffix: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let first = parent.join(format!("{file_name}.{suffix}"));
    if !first.exists() {
        return first;
    }
    for sequence in 1..=u16::MAX {
        let candidate = parent.join(format!("{file_name}.{suffix}.{sequence}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{file_name}.{suffix}.overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn temporary_config(name: &str) -> PathBuf {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("sakura-config-{}-{name}-{id}", std::process::id()));
        fs::create_dir_all(&directory).expect("temporary directory");
        directory.join("config.toml")
    }

    /// Publishes `contents` the way every real writer does, as one rename of a
    /// complete file. An in-place `fs::write` truncates first, and a watcher
    /// poll that lands between the truncation and the write reads an empty
    /// file, which is a valid configuration of defaults (#379).
    fn replace_configuration(path: &Path, contents: &str) {
        let temporary = path.with_extension("toml.tmp");
        fs::write(&temporary, contents).expect("temporary configuration");
        fs::rename(&temporary, path).expect("publish configuration");
    }

    #[test]
    fn missing_file_uses_current_defaults_without_creating_state() {
        let path = temporary_config("missing");
        let loaded = load(&path).expect("defaults");
        assert_eq!(loaded.preferences, Preferences::default());
        assert_eq!(
            loaded.profiles,
            default_app_profiles(Preferences::default())
        );
        assert_eq!(loaded.source_version, CONFIG_FORMAT_VERSION);
        assert_eq!(loaded.backup, None);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn startup_does_not_replace_a_configuration_with_an_active_writer() {
        let path = temporary_config("upgrade-busy");
        let previous = "[settings]\nformat-version = \"1\"\nkeymap = \"atok\"\n";
        fs::write(&path, previous).expect("previous config");
        let writer = sakura_store::try_lock_file_for_update(&path).expect("hold settings lock");
        let loaded = load(&path).expect("use valid previous snapshot");
        assert_eq!(loaded.preferences.keymap_preset, sakura_core::Preset::Atok);
        assert!(loaded.backup.is_none());
        assert_eq!(fs::read_to_string(&path).expect("unchanged"), previous);
        drop(writer);
        assert!(load(&path).expect("retry at startup").backup.is_some());
        fs::remove_dir_all(path.parent().expect("parent")).expect("remove fixture");
    }

    #[test]
    fn previous_file_is_upgraded_and_the_exact_original_is_retained() {
        let path = temporary_config("upgrade");
        let previous = "[settings]\nformat-version = \"1\"\nkeymap = \"atok\"\nprediction = \"false\"\nunknown = \"keep in backup\"\n";
        fs::write(&path, previous).expect("previous config");

        let loaded = load(&path).expect("upgrade");

        assert_eq!(loaded.preferences.keymap_preset, sakura_core::Preset::Atok);
        assert!(!loaded.preferences.prediction_enabled);
        let backup = loaded.backup.expect("backup path");
        assert_eq!(fs::read_to_string(&backup).expect("backup"), previous);
        let current = fs::read_to_string(&path).expect("current");
        assert!(current.contains(&format!("format-version = \"{CONFIG_FORMAT_VERSION}\"")));
        assert_eq!(
            parse_preferences(&current)
                .expect("current parse")
                .preferences,
            loaded.preferences
        );
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn future_version_loads_known_fields_without_destructive_downgrade() {
        let path = temporary_config("future");
        let future = "[meta]\nformat-version = \"99\"\n[input]\nkeymap-preset = \"atok\"\nfuture = \"value\"\n";
        fs::write(&path, future).expect("future config");

        let loaded = load(&path).expect("forward compatible");

        assert_eq!(loaded.source_version, 99);
        assert_eq!(loaded.preferences.keymap_preset, sakura_core::Preset::Atok);
        assert_eq!(loaded.backup, None);
        assert_eq!(fs::read_to_string(&path).expect("unchanged"), future);
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn appearance_watcher_publishes_real_file_changes_and_keeps_the_last_valid_theme() {
        let path = temporary_config("appearance-watcher");
        let (published, received) = mpsc::channel();
        let watcher = AppearanceWatcher::start_with_interval(
            path.clone(),
            move |theme| published.send(theme).expect("test receiver"),
            Duration::from_millis(5),
        )
        .expect("watcher");
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            AppearanceTheme::Auto
        );

        replace_configuration(
            &path,
            "[meta]\nformat-version = \"4\"\n\n[appearance]\ntheme = \"dark\"\n",
        );
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("dark publication"),
            AppearanceTheme::Dark
        );

        // A transient, malformed save must not reset the already-published
        // dark theme to Auto or wake the renderer with a guessed palette.
        replace_configuration(&path, "[appearance]\ntheme = \"dark\"\ntheme = \"light\"\n");
        assert!(received.recv_timeout(Duration::from_millis(80)).is_err());

        replace_configuration(
            &path,
            "[meta]\nformat-version = \"4\"\n\n[appearance]\ntheme = \"light\"\n",
        );
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("light publication"),
            AppearanceTheme::Light
        );

        replace_configuration(
            &path,
            "[meta]\nformat-version = \"4\"\n\n[appearance]\ntheme = \"auto\"\n",
        );
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("auto publication"),
            AppearanceTheme::Auto
        );

        watcher.stop().expect("watcher stops and joins");
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn configuration_recovers_when_a_transient_lock_is_released() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = temporary_config("review");
        let (published, received) = mpsc::channel();
        let watcher = ConfigurationWatcher::start_with_interval(
            path.clone(),
            move |prefs, _| published.send(prefs.keymap_preset).unwrap(),
            Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            Preferences::default().keymap_preset
        );
        let file = path.with_extension("new");
        fs::write(&file, "[input]\nkeymap-preset = \"atok\"\n").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(4)
            .open(&file)
            .unwrap();
        fs::rename(&file, &path).unwrap();

        assert!(load_runtime(&path).is_err());
        assert!(received.recv_timeout(Duration::from_millis(120)).is_err());
        drop(held);

        assert_eq!(
            load_runtime(&path).unwrap().preferences.keymap_preset,
            sakura_core::Preset::Atok
        );
        let observed = received.recv_timeout(Duration::from_secs(3));
        replace_configuration(&path, "[input]\nkeymap-preset = \"ms-ime\"\n");
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            sakura_core::Preset::MsIme
        );
        watcher.stop().unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(observed, Ok(sakura_core::Preset::Atok));
    }

    #[test]
    fn configuration_watcher_publishes_complete_valid_snapshots_only() {
        let path = temporary_config("configuration-watcher");
        let (published, received) = mpsc::channel();
        let watcher = ConfigurationWatcher::start_with_interval(
            path.clone(),
            move |preferences, profiles| {
                published
                    .send((preferences, profiles))
                    .expect("test receiver");
            },
            Duration::from_millis(5),
        )
        .expect("watcher");
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap().0,
            Preferences::default()
        );

        replace_configuration(
            &path,
            "[meta]\nformat-version = \"4\"\n\n[input]\nkeymap-preset = \"atok\"\nprediction-enabled = \"false\"\nassociation-enabled = \"false\"\n",
        );
        let (preferences, profiles) = received
            .recv_timeout(Duration::from_secs(1))
            .expect("initial publication");
        assert_eq!(preferences.keymap_preset, sakura_core::Preset::Atok);
        assert!(!preferences.prediction_enabled);
        assert!(!preferences.association_enabled);
        assert_eq!(profiles, default_app_profiles(preferences));

        // A transient malformed save must never replace a valid snapshot.
        replace_configuration(
            &path,
            "[input]\nkeymap-preset = \"ms-ime\"\nkeymap-preset = \"atok\"\n",
        );
        assert!(received.recv_timeout(Duration::from_millis(80)).is_err());

        replace_configuration(
            &path,
            "[meta]\nformat-version = \"4\"\n\n[input]\nkeymap-preset = \"ms-ime\"\nprediction-enabled = \"true\"\nassociation-enabled = \"true\"\n\n[width]\nalnum = \"full\"\n\n[profile.code.exe]\ndefault-mode = \"hiragana\"\nprediction-enabled = \"true\"\nsuggest-accept = \"tab\"\n",
        );
        let (preferences, profiles) = received
            .recv_timeout(Duration::from_secs(1))
            .expect("updated publication");
        assert_eq!(preferences.keymap_preset, sakura_core::Preset::MsIme);
        assert!(preferences.prediction_enabled);
        assert!(preferences.association_enabled);
        assert_eq!(preferences.normalizer.width.alnum, sakura_core::Width::Full);
        assert!(profiles.iter().any(|profile| profile.matches("code.exe")));

        watcher.stop().expect("watcher stops and joins");
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    // #360 A4 helpers and contracts: the upgrade publishes with a single
    // rename, so the canonical file is never absent (E1); a failed publish
    // keeps it byte-identical with no temporary left (E2); the retained
    // backup is a synced copy holding the pre-upgrade bytes (E3).

    fn sibling_names(path: &Path) -> Vec<String> {
        let mut names = fs::read_dir(path.parent().expect("sibling directory"))
            .expect("list siblings")
            .map(|entry| {
                entry
                    .expect("directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[cfg(windows)]
    fn hold_without_delete_share(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .expect("held handle without delete share")
    }

    // E1/E3: a successful upgrade retains the v1 backup byte-for-byte and
    // leaves no temporary publication files.
    #[test]
    fn upgrade_leaves_no_publish_artifacts_and_retains_exact_backup() {
        let path = temporary_config("upgrade-clean");
        let previous = "[settings]\nformat-version = \"1\"\nkeymap = \"atok\"\n";
        fs::write(&path, previous).expect("previous config");

        load(&path).expect("upgrade");

        assert_eq!(
            sibling_names(&path),
            [
                "config.toml",
                "config.toml.v1.bak",
                "config.toml.writer.lock"
            ]
        );
        assert_eq!(
            fs::read_to_string(path.with_file_name("config.toml.v1.bak")).expect("backup"),
            previous
        );
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    // E2/E3: when the replacement rename cannot run, the old file stays
    // byte-identical, no temporary is stranded, and the synced backup copy
    // still holds the pre-upgrade bytes.
    #[test]
    #[cfg(windows)]
    fn upgrade_publish_failure_keeps_canonical_and_removes_temporary() {
        let path = temporary_config("upgrade-failure");
        let previous = "[settings]\nformat-version = \"1\"\nkeymap = \"atok\"\n";
        fs::write(&path, previous).expect("previous config");
        let _held = hold_without_delete_share(&path);

        load(&path).expect_err("publish rename blocked");

        assert_eq!(fs::read_to_string(&path).expect("canonical"), previous);
        for name in sibling_names(&path) {
            assert!(!name.contains(".tmp"), "publish temporary stranded: {name}");
        }
        assert_eq!(
            fs::read_to_string(path.with_file_name("config.toml.v1.bak")).expect("retained backup"),
            previous
        );
        drop(_held);
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }

    // E2/E3: a backup-copy failure removes the partial backup and the
    // temporary file and leaves the canonical config untouched; the next load
    // without the fault upgrades normally.
    #[test]
    fn upgrade_backup_copy_failure_keeps_canonical_and_removes_artifacts() {
        let path = temporary_config("upgrade-backup-failure");
        let previous = "[settings]\nformat-version = \"1\"\nkeymap = \"atok\"\n";
        fs::write(&path, previous).expect("previous config");

        UPGRADE_BACKUP_COPY_FAULT.with(|flag| flag.set(true));
        load(&path).expect_err("backup copy failure");

        assert_eq!(fs::read_to_string(&path).expect("canonical"), previous);
        assert_eq!(
            sibling_names(&path),
            ["config.toml", "config.toml.writer.lock"],
            "partial backup and temporary were removed"
        );

        load(&path).expect("upgrade retries");
        assert_eq!(
            sibling_names(&path),
            [
                "config.toml",
                "config.toml.v1.bak",
                "config.toml.writer.lock"
            ]
        );
        let _ = fs::remove_dir_all(path.parent().expect("parent"));
    }
}
