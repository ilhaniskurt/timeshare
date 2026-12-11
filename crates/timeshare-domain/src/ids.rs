use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};

macro_rules! string_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
    };
}

string_id!(
    /// Project identity: `"{name}-{hex8(sha256(git common dir))}"`.
    ProjectId
);
string_id!(
    /// Service name from the project config.
    ServiceName
);
string_id!(
    /// Variant name from the project config. It follows the rule of a service name.
    VariantName
);
string_id!(
    /// Capability name from the project config.
    CapabilityName
);
string_id!(
    /// Claude Code session id.
    SessionId
);
string_id!(
    /// Opaque id of one run of an instance.
    Generation
);
string_id!(
    /// Instance identity: `"{project}.{service}.{hex8(sha256(checkout))}.{ordinal}"`, and
    /// `".{variant}"` after it for an instance in a variant.
    InstanceId
);

/// Lowercase hex of `bytes`, two digits per byte.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    bytes
        .iter()
        .flat_map(|b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0x0f)]])
        .collect()
}

/// First 8 lowercase hex chars of sha256 over the path's bytes.
pub(crate) fn hex8(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    hex(&digest[..4])
}

impl ProjectId {
    /// Derives the id from the project name and the repo's git common dir.
    pub fn derive(name: &str, git_common_dir: &Path) -> Self {
        Self(format!("{name}-{}", hex8(git_common_dir)))
    }

    /// The project name inside a derived id (`<name>-<hex8>`).
    pub fn name(&self) -> &str {
        self.0
            .rsplit_once('-')
            .map_or(self.0.as_str(), |(name, _)| name)
    }
}

/// What makes an instance unique: project, service, checkout, ordinal and variant. No
/// variant is the default slot of the checkout.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InstanceKey {
    pub project: ProjectId,
    pub service: ServiceName,
    pub checkout: PathBuf,
    pub ordinal: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<VariantName>,
}

impl InstanceKey {
    /// `checkout` must already be canonical (absolute, no `.`/`..`, no trailing `/`);
    /// canonicalizing is the caller's job. Debug builds assert this.
    pub fn new(project: ProjectId, service: ServiceName, checkout: PathBuf, ordinal: u16) -> Self {
        debug_assert!(
            is_canonical(&checkout),
            "checkout path is not canonical: {}",
            checkout.display()
        );
        Self {
            project,
            service,
            checkout,
            ordinal,
            variant: None,
        }
    }

    /// The key of the same slot in `variant`; `None` is the default slot.
    #[must_use]
    pub fn in_variant(self, variant: Option<VariantName>) -> Self {
        Self { variant, ..self }
    }

    /// The stable, human-readable id of this key.
    pub fn id(&self) -> InstanceId {
        let mut id = format!(
            "{}.{}.{}.{}",
            self.project.0,
            self.service.0,
            hex8(&self.checkout),
            self.ordinal
        );
        if let Some(variant) = &self.variant {
            id.push('.');
            id.push_str(&variant.0);
        }
        InstanceId(id)
    }
}

/// Whether `s` can be one file name that stays in its directory: not empty, not `.`, and
/// without `/`, `..` and NUL.
pub fn is_file_name(s: &str) -> bool {
    !s.is_empty() && s != "." && !s.contains('/') && !s.contains("..") && !s.contains('\0')
}

impl VariantName {
    /// The variant name in `s`, for a text that comes from the user: letters, digits, `-`
    /// and `_`, as the config allows.
    pub fn parse(s: &str) -> Result<Self, VariantNameError> {
        let ok = !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(VariantNameError(s.to_owned()))
        }
    }
}

/// A text that is not a variant name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantNameError(pub String);

impl fmt::Display for VariantNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a valid variant name: use letters, digits, '-' and '_'",
            self.0
        )
    }
}

impl std::error::Error for VariantNameError {}

/// A text that is not an instance id, because it is not usable as a file name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdError(pub String);

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a valid instance id", self.0)
    }
}

impl std::error::Error for IdError {}

impl InstanceId {
    /// The id in `s`, for a text that comes from the user.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        if is_file_name(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError(s.to_owned()))
        }
    }
}

