#![cfg_attr(not(test), deny(unsafe_code))]

#[allow(unsafe_code)]
pub mod crypto;
pub mod input_history;
pub mod learning;
mod update_lock;

pub use update_lock::try_lock_file_for_update;

/// The user dictionary, relative to `%LOCALAPPDATA%\SakuraInput`. Settings
/// writes this file and the engine watches it, so both take the path from here
/// (#530). The guide and DESIGN.md section 6.4 document the same path.
pub const USER_DICTIONARY_RELATIVE_PATH: &str = r"userdict\user.tsv";
