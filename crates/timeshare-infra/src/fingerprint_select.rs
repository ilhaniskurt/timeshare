//! Chooses the fingerprinter for a checkout.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use timeshare_app::ports::fingerprint::{FingerprintError, Fingerprinter, InputSpec};
use timeshare_app::ports::git::{GitError, GitInfo};
use timeshare_domain::fingerprint::Fingerprint;

/// Uses the git fingerprinter inside a repository and the walk fallback elsewhere.
///
/// Whether a checkout is a repository is asked once per canonical path and remembered for
/// the life of the process.
pub struct SelectingFingerprinter {
    git: Arc<dyn GitInfo>,
    in_repo: Arc<dyn Fingerprinter>,
    not_in_repo: Arc<dyn Fingerprinter>,
    is_repo: Mutex<HashMap<PathBuf, bool>>,
}

impl SelectingFingerprinter {
    pub fn new(
        git: Arc<dyn GitInfo>,
        in_repo: Arc<dyn Fingerprinter>,
        not_in_repo: Arc<dyn Fingerprinter>,
    ) -> Self {
        Self {
            git,
            in_repo,
            not_in_repo,
            is_repo: Mutex::new(HashMap::new()),
        }
    }

    fn is_repo(&self, checkout: &Path) -> Result<bool, FingerprintError> {
        let key = std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.to_path_buf());
        let known = self.is_repo.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&answer) = known.get(&key) {
            return Ok(answer);
        }
        drop(known);
        let answer = match self.git.checkout(checkout) {
            Ok(info) => info.common_dir.is_some(),
            Err(GitError::NotARepo) => false,
            Err(e) => return Err(FingerprintError::Io(e.to_string())),
        };
        self.is_repo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, answer);
        Ok(answer)
    }
}

impl Fingerprinter for SelectingFingerprinter {
    fn fingerprint(
        &self,
        checkout: &Path,
        spec: &InputSpec,
    ) -> Result<Fingerprint, FingerprintError> {
        let chosen = if self.is_repo(checkout)? {
            &self.in_repo
        } else {
            &self.not_in_repo
        };
        chosen.fingerprint(checkout, spec)
    }
}
