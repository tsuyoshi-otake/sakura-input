//! Transactional user-dictionary CRUD, import, and export.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::storage::lock_file_for_update;
use sakura_core::{UserDictionary, UserDictionaryEntry, UserDictionaryError};

use crate::formats::{
    decode_file_text, detect_format, encode_file_text, parse_dictionary, serialize_dictionary,
    DictionaryFormat, DictionaryFormatError,
};
use crate::storage::atomic_write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    Merge,
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportReport {
    pub imported: usize,
    pub total: usize,
    pub format: DictionaryFormat,
}

#[derive(Debug)]
pub enum DictionaryError {
    Io(io::Error),
    Format(DictionaryFormatError),
    Invalid(UserDictionaryError),
}

impl fmt::Display for DictionaryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "dictionary file: {error}"),
            Self::Format(error) => write!(formatter, "dictionary format: {error}"),
            Self::Invalid(error) => write!(formatter, "dictionary entry: {error}"),
        }
    }
}

impl std::error::Error for DictionaryError {}

impl From<io::Error> for DictionaryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<DictionaryFormatError> for DictionaryError {
    fn from(error: DictionaryFormatError) -> Self {
        Self::Format(error)
    }
}

impl From<UserDictionaryError> for DictionaryError {
    fn from(error: UserDictionaryError) -> Self {
        Self::Invalid(error)
    }
}

pub fn load(path: &Path) -> Result<UserDictionary, DictionaryError> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(UserDictionary::from_entries(Vec::new())?)
        }
        Err(error) => return Err(error.into()),
    };
    Ok(UserDictionary::parse_tsv(&source)?)
}

fn edit_entries(
    path: &Path,
    edit: impl FnOnce(&mut Vec<UserDictionaryEntry>) -> Result<(), DictionaryError>,
) -> Result<UserDictionary, DictionaryError> {
    let _update = lock_file_for_update(path)?;
    let mut entries = load(path)?.entries().to_vec();
    edit(&mut entries)?;
    let updated = UserDictionary::from_entries(entries)?;
    atomic_write(path, updated.to_tsv().as_bytes())?;
    Ok(updated)
}

pub fn add(path: &Path, entry: UserDictionaryEntry) -> Result<UserDictionary, DictionaryError> {
    edit_entries(path, |entries| {
        entries.push(entry);
        Ok(())
    })
}

pub fn update(
    path: &Path,
    original_reading: &str,
    original_surface: &str,
    replacement: UserDictionaryEntry,
) -> Result<UserDictionary, DictionaryError> {
    change_entry(
        path,
        original_reading,
        original_surface,
        None,
        Some(replacement),
    )
}

/// Applies the edit only if the selected row still has the values the UI saw.
pub fn update_selected(
    path: &Path,
    original: &UserDictionaryEntry,
    replacement: UserDictionaryEntry,
) -> Result<UserDictionary, DictionaryError> {
    change_entry(
        path,
        &original.reading,
        &original.surface,
        Some(original),
        Some(replacement),
    )
}

pub fn delete(
    path: &Path,
    reading: &str,
    surface: &str,
) -> Result<UserDictionary, DictionaryError> {
    change_entry(path, reading, surface, None, None)
}

/// Deletes only the row the UI selected, including its POS and comment.
pub fn delete_selected(
    path: &Path,
    original: &UserDictionaryEntry,
) -> Result<UserDictionary, DictionaryError> {
    change_entry(
        path,
        &original.reading,
        &original.surface,
        Some(original),
        None,
    )
}

fn change_entry(
    path: &Path,
    reading: &str,
    surface: &str,
    expected: Option<&UserDictionaryEntry>,
    replacement: Option<UserDictionaryEntry>,
) -> Result<UserDictionary, DictionaryError> {
    edit_entries(path, |entries| {
        let index = entries
            .iter()
            .position(|entry| entry.reading == reading && entry.surface == surface)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("dictionary entry {reading:?}/{surface:?} does not exist"),
                )
            })?;
        if expected.is_some_and(|original| original != &entries[index]) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the selected dictionary entry changed; reload the dictionary before editing it",
            )
            .into());
        }
        if let Some(replacement) = replacement {
            entries[index] = replacement;
        } else {
            entries.remove(index);
        }
        Ok(())
    })
}

