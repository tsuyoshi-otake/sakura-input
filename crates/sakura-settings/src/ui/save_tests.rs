use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture {
    app: App,
    directory: PathBuf,
    _desktop: std::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    fn new() -> Self {
        let desktop = native_test_guard();
        register_window_class().expect("register settings classes");
        let window = create_main_window().expect("create settings window");
        let mut app = App::new(window).expect("create settings controls");
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("tmp")
            .join(format!(
                "sakura-settings-save-{unique}-{}",
                std::process::id()
            ));
        std::fs::create_dir_all(&directory).unwrap();
        app.configuration_path = directory.join("config.toml");
        app.configuration = ConfigurationDocument::default();
        app.configuration.preferences.input_support.enabled = !InputSupport::default().enabled;
        app.configuration.save(&app.configuration_path).unwrap();
        app.populate_general();
        let provider = app
            .general
            .ai_providers
            .iter()
            .position(|p| *p == AiProvider::OpenAi)
            .unwrap();
        select_combo(app.general.ai_provider, provider);
        select_combo(
            app.general.ai_auth,
            enum_index(&AiAuth::ALL, AiAuth::Bearer),
        );
        set_text(
            app.general.ai_endpoint,
            AiProvider::OpenAi.default_endpoint(),
        );
        set_text(app.general.profile_process, "settings-regression.exe");
        Self {
            app,
            directory,
            _desktop: desktop,
        }
    }

    fn saved(&self) -> ConfigurationDocument {
        ConfigurationDocument::load(&self.app.configuration_path).unwrap()
    }

    fn change_prediction_externally(&self) -> ConfigurationDocument {
        let mut external = self.saved();
        external.preferences.prediction_enabled = !external.preferences.prediction_enabled;
        external.save(&self.app.configuration_path).unwrap();
        external
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: this fixture owns both native windows; no message pump or worker uses them.
        unsafe {
            let owner = GetWindow(self.app.window, GW_OWNER).ok();
            let _ = DestroyWindow(self.app.window);
            if let Some(owner) = owner {
                let _ = DestroyWindow(owner);
            }
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn reset_then_profile_save_keeps_unapplied_global_preferences() {
    let mut fixture = Fixture::new();
    let original = fixture.saved().preferences;
    let reset = fixture.app.general.input_support_reset;
    fixture.app.handle_command(reset, 0).unwrap();
    assert_eq!(
        is_checked(fixture.app.general.input_support_enabled),
        InputSupport::default().enabled
    );
    fixture.app.save_profile().unwrap();
    assert_eq!(
        fixture.saved().preferences,
        original,
        "profile save must not publish the staged reset"
    );
    assert!(fixture
        .saved()
        .profiles
        .iter()
        .any(|p| p.process_name == "settings-regression.exe"));
}

#[test]
fn failed_global_validation_does_not_leak_into_profile_save() {
    let mut fixture = Fixture::new();
    let original = fixture.saved().preferences;
    let mut store = Store::new(&fixture, None);
    select_combo(fixture.app.general.keymap, 1);
    let provider = fixture
        .app
        .general
        .ai_providers
        .iter()
        .position(|p| *p != AiProvider::ChatGptCodex)
        .unwrap();
    select_combo(fixture.app.general.ai_provider, provider);
    set_text(fixture.app.general.ai_endpoint, "invalid-endpoint");
    assert!(
        fixture.app.save_global_settings_to(&mut store).is_err(),
        "invalid endpoint must fail before any registry write"
    );
    assert!(store.calls.is_empty());
    fixture.app.save_profile().unwrap();
    assert_eq!(
        fixture.saved().preferences,
        original,
        "validation failure must leave the saved snapshot intact"
    );
}

#[test]
fn failed_profile_save_does_not_change_the_saved_snapshot() {
    let mut fixture = Fixture::new();
    let original = fixture.app.configuration.clone();
    let blocked = fixture.directory.join("not-a-directory");
    std::fs::write(&blocked, b"block publication").unwrap();
    fixture.app.configuration_path = blocked.join("config.toml");
    assert!(fixture.app.save_profile().is_err());
    assert_eq!(fixture.app.configuration, original);
}

#[test]
fn failed_profile_delete_preserves_the_saved_snapshot() {
    let mut fixture = Fixture::new();
    fixture.app.save_profile().unwrap();
    let original = fixture.app.configuration.clone();
    let blocked = fixture.directory.join("not-a-directory");
    std::fs::write(&blocked, b"block publication").unwrap();
    fixture.app.configuration_path = blocked.join("config.toml");
    assert!(fixture.app.delete_profile().is_err());
    assert_eq!(fixture.app.configuration, original);
}

fn assert_reopen_guidance(error: &str) {
    assert!(error.contains("未保存の変更を控え"), "{error}");
    assert!(error.contains("設定画面を開き直"), "{error}");
    assert!(error.contains("変更を加え直"), "{error}");
    assert!(!error.contains("もう一度［適用］"), "{error}");
    assert!(!error.contains("changed since it was opened"), "{error}");
}

#[test]
fn stale_profile_save_and_delete_preserve_edits_and_guide_reopening() {
    let mut fixture = Fixture::new();
    fixture.app.save_profile().unwrap();
    let original = fixture.app.configuration.clone();
    let external = fixture.change_prediction_externally();
    let prediction = fixture.app.general.profile_prediction;
    let draft = !is_checked(prediction);
    set_checked(prediction, draft);

    assert_reopen_guidance(&fixture.app.save_profile().unwrap_err());
    assert_eq!(fixture.app.configuration, original);
    assert_eq!(fixture.saved(), external);
    assert_eq!(is_checked(prediction), draft);

    assert_reopen_guidance(&fixture.app.delete_profile().unwrap_err());
    assert_eq!(fixture.app.configuration, original);
    assert_eq!(fixture.saved(), external);
    assert_eq!(is_checked(prediction), draft);
    assert_eq!(
        window_text(fixture.app.general.profile_process),
        "settings-regression.exe"
    );
}

#[test]
fn reset_then_profile_delete_does_not_publish_the_reset() {
    let mut fixture = Fixture::new();
    fixture.app.save_profile().unwrap();
    let original = fixture.saved().preferences;
    fixture
        .app
        .handle_command(fixture.app.general.input_support_reset, 0)
        .unwrap();
    fixture.app.delete_profile().unwrap();
    assert_eq!(fixture.saved().preferences, original);
    assert!(!fixture
        .saved()
        .profiles
        .iter()
        .any(|p| p.process_name == "settings-regression.exe"));
}

/// Real isolated TOML publication, injected registry/credential stores. No
/// current-user registry or Credential Manager writes are permitted here.
struct Store {
    path: PathBuf,
    fail: Option<save::SaveStage>,
    calls: Vec<save::SaveStage>,
    credential_saved: bool,
    credential_destination: Option<AiTextPreferences>,
    preferences: Option<AiTextPreferences>,
    ai_model: Option<AiModel>,
}

impl Store {
    fn new(fixture: &Fixture, fail: Option<save::SaveStage>) -> Self {
        Self {
            path: fixture.app.configuration_path.clone(),
            fail,
            calls: Vec::new(),
            credential_saved: false,
            credential_destination: None,
            preferences: None,
            ai_model: None,
        }
    }

    fn attempt(&mut self, stage: save::SaveStage) -> Result<(), String> {
        self.calls.push(stage);
        if self.fail == Some(stage) {
            Err("injected write failure".to_owned())
        } else {
            Ok(())
        }
    }
}

impl save::SettingsStore for Store {
    fn configuration(&mut self, document: &mut ConfigurationDocument) -> std::io::Result<()> {
        // An ordinary WouldBlock must retain the retry guidance even though
        // a stale document reports the same I/O kind.
        self.attempt(save::SaveStage::Configuration)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::WouldBlock, e))?;
        document.save(&self.path)
    }
    fn ai_text_key(&mut self, _: AiTextKey) -> Result<(), String> {
        self.attempt(save::SaveStage::AiTextKey)
    }
    fn ai_preferences(&mut self, value: &AiTextPreferences) -> Result<(), String> {
        self.attempt(save::SaveStage::AiPreferences)?;
        self.ai_model = Some(value.model);
        self.preferences = Some(value.clone());
        Ok(())
    }
    fn api_key(&mut self, preferences: &AiTextPreferences, _: &str) -> Result<(), String> {
        self.attempt(save::SaveStage::ApiKey)?;
        self.credential_saved = true;
        self.credential_destination = Some(preferences.clone());
        Ok(())
    }
}

#[test]
fn stale_global_save_preserves_external_changes_and_guides_reopening() {
    let mut fixture = Fixture::new();
    let mut store = Store::new(&fixture, None);
    let external = fixture.change_prediction_externally();

    select_combo(fixture.app.general.keymap, 1);
    let first = fixture.app.save_global_settings_to(&mut store).unwrap_err();
    let retry = fixture.app.save_global_settings_to(&mut store).unwrap_err();
    assert_eq!(fixture.saved(), external);
    assert_eq!(store.calls, [save::SaveStage::Configuration; 2]);

    fixture.app.configuration = fixture.saved();
    fixture.app.populate_general();
    select_combo(fixture.app.general.keymap, 1);
    fixture.app.save_global_settings_to(&mut store).unwrap();
    let saved = fixture.saved().preferences;
    assert_eq!(
        saved.prediction_enabled,
        external.preferences.prediction_enabled
    );
    assert_eq!(saved.keymap_preset, Preset::Atok);

    assert_reopen_guidance(&first);
    assert_reopen_guidance(&retry);
}

#[test]
fn each_model_is_saved_and_an_unsupported_effort_blocks_every_write() {
    let mut fixture = Fixture::new();
    for (index, model) in AiModel::ALL.into_iter().enumerate() {
        select_combo(fixture.app.general.ai_model, index);
        for effort in [AiEffort::Low, AiEffort::None] {
            select_combo(
                fixture.app.general.ai_effort,
                enum_index(&AiEffort::ALL, effort),
            );
            let mut store = Store::new(&fixture, None);
            let saved = fixture.app.save_global_settings_to(&mut store);
            if model.supports_effort(effort) {
                saved.unwrap();
                assert_eq!(store.ai_model, Some(model));
            } else {
                assert!(saved.unwrap_err().contains("Effort"));
                assert!(store.calls.is_empty(), "{model:?} with {effort:?}");
            }
        }
    }
}

#[test]
fn oversized_api_key_prevents_every_write_and_keeps_the_saved_snapshot() {
    let mut fixture = Fixture::new();
    let original = fixture.saved();
    let mut store = Store::new(&fixture, None);
    select_combo(fixture.app.general.keymap, 1);
    let invalid = "x".repeat(2049);
    set_text(fixture.app.general.ai_api_key, &invalid);
    let error = fixture.app.save_global_settings_to(&mut store).unwrap_err();
    assert!(error.contains("APIキー"));
    assert!(!error.contains(&invalid));
    assert!(store.calls.is_empty());
    assert_eq!(fixture.saved(), original);
    assert_eq!(fixture.app.configuration, original);
    fixture.app.save_profile().unwrap();
    assert_eq!(fixture.saved().preferences, original.preferences);
}

#[test]
fn each_store_failure_reports_committed_uncertain_and_unattempted_settings() {
    use save::SaveStage::*;
    let stages = [Configuration, AiTextKey, ApiKey, AiPreferences];
    let labels = [
        "入力・変換の設定",
        "文章変換キー",
        "APIキー",
        "AI文章変換の設定",
    ];
    for (index, stage) in stages.into_iter().enumerate() {
        let mut fixture = Fixture::new();
        let original = fixture.saved();
        let mut store = Store::new(&fixture, Some(stage));
        select_combo(fixture.app.general.keymap, 1);
        set_text(
            fixture.app.general.ai_api_key,
            "fake-credential-for-injected-store",
        );
        let error = fixture.app.save_global_settings_to(&mut store).unwrap_err();
        assert_eq!(store.calls, stages[..=index]);
        let completed = if index == 0 {
            "なし".to_owned()
        } else {
            labels[..index].join("、")
        };
        let remaining = if index == 3 {
            "なし".to_owned()
        } else {
            labels[index + 1..].join("、")
        };
        assert!(
            error.contains(&format!("保存済み: {completed}\n")),
            "{error}"
        );
        assert!(
            error.contains(&format!("保存を確認できない項目: {}", labels[index])),
            "{error}"
        );
        assert!(error.contains(&format!("未実行: {remaining}\n")), "{error}");
        assert!(error.contains("もう一度［適用］"));
        assert!(!error.contains("fake-credential"));
        assert!(
            !window_text(fixture.app.general.ai_api_key).is_empty(),
            "retain failed edit for retry"
        );
        let committed_mode = if index == 0 {
            original.preferences.keymap_preset
        } else {
            Preset::Atok
        };
        assert_eq!(fixture.saved().preferences.keymap_preset, committed_mode);
        assert_eq!(fixture.app.configuration, fixture.saved());
        // An immediate profile save after partial Apply must preserve exactly
        // the already-published TOML, never restore an obsolete snapshot.
        fixture.app.save_profile().unwrap();
        assert_eq!(fixture.saved().preferences.keymap_preset, committed_mode);
        store.fail = None;
        store.calls.clear();
        fixture.app.save_global_settings_to(&mut store).unwrap();
        assert_eq!(store.calls, stages);
        assert_eq!(fixture.saved().preferences.keymap_preset, Preset::Atok);
        assert!(store.credential_saved);
        assert!(window_text(fixture.app.general.ai_api_key).is_empty());
    }
}

#[test]
fn blank_api_key_is_preserved_and_reset_is_published_only_by_apply() {
    use save::SaveStage::*;
    let mut fixture = Fixture::new();
    let mut store = Store::new(&fixture, None);
    fixture
        .app
        .handle_command(fixture.app.general.input_support_reset, 0)
        .unwrap();
    set_text(fixture.app.general.ai_api_key, " \t ");
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert_eq!(store.calls, [Configuration, AiTextKey, AiPreferences]);
    assert!(!store.credential_saved);
    assert_eq!(
        fixture.saved().preferences.input_support,
        InputSupport::default()
    );
    assert_eq!(fixture.app.configuration, fixture.saved());
}

#[test]
fn different_destination_never_receives_the_previous_key_on_blank_or_failed_save() {
    use save::SaveStage::ApiKey;
    let mut fixture = Fixture::new();
    let mut store = Store::new(&fixture, None);
    let first = "http://127.0.0.1:1234/v1";
    let second = "http://127.0.0.1:1235/v1";
    let endpoint = fixture.app.general.ai_endpoint;
    let input = fixture.app.general.ai_api_key;
    set_text(endpoint, first);
    set_text(input, "dummy-first");
    fixture.app.save_global_settings_to(&mut store).unwrap();
    let original = store.credential_destination.clone();
    assert_eq!(original.as_ref().unwrap().endpoint, first);
    assert_eq!(store.preferences, original);

    store.calls.clear();
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert!(!store.calls.contains(&ApiKey));
    assert_eq!(store.credential_destination, original);
    assert_eq!(store.preferences, original);

    set_text(endpoint, second);
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert!(!store.calls.contains(&ApiKey));
    assert_eq!(store.preferences.as_ref().unwrap().endpoint, second);
    assert_eq!(store.credential_destination, original);

    // A failed attempt to return to the bound destination must leave the
    // current destination active, where the stored key does not match.
    set_text(endpoint, first);
    set_text(input, "dummy-replacement");
    store.fail = Some(ApiKey);
    assert!(fixture.app.save_global_settings_to(&mut store).is_err());
    assert_eq!(store.preferences.as_ref().unwrap().endpoint, second);
    assert_eq!(store.credential_destination, original);
    assert_eq!(window_text(input), "dummy-replacement");

    store.fail = None;
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert_eq!(store.preferences, store.credential_destination);
}

#[test]
fn endpoint_and_auth_edits_discard_the_key_draft_and_no_auth_skips_key_save() {
    let mut fixture = Fixture::new();
    let input = fixture.app.general.ai_api_key;
    set_text(input, "dummy-draft");
    fixture
        .app
        .handle_command(fixture.app.general.ai_endpoint, EN_CHANGE as u16)
        .unwrap();
    assert!(window_text(input).is_empty());
    let auth = fixture.app.general.ai_auth;
    set_text(input, "dummy-draft");
    select_combo(auth, enum_index(&AiAuth::ALL, AiAuth::None));
    fixture
        .app
        .handle_command(auth, CBN_SELCHANGE as u16)
        .unwrap();
    assert!(window_text(input).is_empty());
    set_text(input, "stale-hidden-draft");
    let mut store = Store::new(&fixture, None);
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert!(!store.calls.contains(&save::SaveStage::ApiKey));
}

#[test]
fn pad_shortcut_has_its_own_page_and_still_publishes_only_on_apply() {
    let mut fixture = Fixture::new();
    let original = fixture.saved().preferences.pad_shortcut;
    let double_ctrl = pad_shortcut_index(PadShortcut::DoubleCtrl);
    let thirty_minutes = pad_idle_lock_timeout_index(PadIdleLockTimeout::ThirtyMinutes);

    fixture.app.show_topic_controls(INPUT_TOPIC_PAD);
    assert!(has_visible_style(fixture.app.general.pad_panel));
    assert!(!has_visible_style(fixture.app.general.basic_panel));
    select_combo(fixture.app.general.pad_shortcut, double_ctrl);
    select_combo(fixture.app.general.pad_idle_lock_timeout, thirty_minutes);
    assert_eq!(fixture.saved().preferences.pad_shortcut, original);
    assert_eq!(
        fixture.saved().preferences.pad_idle_lock_timeout,
        PadIdleLockTimeout::FiveMinutes
    );

    let mut store = Store::new(&fixture, None);
    fixture.app.save_global_settings_to(&mut store).unwrap();
    assert_eq!(
        fixture.saved().preferences.pad_shortcut,
        PadShortcut::DoubleCtrl
    );
    assert_eq!(
        fixture.app.configuration.preferences.pad_shortcut,
        PadShortcut::DoubleCtrl
    );
    assert_eq!(
        fixture.saved().preferences.pad_idle_lock_timeout,
        PadIdleLockTimeout::ThirtyMinutes
    );
    assert_eq!(
        fixture.app.configuration.preferences.pad_idle_lock_timeout,
        PadIdleLockTimeout::ThirtyMinutes
    );
}

#[test]
fn invalid_pad_idle_lock_choice_does_not_publish_configuration() {
    let mut fixture = Fixture::new();
    let original = fixture.saved();
    // CB_SETCURSEL with -1 clears the selection, as can happen when a native
    // control loses its value. Validation must fail before any save stage.
    // SAFETY: the fixture owns this live native combo HWND, and CB_SETCURSEL
    // does not retain the supplied integer selection index.
    unsafe {
        SendMessageW(
            fixture.app.general.pad_idle_lock_timeout,
            CB_SETCURSEL,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(0)),
        );
    }
    let mut store = Store::new(&fixture, None);
    assert!(fixture.app.save_global_settings_to(&mut store).is_err());
    assert!(store.calls.is_empty());
    assert_eq!(fixture.saved(), original);
    assert_eq!(fixture.app.configuration, original);
}
