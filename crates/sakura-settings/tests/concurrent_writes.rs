#![cfg(windows)]

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sakura_core::AppearanceTheme;
use sakura_settings::configuration::ConfigurationDocument;
use sakura_settings::formats::DictionaryFormat;
use sakura_settings::user_dictionary::{self, DictionaryError};
use sakura_store::{try_lock_file_for_update, USER_DICTIONARY_RELATIVE_PATH};

static NEXT_PROFILE: AtomicU64 = AtomicU64::new(0);

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let id = NEXT_PROFILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "sakura-settings-writes-{}-{id}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("isolated profile");
        Self(path)
    }

    fn dictionary(&self) -> PathBuf {
        self.0
            .join("SakuraInput")
            .join(USER_DICTIONARY_RELATIVE_PATH)
    }

    fn configuration(&self) -> PathBuf {
        self.0.join("SakuraInput/config/config.toml")
    }

    fn start(&self, arguments: &[&str]) -> SettingsChild {
        SettingsChild(
            Command::new(env!("CARGO_BIN_EXE_sakura_settings_payload"))
                .args(arguments)
                .current_dir(&self.0)
                .env("LOCALAPPDATA", &self.0)
                .env_remove(sakura_settings::CALLER_DIRECTORY_VARIABLE)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .expect("start settings CLI"),
        )
    }

    fn run_parallel(&self, first: &[&str], second: &[&str]) {
        let first = self.start(first);
        let second = self.start(second);
        assert!(first.wait().success());
        assert!(second.wait().success());
    }

    fn assert_surfaces(&self, expected: &[&str]) {
        let dictionary = user_dictionary::load(&self.dictionary()).expect("load dictionary");
        let mut surfaces: Vec<_> = dictionary
            .entries()
            .iter()
            .map(|entry| entry.surface.as_str())
            .collect();
        surfaces.sort_unstable();
        assert_eq!(surfaces, expected);
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SettingsChild(Child);

impl SettingsChild {
    fn wait(mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.try_wait().expect("check settings CLI") {
                return status;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "settings CLI exceeded its test deadline"
            );
            thread::sleep(Duration::from_millis(10).min(remaining));
        }
    }
}

impl Drop for SettingsChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn successful_parallel_cli_writes_keep_both_updates() {
    for _ in 0..8 {
        let profile = Profile::new();
        profile.run_parallel(
            &["dictionary", "add", "さくら", "桜", "noun"],
            &["dictionary", "add", "さくら", "櫻", "noun"],
        );
        profile.assert_surfaces(&["桜", "櫻"]);
    }

    let profile = Profile::new();
    fs::write(
        profile.0.join("merge.tsv"),
        "# mozc\nつき\t月\t名詞\timported\n",
    )
    .expect("import fixture");
    profile.run_parallel(
        &["dictionary", "add", "さくら", "桜", "noun"],
        &["dictionary", "import", "merge.tsv", "mozc", "merge"],
    );
    profile.assert_surfaces(&["月", "桜"]);
    profile.run_parallel(
        &[
            "dictionary",
            "update",
            "さくら",
            "桜",
            "さくら",
            "櫻",
            "noun",
        ],
        &["dictionary", "delete", "つき", "月"],
    );
    profile.assert_surfaces(&["櫻"]);
}

#[test]
fn contended_dictionary_write_fails_explicitly_and_can_be_retried() {
    let profile = Profile::new();
    let path = profile.dictionary();
    let held = try_lock_file_for_update(&path).expect("hold another writer's lock");
    let arguments = ["dictionary", "add", "さくら", "桜", "noun"];
    let status = profile.start(&arguments).wait();
    assert_eq!(status.code(), Some(1));
    assert!(!path.exists());
    drop(held);

    assert!(profile.start(&arguments).wait().success());
    profile.assert_surfaces(&["桜"]);
}

#[test]
fn stale_selected_dictionary_edits_preserve_a_newer_row() {
    let profile = Profile::new();
    let path = profile.dictionary();
    assert!(profile
        .start(&["dictionary", "add", "さくら", "桜", "noun", "original"])
        .wait()
        .success());
    let original = user_dictionary::load(&path)
        .expect("load original")
        .entries()[0]
        .clone();
    assert!(profile
        .start(&[
            "dictionary",
            "update",
            "さくら",
            "桜",
            "さくら",
            "桜",
            "noun",
            "changed"
        ])
        .wait()
        .success());
    let before = fs::read(&path).expect("current dictionary");
    let mut replacement = original.clone();
    replacement.comment = "stale edit".to_owned();
    for outcome in [
        user_dictionary::update_selected(&path, &original, replacement),
        user_dictionary::delete_selected(&path, &original),
    ] {
        assert!(
            matches!(outcome, Err(DictionaryError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }
    assert!(user_dictionary::export(&path, &path, DictionaryFormat::Mozc).is_err());
    assert_eq!(fs::read(&path).expect("dictionary preserved"), before);
}

#[test]
fn stale_global_and_profile_edits_cannot_overwrite_cli_and_reload_allows_resave() {
    let profile = Profile::new();
    let path = profile.configuration();
    assert!(profile
        .start(&["config", "set", "prediction", "on"])
        .wait()
        .success());
    let original = ConfigurationDocument::load(&path).expect("open current config");
    let mut stale_gui = original.clone();
    let mut stale_profile = original;
    stale_gui.preferences.appearance_theme = AppearanceTheme::Dark;
    let mut added_profile = stale_profile.profiles[0].clone();
    added_profile.process_name = "notes.exe".to_owned();
    stale_profile
        .upsert_profile(added_profile)
        .expect("edit profile");
    assert!(profile
        .start(&["config", "set", "prediction", "off"])
        .wait()
        .success());
    let current = fs::read(&path).expect("config written by CLI");
    for result in [stale_gui.save(&path), stale_profile.save(&path)] {
        assert_eq!(
            result.expect_err("stale window must fail").kind(),
            io::ErrorKind::WouldBlock
        );
    }
    assert_eq!(
        stale_gui.preferences.appearance_theme,
        AppearanceTheme::Dark
    );
    assert_eq!(fs::read(&path).expect("configuration preserved"), current);

    let mut reloaded = ConfigurationDocument::load(&path).expect("reload configuration");
    reloaded.preferences.appearance_theme = stale_gui.preferences.appearance_theme;
    reloaded.save(&path).expect("save reloaded window");
    reloaded.save(&path).expect("save same window again");
    assert!(profile
        .start(&["config", "set", "prediction", "on"])
        .wait()
        .success());
    let latest = ConfigurationDocument::load(&path).expect("load CLI update");
    assert_eq!(latest.preferences.appearance_theme, AppearanceTheme::Dark);
    assert!(latest.preferences.prediction_enabled);
}

#[test]
fn on_disk_future_format_is_preserved_after_editor_opens_current_format() {
    let profile = Profile::new();
    let path = profile.configuration();
    let mut open = ConfigurationDocument::load(&path).expect("open missing config");
    open.save(&path).expect("create config");
    let future =
        b"[meta]\r\nformat-version = \"99\"\r\n\r\n[input]\r\nfuture-setting = \"keep\"\r\n";
    fs::write(&path, future).expect("new format published");
    open.preferences.appearance_theme = AppearanceTheme::Dark;
    assert_eq!(
        open.save(&path).expect_err("future config").kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(fs::read(&path).expect("future bytes preserved"), future);
}