/// Imports the entire source before touching the destination. In merge mode,
/// an imported reading/surface pair replaces the old pair's POS and comment.
/// Replace is an explicit full replacement, including any entries added by an
/// earlier writer. It can repair a destination that no longer parses.
pub fn import(
    destination: &Path,
    bytes: &[u8],
    requested_format: Option<DictionaryFormat>,
    mode: ImportMode,
) -> Result<ImportReport, DictionaryError> {
    let source = decode_file_text(bytes)?;
    let format = requested_format.map_or_else(|| detect_format(&source), Ok)?;
    let imported = parse_dictionary(&source, format)?;
    let imported_count = imported.len();

    let total = match mode {
        ImportMode::Replace => {
            let _update = lock_file_for_update(destination)?;
            atomic_write(destination, imported.to_tsv().as_bytes())?;
            imported_count
        }
        ImportMode::Merge => edit_entries(destination, |entries| {
            let mut merged = BTreeMap::<(String, String), UserDictionaryEntry>::new();
            for entry in entries.drain(..).chain(imported.entries().iter().cloned()) {
                merged.insert((entry.reading.clone(), entry.surface.clone()), entry);
            }
            entries.extend(merged.into_values());
            Ok(())
        })?
        .len(),
    };
    Ok(ImportReport {
        imported: imported_count,
        total,
        format,
    })
}

pub fn export(
    source: &Path,
    destination: &Path,
    format: DictionaryFormat,
) -> Result<usize, DictionaryError> {
    let source_path = resolve_export_path(source)?;
    let destination_path = resolve_export_path(destination)?;
    if source_path
        .as_os_str()
        .eq_ignore_ascii_case(destination_path.as_os_str())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose an export destination other than the active user dictionary",
        )
        .into());
    }
    let dictionary = load(source)?;
    let text = serialize_dictionary(&dictionary, format);
    let bytes = encode_file_text(&text, format);
    atomic_write(destination, &bytes)?;
    Ok(dictionary.len())
}

fn resolve_export_path(path: &Path) -> io::Result<std::path::PathBuf> {
    let absolute = std::path::absolute(path)?;
    match fs::canonicalize(&absolute) {
        Ok(resolved) => Ok(resolved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some((parent, name)) = absolute.parent().zip(absolute.file_name()) {
                match fs::canonicalize(parent) {
                    Ok(resolved) => return Ok(resolved.join(name)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(absolute)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sakura_core::UserPartOfSpeech;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn temporary_directory(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "sakura-settings-userdict-{}-{name}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn entry(reading: &str, surface: &str, comment: &str) -> UserDictionaryEntry {
        UserDictionaryEntry {
            reading: reading.to_owned(),
            surface: surface.to_owned(),
            part_of_speech: UserPartOfSpeech::Noun,
            comment: comment.to_owned(),
        }
    }

    #[test]
    fn crud_is_validated_and_published_as_complete_documents() {
        let directory = temporary_directory("crud");
        let path = directory.join("user.tsv");
        add(&path, entry("さくら", "桜", "first")).expect("add");
        update(&path, "さくら", "桜", entry("さくら", "櫻", "updated")).expect("update");
        assert_eq!(load(&path).expect("load").entries()[0].surface, "櫻");
        delete(&path, "さくら", "櫻").expect("delete");
        assert!(load(&path).expect("empty").is_empty());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn invalid_import_leaves_the_original_byte_for_byte_unchanged() {
        let directory = temporary_directory("atomic-import");
        let path = directory.join("user.tsv");
        add(&path, entry("さくら", "桜", "keep")).expect("fixture");
        let before = fs::read(&path).expect("before");
        let invalid = "# mozc\nさくら\tSakura\t未知\tbad\n";
        assert!(import(
            &path,
            invalid.as_bytes(),
            Some(DictionaryFormat::Mozc),
            ImportMode::Replace,
        )
        .is_err());
        assert_eq!(fs::read(&path).expect("after"), before);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn merge_replaces_matching_metadata_and_external_export_roundtrips() {
        let directory = temporary_directory("roundtrip");
        let path = directory.join("user.tsv");
        add(&path, entry("さくら", "桜", "old")).expect("fixture");
        let source = "# mozc\nさくら\t桜\t名詞\tnew\nつき\t月\t名詞\tadded\n";
        let report = import(
            &path,
            source.as_bytes(),
            Some(DictionaryFormat::Mozc),
            ImportMode::Merge,
        )
        .expect("merge");
        assert_eq!(report.imported, 2);
        assert_eq!(report.total, 2);
        assert_eq!(load(&path).expect("merged").entries()[0].comment, "new");

        let exported = directory.join("atok.txt");
        assert_eq!(
            export(&path, &exported, DictionaryFormat::Atok).expect("export"),
            2
        );
        let decoded = decode_file_text(&fs::read(&exported).expect("bytes")).expect("decode");
        let roundtrip = parse_dictionary(&decoded, DictionaryFormat::Atok).expect("parse");
        assert_eq!(roundtrip.entries(), load(&path).expect("source").entries());
        let _ = fs::remove_dir_all(directory);
    }
}
