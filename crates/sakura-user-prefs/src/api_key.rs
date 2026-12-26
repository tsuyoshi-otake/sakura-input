//! The key and its authorized destination are one Credential Manager record.
//! Registry writes can fail between fields; only a matching tuple may use it.

use crate::{AiAuth, AiProvider, AiTextPreferences};
use core::ptr::NonNull;
use sakura_reg::wide::to_wide_nul;
use windows::Win32::Foundation::{ERROR_INVALID_DATA, ERROR_NOT_FOUND};
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CREDENTIAL_ATTRIBUTEW,
    CRED_MAX_VALUE_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};
use windows_core::{Result, HRESULT, PCWSTR, PWSTR};

const BOUND_TARGET: &str = "SakuraInput/AI/APIKey/v2";
const LEGACY_TARGET: &str = "SakuraInput/AI/APIKey";
const MAX_ENDPOINT_BYTES: usize = 2_048;
pub(super) const MAX_API_KEY_BYTES: usize = 2_048;
const ATTRIBUTE_BYTES: usize = CRED_MAX_VALUE_SIZE as usize;

fn invalid_data() -> windows_core::Error {
    windows_core::Error::from_hresult(HRESULT::from_win32(ERROR_INVALID_DATA.0))
}

/// Keep the case-sensitive path, authority and explicit port intact. Only
/// remove the whitespace and slashes the worker strips before parsing.
fn binding(provider: AiProvider, endpoint: &str, auth: AiAuth) -> Option<Vec<u8>> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    if !provider.uses_api_key(auth)
        || endpoint.is_empty()
        || endpoint.len() > MAX_ENDPOINT_BYTES
        || endpoint.chars().any(char::is_control)
    {
        return None;
    }
    let mut result = Vec::with_capacity(2 + endpoint.len());
    result.extend([provider as u8, auth as u8]);
    result.extend_from_slice(endpoint.as_bytes());
    Some(result)
}

fn attribute_name(index: usize) -> Vec<u16> {
    to_wide_nul(&format!("SakuraInputBinding{index}"))
}

/// The order of attributes need not match the order in which they were written.
fn binding_matches(
    binding: &[u8],
    attribute_count: usize,
    mut has_attribute: impl FnMut(&[u16], &[u8]) -> bool,
) -> bool {
    let chunks = binding.chunks(ATTRIBUTE_BYTES);
    chunks.len() == attribute_count
        && chunks
            .enumerate()
            .all(|(index, bytes)| has_attribute(&attribute_name(index), bytes))
}

struct Credential(NonNull<CREDENTIALW>);

