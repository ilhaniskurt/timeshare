use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use timeshare_domain::fingerprint::Fingerprint;

/// Which files feed a service's fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSpec {
    pub service_dir_inputs: Vec<String>,
    pub respect_gitignore: bool,
    pub groups: BTreeMap<String, Vec<String>>,
}

/// Hashes a checkout's input files.
pub trait Fingerprinter: Send + Sync {
    fn fingerprint(
        &self,
        checkout: &Path,
        spec: &InputSpec,
    ) -> Result<Fingerprint, FingerprintError>;
}

/// The input files could not be hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FingerprintError {
    Io(String),
}

impl fmt::Display for FingerprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for FingerprintError {}