fn is_canonical(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    // `components()` drops interior `.` and trailing `/`, so inspect the raw segments.
    path.is_absolute()
        && bytes.split(|&b| b == b'/').all(|s| s != b"." && s != b"..")
        && (bytes == b"/" || !bytes.ends_with(b"/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;
    use proptest::prelude::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn file_names_stay_in_their_directory() {
        for good in ["webapp-1a2b3c4d.api.0f0f0f0f.0", "a.b", ".hidden", "a b"] {
            assert!(is_file_name(good), "{good:?}");
        }
        for bad in ["", ".", "..", "a..b", "../x", "a/b", "/", "a\0b"] {
            assert!(!is_file_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn instance_id_parse_accepts_only_file_names() {
        assert_eq!(
            InstanceId::parse("demo.web.1.0"),
            Ok(InstanceId("demo.web.1.0".into()))
        );
        assert_eq!(
            InstanceId::parse("../evil").map_err(|e| e.to_string()),
            Err("\"../evil\" is not a valid instance id".to_owned())
        );
        assert_eq!(InstanceId::parse(""), Err(IdError(String::new())));
    }

    proptest! {
        #[test]
        fn a_file_name_joined_to_a_directory_is_a_direct_child(name in "\\PC{0,12}|[a-z./\\x00]{0,8}") {
            let dir = Path::new("/state/instances");
            let joined = dir.join(&name);
            let direct_child = joined.parent() == Some(dir)
                && joined.file_name().and_then(|f| f.to_str()) == Some(name.as_str());
            if is_file_name(&name) {
                prop_assert!(direct_child, "{name:?} leaves {}", dir.display());
            }
            prop_assert_eq!(InstanceId::parse(&name).is_ok(), is_file_name(&name));
        }

        #[test]
        fn generated_ids_are_file_names(project in "[a-z0-9-]{1,12}", service in "[a-z0-9_-]{1,12}", ordinal: u16) {
            let key = InstanceKey::new(
                ProjectId(project),
                ServiceName(service),
                PathBuf::from("/w/webapp"),
                ordinal,
            );
            prop_assert!(is_file_name(&key.id().0));
        }
    }

    #[test]
    fn project_name_drops_the_hash_suffix() {
        let id = ProjectId::derive("my-app", Path::new("/w/.git"));
        assert_eq!(id.name(), "my-app");
        assert_eq!(ProjectId("plain".into()).name(), "plain");
    }

    fn key(checkout: &str) -> InstanceKey {
        InstanceKey {
            project: ProjectId("webapp-1a2b3c4d".into()),
            service: ServiceName("api".into()),
            checkout: checkout.into(),
            ordinal: 0,
            variant: None,
        }
    }

    fn new_key(checkout: &str, ordinal: u16) -> InstanceKey {
        InstanceKey::new(
            ProjectId("p-1".into()),
            ServiceName("web".into()),
            PathBuf::from(checkout),
            ordinal,
        )
    }

    #[test]
    fn instance_id_is_stable_and_readable() {
        let k = key("/w/webapp");
        assert_eq!(k.id(), k.id());
        assert!(k.id().0.starts_with("webapp-1a2b3c4d.api.") && k.id().0.ends_with(".0"));
    }

    #[test]
    fn key_without_variant_keeps_its_id() {
        let k = key("/w/webapp");
        assert_eq!(k.variant, None);
        assert_eq!(k.id().0.split('.').count(), 4);
        assert_eq!(k.clone().in_variant(None).id(), k.id());
    }

    #[test]
    fn key_with_variant_has_a_fifth_part() {
        let plain = key("/w/webapp");
        let name = |n: &str| Some(VariantName(n.into()));
        let testdb = plain.clone().in_variant(name("testdb"));
        assert_eq!(testdb.id().0, format!("{}.testdb", plain.id().0));
        assert_ne!(testdb.id(), plain.id());
        assert_ne!(testdb.id(), plain.clone().in_variant(name("load")).id());
        assert_ne!(testdb, plain);
    }

    #[test]
    fn a_variant_name_has_letters_digits_dash_and_underscore() {
        for good in ["testdb", "load-2", "a_b", "X"] {
            assert_eq!(
                VariantName::parse(good),
                Ok(VariantName(good.into())),
                "{good:?}"
            );
        }
        for bad in ["", "a.b", "a/b", "..", "a b", "tést", "a=b"] {
            assert_eq!(
                VariantName::parse(bad),
                Err(VariantNameError(bad.into())),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn stored_key_without_variant_loads() -> TestResult {
        let old = r#"{"project": "app-00000000", "service": "web", "checkout": "/work/app", "ordinal": 0}"#;
        let read: InstanceKey = serde_json::from_str(old)?;
        assert_eq!(read.variant, None);
        let written = serde_json::to_value(&read)?;
        assert!(written.get("variant").is_none(), "{written}");

        let with = read.in_variant(Some(VariantName("testdb".into())));
        let round: InstanceKey = serde_json::from_value(serde_json::to_value(&with)?)?;
        assert_eq!(round, with);
        Ok(())
    }

    #[test]
    fn instance_id_has_eight_hex_checkout_segment() {
        let id = key("/w/webapp").id().0;
        let parts: Vec<&str> = id.split('.').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[2].len(), 8);
        assert!(
            parts[2]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }

    #[test]
    fn hex_is_lowercase_with_two_digits_per_byte() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0x0a, 0x10, 0xab, 0xff]), "000a10abff");
        for b in 0..=u8::MAX {
            assert_eq!(hex(&[b]), format!("{b:02x}"));
        }
    }

    #[test]
    fn hex8_matches_known_sha256_prefix() {
        // sha256("abc") = ba7816bf8f01cfea...
        assert_eq!(hex8(Path::new("abc")), "ba7816bf");
    }

    #[test]
    fn instance_key_uses_canonical_checkout() {
        let a = new_key("/w/my project", 1);
        let b = new_key("/w/my project", 1);
        assert_eq!(a.id(), b.id());
        assert_eq!(new_key("/", 0).checkout, Path::new("/"));
        assert_ne!(new_key("/w/a", 0).id(), new_key("/w/b", 0).id());
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "canonical")]
    fn instance_key_rejects_parent_component() {
        new_key("/w/a/../b", 0);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "canonical")]
    fn instance_key_rejects_dot_component() {
        new_key("/w/./b", 0);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "canonical")]
    fn instance_key_rejects_trailing_slash() {
        new_key("/w/b/", 0);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "canonical")]
    fn instance_key_rejects_relative_path() {
        new_key("w/b", 0);
    }

    #[test]
    fn project_id_differs_per_common_dir() {
        assert_ne!(
            ProjectId::derive("webapp", "/a/.git".as_ref()),
            ProjectId::derive("webapp", "/b/.git".as_ref())
        );
    }

    #[test]
    fn project_id_has_name_and_hex8_suffix() {
        let id = ProjectId::derive("webapp", Path::new("abc"));
        assert_eq!(id.0, "webapp-ba7816bf");
    }
}
