//! Registration for the Sakura Input text service.
//!
//! This crate is the single place that knows what Sakura Input looks like to the
//! operating system: its GUIDs, its registry footprint, and the TSF categories it
//! claims. Both `sakura_regtool.exe` and the DLL's own `DllRegisterServer` route
//! through here, so a machine registered by either route ends up identical.
//!
//! The TSF DLL links this crate for its GUID and description constants, which
//! are plain data. The registration functions run only from `DllRegisterServer`,
//! `DllUnregisterServer`, `sakura_regtool.exe`, or `sakura_logon.exe`, never on
//! the input path; for them correctness and reversibility matter, speed does not.
//! User preferences and the API-key store live in `sakura-user-prefs`; the logon
//! and cleanup tasks, payload cleanup, and WER policy live in
//! `sakura-install-maintenance`.

#![cfg(windows)]

pub mod com_server;
pub mod guids;
pub mod module;
pub mod profile;
pub mod registry;
pub mod user_profile;
pub mod wide;

use std::path::Path;

use windows_core::{Error, Result};

pub use guids::{
    format_guid, CATEGORIES, CLSID_SAKURA_TSF, GUID_DISPLAY_ATTRIBUTE_CONVERTED,
    GUID_DISPLAY_ATTRIBUTE_FOCUSED, GUID_DISPLAY_ATTRIBUTE_RAW, GUID_PRESERVEDKEY_IME_OFF,
    GUID_PRESERVEDKEY_IME_ON, GUID_PRESERVEDKEY_IME_TOGGLE, GUID_PROFILE_JA_JP, LANGID_JA_JP,
    TEXT_SERVICE_DESCRIPTION,
};
pub use module::module_file_name;
pub use profile::ComApartment;
pub use registry::RegistryView;

/// Registers the text service end to end.
///
/// `native_dll` is the DLL matching this process's bitness; `wow64_dll` is the
/// x86 build, needed so that 32-bit host applications can load the text service
/// on a 64-bit machine. The installer supplies both. A single DLL's
/// self-registration only operates on its own registry view.
///
/// Steps run in dependency order — the class must exist before TSF is told about
/// a profile that resolves to it.
///
/// Requires an initialized apartment ([`ComApartment`]) and administrator rights.
pub fn register_all(
    native_dll: &Path,
    wow64_dll: Option<&Path>,
    enabled_by_default: bool,
) -> Result<()> {
    let publish = || {
        profile::register_categories()?;
        profile::register_profile(native_dll, enabled_by_default)
    };
    let Some(wow64) = wow64_dll else {
        com_server::register(native_dll, RegistryView::Native)?;
        return publish();
    };
    // Read both old paths before changing either. The native pointer also
    // selects the active engine for the bootstrap and cleanup tasks.
    let old_x86 = com_server::registered_dll(RegistryView::Bits32)?;
    let old_native = com_server::registered_dll(RegistryView::Native)?;
    register_pair(
        [
            (RegistryView::Bits32, wow64, old_x86.as_deref()),
            (RegistryView::Native, native_dll, old_native.as_deref()),
        ],
        |view, dll| match dll {
            Some(path) => com_server::register(path, view),
            None => com_server::unregister(view),
        },
        publish,
    )
}

// An installer failure can remove the new files. Restore both pointers,
// including the view whose multi-value write may have failed partway.
fn register_pair(
    changes: [(RegistryView, &Path, Option<&Path>); 2],
    mut set_server: impl FnMut(RegistryView, Option<&Path>) -> Result<()>,
    publish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut attempted = 0;
    let activation = changes
        .iter()
        .try_for_each(|&(view, path, _)| {
            attempted += 1;
            set_server(view, Some(path))
        })
        .and_then(|()| publish());
    if let Err(error) = activation {
        let mut rollback = None;
        for &(view, _, previous) in changes.iter().take(attempted).rev() {
            if let Err(restore) = set_server(view, previous) {
                rollback.get_or_insert((view, restore));
            }
        }
        if let Some((view, restore)) = rollback {
            return Err(Error::new(
                error.code(),
                format!("registration failed ({error}); failed to restore {view:?} ({restore})"),
            ));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod registration_tests;

/// Removes the text service end to end.
///
/// Ordering is the reverse of registration and is a safety property, not a
/// symmetry preference (DESIGN 12.1): the language profile goes first so no host
/// can activate a text service whose class is about to disappear, and the CLSID
/// entries go last.
///
/// Every step runs even if an earlier one fails, and the first error is returned
/// afterwards. Stopping at the first failure is what leaves a machine with a
/// half-removed IME that neither loads nor uninstalls.
pub fn unregister_all() -> Result<()> {
    let mut first_error: Option<Error> = None;
    let mut record = |result: Result<()>| {
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    };

    record(profile::unregister_profile());
    record(profile::unregister_categories());
    record(com_server::unregister(RegistryView::Bits32));
    record(com_server::unregister(RegistryView::Native));

    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}