impl Credential {
    fn read(target: &str) -> Result<Option<Self>> {
        let target = to_wide_nul(target);
        let mut raw = core::ptr::null_mut::<CREDENTIALW>();
        // SAFETY: target is NUL-terminated and raw is a valid out pointer.
        match unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut raw) } {
            Ok(()) => NonNull::new(raw)
                .map(Self)
                .map(Some)
                .ok_or_else(invalid_data),
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn fields(&self) -> &CREDENTIALW {
        // SAFETY: the allocation from CredReadW lives until this owner drops.
        unsafe { self.0.as_ref() }
    }

    fn matches(&self, binding: &[u8]) -> bool {
        let credential = self.fields();
        let count = credential.AttributeCount as usize;
        binding_matches(binding, count, |keyword, value| {
            if credential.Attributes.is_null() {
                return false;
            }
            // SAFETY: CredReadW returned this array; count has matched the
            // bounded expected number of attributes before this closure runs.
            let attributes = unsafe { core::slice::from_raw_parts(credential.Attributes, count) };
            attributes.iter().any(|attribute| {
                if attribute.Keyword.is_null()
                    || attribute.Value.is_null()
                    || attribute.ValueSize as usize != value.len()
                {
                    return false;
                }
                // SAFETY: CredReadW returns each keyword as a NUL-terminated
                // string and each value as a live buffer of ValueSize bytes.
                unsafe {
                    PCWSTR(attribute.Keyword.0).as_wide() == &keyword[..keyword.len() - 1]
                        && core::slice::from_raw_parts(attribute.Value, value.len()) == value
                }
            })
        })
    }

    fn api_key(&self) -> Result<&str> {
        let credential = self.fields();
        let size = credential.CredentialBlobSize as usize;
        if size == 0 || size > MAX_API_KEY_BYTES || credential.CredentialBlob.is_null() {
            return Err(invalid_data());
        }
        // SAFETY: the Credential Manager allocation owns this valid blob.
        let bytes = unsafe { core::slice::from_raw_parts(credential.CredentialBlob, size) };
        let key = core::str::from_utf8(bytes).map_err(|_| invalid_data())?;
        validate_api_key(key)?;
        Ok(key)
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        // SAFETY: this owner releases the allocation from CredReadW once.
        unsafe { CredFree(self.0.as_ptr().cast()) };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeyStatus {
    Missing,
    Matches,
    DifferentDestination,
    Legacy,
    Invalid,
}

/// Inspect the binding without copying a key into settings UI state.
pub fn api_key_status(provider: AiProvider, endpoint: &str, auth: AiAuth) -> Result<ApiKeyStatus> {
    if let Some(record) = Credential::read(BOUND_TARGET)? {
        let matches = binding(provider, endpoint, auth).is_some_and(|value| record.matches(&value));
        return Ok(if !matches {
            ApiKeyStatus::DifferentDestination
        } else if record.api_key().is_err() {
            ApiKeyStatus::Invalid
        } else {
            ApiKeyStatus::Matches
        });
    }
    Ok(if Credential::read(LEGACY_TARGET)?.is_some() {
        ApiKeyStatus::Legacy
    } else {
        ApiKeyStatus::Missing
    })
}

/// Read a key only for the exact selected destination. Never fall back to the
/// legacy unbound slot, even when it is the only record for this user.
pub fn read_api_key(preferences: &AiTextPreferences) -> Result<Option<String>> {
    let Some(binding) = binding(
        preferences.provider,
        &preferences.endpoint,
        preferences.auth,
    ) else {
        return Ok(None);
    };
    let Some(record) = Credential::read(BOUND_TARGET)? else {
        return Ok(None);
    };
    if !record.matches(&binding) {
        return Ok(None);
    }
    record.api_key().map(|value| Some(value.to_owned()))
}

/// Validate an API key without reading or writing credentials.
pub fn validate_api_key(api_key: &str) -> Result<()> {
    let trimmed = api_key.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_API_KEY_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(invalid_data());
    }
    Ok(())
}

pub fn write_api_key(preferences: &AiTextPreferences, api_key: &str) -> Result<()> {
    validate_api_key(api_key)?;
    let mut binding = binding(
        preferences.provider,
        &preferences.endpoint,
        preferences.auth,
    )
    .ok_or_else(invalid_data)?;
    let chunks = binding.chunks_mut(ATTRIBUTE_BYTES);
    let mut keywords: Vec<_> = (0..chunks.len()).map(attribute_name).collect();
    let mut attributes: Vec<_> = chunks
        .zip(&mut keywords)
        .map(|(value, keyword)| CREDENTIAL_ATTRIBUTEW {
            Keyword: PWSTR(keyword.as_mut_ptr()),
            Flags: 0,
            ValueSize: value.len() as u32,
            Value: value.as_mut_ptr(),
        })
        .collect();
    let mut target = to_wide_nul(BOUND_TARGET);
    let mut user = to_wide_nul("Sakura Input AI");
    let mut blob = api_key.trim().as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: attributes.len() as u32,
        Attributes: attributes.as_mut_ptr(),
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: the record and each pointed-to buffer are live for the duration
    // of the synchronous write. The destination and secret are written together.
    let result = unsafe { CredWriteW(&credential, 0) };
    blob.fill(0);
    result
}

/// Clear all API keys stored by these settings, including the legacy slot.
pub fn clear_api_key() -> Result<()> {
    fn delete(target: &str) -> Result<()> {
        let target = to_wide_nul(target);
        // SAFETY: target is NUL-terminated and live for the synchronous call.
        match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(()),
            result => result,
        }
    }
    let bound = delete(BOUND_TARGET);
    let legacy = delete(LEGACY_TARGET);
    bound.and(legacy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_binding_rejects_other_provider_endpoint_and_auth() {
        let first = "http://127.0.0.1:1234/First";
        let second = "http://127.0.0.1:1235/First";
        let first_with_padding = format!(" {first}/// ");
        let first_with_other_path_case = first.replace("First", "first");
        let destination = |provider, endpoint, auth| {
            binding(provider, endpoint, auth).expect("valid destination")
        };
        let existing = destination(AiProvider::Custom, first, AiAuth::Bearer);
        let saved: Vec<_> = existing
            .chunks(ATTRIBUTE_BYTES)
            .enumerate()
            .map(|(index, chunk)| (attribute_name(index), chunk))
            .collect();
        let authorized = |request: Vec<u8>| {
            binding_matches(&request, saved.len(), |keyword, value| {
                saved.iter().any(|(k, v)| k == keyword && *v == value)
            })
        };
        assert!(authorized(destination(
            AiProvider::Custom,
            first,
            AiAuth::Bearer
        )));
        assert!(authorized(destination(
            AiProvider::Custom,
            &first_with_padding,
            AiAuth::Bearer
        )));
        assert!(!authorized(destination(
            AiProvider::Custom,
            second,
            AiAuth::Bearer
        )));
        assert!(!authorized(destination(
            AiProvider::OpenAi,
            first,
            AiAuth::Bearer
        )));
        assert!(!authorized(destination(
            AiProvider::Custom,
            first,
            AiAuth::ApiKey
        )));
        assert!(!authorized(destination(
            AiProvider::Custom,
            &first_with_other_path_case,
            AiAuth::Bearer
        )));
        assert_eq!(binding(AiProvider::Custom, first, AiAuth::None), None);
        assert_eq!(
            binding(AiProvider::ChatGptCodex, first, AiAuth::Bearer),
            None
        );
        assert!(!binding_matches(&existing, 0, |_, _| unreachable!()));
    }

    #[test]
    fn long_binding_checks_each_named_chunk() {
        let endpoint = format!("https://example.invalid/{}", "x".repeat(1_000));
        let expected =
            binding(AiProvider::Custom, &endpoint, AiAuth::ApiKey).expect("long destination");
        let mut attributes: Vec<_> = expected
            .chunks(ATTRIBUTE_BYTES)
            .enumerate()
            .map(|(index, chunk)| (attribute_name(index), chunk.to_vec()))
            .rev()
            .collect();
        let authorized = |entries: &[(Vec<u16>, Vec<u8>)]| {
            binding_matches(&expected, entries.len(), |keyword, value| {
                entries.iter().any(|(k, v)| k == keyword && v == value)
            })
        };
        assert!(authorized(&attributes));
        attributes[0].1[0] ^= 1;
        assert!(!authorized(&attributes));
    }
}
