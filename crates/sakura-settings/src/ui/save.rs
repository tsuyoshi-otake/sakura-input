//! Save errors for the shared configuration document and Apply across stores.
//! Earlier successful writes remain committed on failure.
use super::{user_preferences, AiTextKey, AiTextPreferences, ConfigurationDocument};
use std::fmt;
use std::io;
use std::path::Path;

/// Owns the temporary edit copy, including on validation/persistence failure.
pub(super) struct ApiKeyDraft(String);

impl ApiKeyDraft {
    pub(super) fn new(value: String) -> Result<Self, String> {
        let draft = Self(value);
        if !draft.0.trim().is_empty() {
            user_preferences::validate_api_key(&draft.0).map_err(|_| {
                "APIキーに使用できない文字が含まれているか、長すぎます。".to_owned()
            })?;
        }
        Ok(draft)
    }
}

impl Drop for ApiKeyDraft {
    fn drop(&mut self) {
        // SAFETY: zero is valid UTF-8; no reference to the bytes outlives this owner.
        unsafe { self.0.as_bytes_mut() }.fill(0);
    }
}

pub(super) struct PreparedSave {
    pub(super) configuration: ConfigurationDocument,
    pub(super) ai_text_key: AiTextKey,
    pub(super) ai_preferences: AiTextPreferences,
    pub(super) api_key: ApiKeyDraft,
}

/// A failed call must stop the operation. It may have changed its own store;
/// callers must not assume rollback or proceed to the next store on error.
pub(super) trait SettingsStore {
    fn configuration(&mut self, document: &mut ConfigurationDocument) -> io::Result<()>;
    fn ai_text_key(&mut self, value: AiTextKey) -> Result<(), String>;
    fn ai_preferences(&mut self, value: &AiTextPreferences) -> Result<(), String>;
    fn api_key(&mut self, preferences: &AiTextPreferences, value: &str) -> Result<(), String>;
}

pub(super) struct NativeSettingsStore<'a> {
    pub(super) configuration_path: &'a Path,
}

impl SettingsStore for NativeSettingsStore<'_> {
    fn configuration(&mut self, document: &mut ConfigurationDocument) -> io::Result<()> {
        document.save(self.configuration_path)
    }
    fn ai_text_key(&mut self, value: AiTextKey) -> Result<(), String> {
        user_preferences::write_ai_text_key(value).map_err(|e| e.to_string())
    }
    fn ai_preferences(&mut self, value: &AiTextPreferences) -> Result<(), String> {
        user_preferences::write_ai_text_preferences(value).map_err(|e| e.to_string())
    }
    fn api_key(&mut self, preferences: &AiTextPreferences, value: &str) -> Result<(), String> {
        user_preferences::write_api_key(preferences, value).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveStage {
    Configuration,
    AiTextKey,
    ApiKey,
    AiPreferences,
}

impl SaveStage {
    fn label(self) -> &'static str {
        match self {
            Self::Configuration => "入力・変換の設定",
            Self::AiTextKey => "文章変換キー",
            Self::AiPreferences => "AI文章変換の設定",
            Self::ApiKey => "APIキー",
        }
    }
}

#[derive(Debug)]
pub(super) enum SaveFailure {
    StaleConfiguration,
    Store {
        stage: SaveStage,
        writes_api_key: bool,
        detail: String,
    },
}

/// Profiles publish only the configuration file, so partial Apply guidance
/// does not apply. A stale document requires the same recovery in both paths.
pub(super) fn profile_save_error(error: io::Error) -> String {
    if ConfigurationDocument::is_stale_save(&error) {
        SaveFailure::StaleConfiguration.to_string()
    } else {
        error.to_string()
    }
}

impl fmt::Display for SaveFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use SaveStage::{AiPreferences, AiTextKey, ApiKey, Configuration};
        let Self::Store {
            stage: failed_stage,
            writes_api_key,
            detail,
        } = self
        else {
            return f.write_str(
                "設定画面を開いた後に別の操作で設定が更新されたため、今回の変更は保存されませんでした。\n\n未保存の変更を控え、設定画面を開き直してから、変更を加え直してください。",
            );
        };
        let stages: &[SaveStage] = if *writes_api_key {
            &[Configuration, AiTextKey, ApiKey, AiPreferences]
        } else {
            &[Configuration, AiTextKey, AiPreferences]
        };
        let failed = stages
            .iter()
            .position(|stage| stage == failed_stage)
            .unwrap();
        let labels = |items: &[SaveStage]| {
            if items.is_empty() {
                "なし".to_owned()
            } else {
                items
                    .iter()
                    .map(|stage| stage.label())
                    .collect::<Vec<_>>()
                    .join("、")
            }
        };
        write!(f,
            "設定の保存を完了できませんでした。\n\n保存済み: {}\n保存を確認できない項目: {}（一部のみ保存されている場合があります）\n未実行: {}\n\n保存済みの変更はキャンセルでは元に戻りません。原因を解消後、もう一度［適用］を押してください。\n\n詳細: {}",
            labels(&stages[..failed]), failed_stage.label(), labels(&stages[failed + 1..]), detail)
    }
}

impl PreparedSave {
    pub(super) fn persist(
        mut self,
        saved: &mut ConfigurationDocument,
        store: &mut impl SettingsStore,
    ) -> Result<(), SaveFailure> {
        let writes_api_key = !self.api_key.0.trim().is_empty()
            && self
                .ai_preferences
                .provider
                .uses_api_key(self.ai_preferences.auth);
        let failure = |stage, detail| SaveFailure::Store {
            stage,
            writes_api_key,
            detail,
        };
        store
            .configuration(&mut self.configuration)
            .map_err(|error| {
                if ConfigurationDocument::is_stale_save(&error) {
                    SaveFailure::StaleConfiguration
                } else {
                    failure(SaveStage::Configuration, error.to_string())
                }
            })?;
        // This file is already committed even if a later independent store fails.
        *saved = self.configuration;
        store
            .ai_text_key(self.ai_text_key)
            .map_err(|e| failure(SaveStage::AiTextKey, e))?;
        if writes_api_key {
            // A failed replacement must not publish the new destination, even
            // if its previously bound key still exists from an earlier save.
            store
                .api_key(&self.ai_preferences, &self.api_key.0)
                .map_err(|e| failure(SaveStage::ApiKey, e))?;
        }
        store
            .ai_preferences(&self.ai_preferences)
            .map_err(|e| failure(SaveStage::AiPreferences, e))?;
        Ok(())
    }
}
