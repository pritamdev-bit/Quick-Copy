use crate::jobs::PreSkip;
use quickcopy::Selection;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub struct Classified {
    pub supported: Vec<PathBuf>,
    pub skipped: Vec<PreSkip>,
}

impl Classified {
    pub fn skipped_details(&self) -> Vec<String> {
        self.skipped
            .iter()
            .map(|skip| format!("{}: {}", skip.path, skip.reason))
            .collect()
    }
}

/// Fast, read-only check used before taking over a paste. The engine repeats
/// the full validation inside the worker before any directory or file is made.
pub fn validate_destination(destination: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(destination).map_err(|err| {
        let reason = if err.kind() == std::io::ErrorKind::NotFound {
            "folder not found".to_string()
        } else {
            err.to_string()
        };
        format!(
            "Cannot use destination '{}': {reason}",
            destination.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!(
            "Cannot use destination '{}': not a folder",
            destination.display()
        ));
    }
    Selection::new(destination.to_path_buf(), true)
        .map(|_| ())
        .map_err(|err| format!("Cannot use destination '{}': {err}", destination.display()))
}

fn classify_item(item: &Path) -> Result<String, String> {
    let metadata = match fs::symlink_metadata(item) {
        Ok(metadata) => metadata,
        Err(err) => {
            let reason = match err.kind() {
                std::io::ErrorKind::NotFound => "item not found".to_string(),
                std::io::ErrorKind::PermissionDenied => "access denied".to_string(),
                _ => err.to_string(),
            };
            return Err(reason);
        }
    };
    let name = item
        .file_name()
        .ok_or_else(|| "drive roots cannot be pasted".to_string())?
        .to_string_lossy()
        .into_owned();
    Selection::new(item.to_path_buf(), metadata.is_dir()).map_err(|err| err.to_string())?;
    Ok(name)
}

/// Split top-level items into supported files/folders and skipped entries.
/// A later item with the same Windows name is skipped so preflight cannot
/// produce two files with one target name.
pub fn classify(items: &[PathBuf]) -> Classified {
    let mut names = HashSet::new();
    let mut supported = Vec::new();
    let mut skipped = Vec::new();
    for item in items {
        let display = item.display().to_string();
        match classify_item(item) {
            Ok(name) => {
                if names.insert(name.to_uppercase()) {
                    supported.push(item.clone());
                } else {
                    skipped.push(PreSkip::new(
                        display,
                        "another selected item has the same name",
                    ));
                }
            }
            Err(reason) => skipped.push(PreSkip::new(display, reason)),
        }
    }
    Classified { supported, skipped }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn classification_splits_trusted_and_unsupported_items() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first.txt");
        let second = temp.path().join("second");
        fs::write(&first, b"one").unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(second.join("inside.txt"), b"two").unwrap();
        let missing = temp.path().join("missing.txt");

        let classified = classify(&[first.clone(), second.clone()]);
        assert_eq!(classified.supported, vec![first.clone(), second.clone()]);
        assert!(classified.skipped.is_empty());

        let mixed = classify(&[first.clone(), missing.clone()]);
        assert_eq!(mixed.supported, vec![first]);
        assert_eq!(mixed.skipped.len(), 1);
        assert_eq!(mixed.skipped[0].path, missing.display().to_string());
        assert!(mixed.skipped[0].reason.contains("not found"));
    }

    #[test]
    fn duplicate_top_level_names_are_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        let one = left.join("same.txt");
        let two = right.join("SAME.TXT");
        fs::write(&one, b"one").unwrap();
        fs::write(&two, b"two").unwrap();
        let classified = classify(&[one.clone(), two.clone()]);
        assert_eq!(classified.supported, vec![one]);
        assert_eq!(classified.skipped.len(), 1);
        assert_eq!(classified.skipped[0].path, two.display().to_string());
        assert!(classified.skipped[0].reason.contains("same name"));
    }

    #[test]
    fn destination_must_be_an_existing_trusted_folder() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file.txt");
        fs::write(&file, b"x").unwrap();
        assert!(validate_destination(temp.path()).is_ok());
        assert!(
            validate_destination(&file)
                .unwrap_err()
                .contains("not a folder")
        );
        assert!(
            validate_destination(&temp.path().join("missing"))
                .unwrap_err()
                .contains("not found")
        );
    }
}
