//! Input globs and the hash both fingerprinters share.

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use timeshare_app::ports::fingerprint::{FingerprintError, InputSpec};
use timeshare_domain::fingerprint::{Fingerprint, OTHER_GROUP};
use timeshare_domain::ids::hex;

/// Positive globs include a path, `!` globs exclude it.
struct Patterns {
    include: GlobSet,
    exclude: GlobSet,
}

impl Patterns {
    fn new(globs: &[String]) -> Result<Self, FingerprintError> {
        let (mut include, mut exclude) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        for glob in globs {
            match glob.strip_prefix('!') {
                Some(negated) => exclude.add(compile(negated)?),
                None => include.add(compile(glob)?),
            };
        }
        let build = |set: GlobSetBuilder| {
            set.build()
                .map_err(|e| FingerprintError::Io(format!("bad input glob: {e}")))
        };
        Ok(Self {
            include: build(include)?,
            exclude: build(exclude)?,
        })
    }

    fn matches(&self, path: &str) -> bool {
        self.include.is_match(path) && !self.exclude.is_match(path)
    }
}

fn compile(glob: &str) -> Result<Glob, FingerprintError> {
    GlobBuilder::new(glob)
        .literal_separator(true)
        .build()
        .map_err(|e| FingerprintError::Io(format!("bad input glob `{glob}`: {e}")))
}

/// Decides which checkout-relative paths are inputs, and builds the fingerprint of them.
pub(crate) struct Inputs {
    inputs: Patterns,
    groups: Vec<(String, Patterns)>,
}

impl Inputs {
    pub(crate) fn new(spec: &InputSpec) -> Result<Self, FingerprintError> {
        let groups = spec
            .groups
            .iter()
            .map(|(name, globs)| Ok((name.clone(), Patterns::new(globs)?)))
            .collect::<Result<_, FingerprintError>>()?;
        Ok(Self {
            inputs: Patterns::new(&spec.service_dir_inputs)?,
            groups,
        })
    }

    /// `path` is relative to the checkout and `/`-separated.
    pub(crate) fn is_input(&self, path: &str) -> bool {
        self.inputs.matches(path)
    }

    /// `files` maps each input path to its content id.
    pub(crate) fn fingerprint(&self, files: &BTreeMap<String, String>) -> Fingerprint {
        let mut groups = BTreeMap::new();
        for (name, patterns) in &self.groups {
            let own = files.iter().filter(|(path, _)| patterns.matches(path));
            groups.insert(name.clone(), digest(own));
        }
        let ungrouped = files
            .iter()
            .filter(|(path, _)| !self.groups.iter().any(|(_, g)| g.matches(path)));
        groups.insert(OTHER_GROUP.to_owned(), digest(ungrouped));
        Fingerprint {
            full: digest(files.iter()),
            groups,
        }
    }
}

/// sha256 over the lines `"<path>\0<id>\n"`, in path order.
fn digest<'a>(files: impl Iterator<Item = (&'a String, &'a String)>) -> String {
    let mut hash = Sha256::new();
    for (path, id) in files {
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update(id.as_bytes());
        hash.update(b"\n");
    }
    hex(&hash.finalize())
}

/// The id git gives a symlink's blob: sha1 over `blob <len>\0<link text>`. The link is never
/// followed.
pub(crate) fn symlink_blob_id(link: &Path) -> Result<String, FingerprintError> {
    let target = std::fs::read_link(link)
        .map_err(|e| FingerprintError::Io(format!("{}: {e}", link.display())))?
        .into_os_string()
        .into_encoded_bytes();
    let mut hash = Sha1::new();
    hash.update(format!("blob {}\0", target.len()).as_bytes());
    hash.update(&target);
    Ok(hex(&hash.finalize()))
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    const PATHS: [&str; 6] = [
        "src/a.rs",
        "src/b/c.rs",
        "Cargo.toml",
        "README.md",
        "docs/x.md",
        "pkg/y.toml",
    ];
    const GROUPS: [&str; 2] = ["src", "cfg"];

    fn inputs() -> Result<Inputs, TestCaseError> {
        Inputs::new(&InputSpec {
            service_dir_inputs: vec!["**".into()],
            respect_gitignore: false,
            groups: BTreeMap::from([
                ("src".to_owned(), vec!["src/**".to_owned()]),
                ("cfg".to_owned(), vec!["*.toml".to_owned()]),
            ]),
        })
        .map_err(|e| TestCaseError::fail(e.to_string()))
    }

    /// The group a path belongs to, by the globs above; `None` means "other".
    fn group_of(path: &str) -> Option<&'static str> {
        if path.starts_with("src/") {
            Some("src")
        } else if path == "Cargo.toml" {
            Some("cfg")
        } else {
            None
        }
    }

    fn files() -> impl Strategy<Value = BTreeMap<String, String>> {
        prop::collection::btree_map(
            prop::sample::select(PATHS.to_vec()).prop_map(String::from),
            "[0-9a-f]{4}",
            0..6,
        )
    }

    proptest! {
        #[test]
        fn the_same_files_give_the_same_fingerprint(files in files()) {
            prop_assert_eq!(inputs()?.fingerprint(&files), inputs()?.fingerprint(&files));
        }

        #[test]
        fn a_change_moves_the_total_and_only_the_group_of_that_file(
            files in files(),
            path in prop::sample::select(PATHS.to_vec()),
        ) {
            let before = inputs()?.fingerprint(&files);
            let mut changed = files;
            changed.insert(path.to_owned(), "zzzz".to_owned());
            let after = inputs()?.fingerprint(&changed);

            prop_assert_ne!(&after.full, &before.full);
            for group in GROUPS {
                prop_assert_eq!(
                    after.groups[group] != before.groups[group],
                    group_of(path) == Some(group),
                    "group {}", group
                );
            }
            prop_assert_eq!(
                after.groups["other"] != before.groups["other"],
                group_of(path).is_none()
            );
        }

        #[test]
        fn a_file_that_is_removed_changes_the_total(files in files()) {
            prop_assume!(!files.is_empty());
            let mut fewer = files.clone();
            let first = fewer
                .keys()
                .next()
                .ok_or_else(|| TestCaseError::fail("no file to remove"))?
                .clone();
            fewer.remove(&first);
            prop_assert_ne!(inputs()?.fingerprint(&files).full, inputs()?.fingerprint(&fewer).full);
        }

        #[test]
        fn a_path_and_an_id_cannot_trade_places(path in "[a-z]{1,6}", id in "[a-z]{1,6}") {
            let ab = BTreeMap::from([(format!("{path}x"), id.clone())]);
            let ba = BTreeMap::from([(path, format!("x{id}"))]);
            prop_assert_ne!(inputs()?.fingerprint(&ab).full, inputs()?.fingerprint(&ba).full);
        }
    }
}
