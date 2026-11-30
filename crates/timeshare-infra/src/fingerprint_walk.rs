//! Fingerprints a directory that is not a git checkout, by walking it.

use crate::fingerprint_match::{Inputs, symlink_blob_id};
use ignore::WalkBuilder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use timeshare_app::ports::fingerprint::{FingerprintError, Fingerprinter, InputSpec};
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::hex;

/// Hashes file contents found by walking the directory.
pub struct WalkFingerprinter;

fn io(path: &Path, e: impl std::fmt::Display) -> FingerprintError {
    FingerprintError::Io(format!("{}: {e}", path.display()))
}

impl Fingerprinter for WalkFingerprinter {
    fn fingerprint(
        &self,
        checkout: &Path,
        spec: &InputSpec,
    ) -> Result<Fingerprint, FingerprintError> {
        let inputs = Inputs::new(spec)?;
        let mut walk = WalkBuilder::new(checkout);
        walk.hidden(false)
            .parents(false)
            .ignore(false)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .git_ignore(spec.respect_gitignore)
            .filter_entry(|entry| entry.file_name() != ".git");
        let mut files = BTreeMap::new();
        for entry in walk.build() {
            let entry = match entry {
                Ok(entry) => entry,
                // A directory we may not read holds nothing we could hash.
                Err(e)
                    if e.io_error()
                        .is_some_and(|e| e.kind() == ErrorKind::PermissionDenied) =>
                {
                    continue;
                }
                Err(e) => return Err(FingerprintError::Io(e.to_string())),
            };
            if entry.file_type().is_none_or(|t| t.is_dir()) {
                continue;
            }
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(checkout) else {
                continue;
            };
            // A path that is not UTF-8 cannot match a glob, so it is never an input.
            let Some(rel) = rel.to_str() else {
                continue;
            };
            if !inputs.is_input(rel) {
                continue;
            }
            files.insert(rel.to_owned(), content_id(path)?);
        }
        Ok(inputs.fingerprint(&files))
    }
}

/// sha256 of the file's content; for a symlink, the id git gives its link text, never followed.
fn content_id(path: &Path) -> Result<String, FingerprintError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io(path, e))?;
    if meta.is_symlink() {
        return symlink_blob_id(path);
    }
    let bytes = fs::read(path).map_err(|e| io(path, e))?;
    Ok(hex(&Sha256::digest(bytes)))
}
