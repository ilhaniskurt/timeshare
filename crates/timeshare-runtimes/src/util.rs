//! Entry validation and lexical path helpers shared by the runtimes.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use timeshare_app::config::ServiceConfig;
use timeshare_app::runtime::RuntimeError;
use timeshare_domain::guard::normalize;
use timeshare_domain::ids::ServiceName;

/// A JSON Schema object over the runtime-specific keys only.
pub(crate) fn object_schema(properties: &Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// A service entry checked against its runtime's schema, with typed getters.
pub(crate) struct Entry<'a> {
    service: &'a ServiceName,
    map: &'a Map<String, Value>,
}

impl<'a> Entry<'a> {
    /// Checks that `svc.entry` has every required key and no unknown key.
    pub(crate) fn new(svc: &'a ServiceConfig, schema: &Value) -> Result<Self, RuntimeError> {
        let entry = Entry {
            service: &svc.name,
            map: &svc.entry,
        };
        let known = schema["properties"].as_object();
        if let Some(key) = entry
            .map
            .keys()
            .find(|k| known.is_none_or(|p| !p.contains_key(k.as_str())))
        {
            let mut valid: Vec<&str> = known
                .into_iter()
                .flat_map(|p| p.keys())
                .map(String::as_str)
                .collect();
            valid.sort_unstable();
            let hint = if valid.is_empty() {
                String::new()
            } else {
                format!(" (valid keys: {})", valid.join(", "))
            };
            return Err(entry.error(Some(key), &format!("unknown key '{key}'{hint}")));
        }
        let required = schema["required"].as_array().into_iter().flatten();
        for key in required.filter_map(Value::as_str) {
            if !entry.map.contains_key(key) {
                return Err(entry.missing(key));
            }
        }
        Ok(entry)
    }

    /// An error for this entry; `key` is the entry key that `message` is about.
    pub(crate) fn error(&self, key: Option<&str>, message: &str) -> RuntimeError {
        RuntimeError::Invalid {
            service: self.service.clone(),
            key: key.map(str::to_owned),
            message: message.to_owned(),
        }
    }

    fn wrong_type(&self, key: &str, expected: &str) -> RuntimeError {
        self.error(Some(key), &format!("key '{key}' must be {expected}"))
    }

    fn missing(&self, key: &str) -> RuntimeError {
        self.error(Some(key), &format!("missing key '{key}'"))
    }

    pub(crate) fn required_str(&self, key: &str) -> Result<&'a str, RuntimeError> {
        self.string(key)?.ok_or_else(|| self.missing(key))
    }

    pub(crate) fn required_list(&self, key: &str) -> Result<Vec<String>, RuntimeError> {
        self.string_list(key)?.ok_or_else(|| self.missing(key))
    }

    /// The directory or file that `key` names: `relative` resolved under `root`.
    pub(crate) fn path(
        &self,
        root: &Path,
        key: &str,
        relative: &str,
    ) -> Result<PathBuf, RuntimeError> {
        resolve(root, relative).ok_or_else(|| {
            self.error(
                Some(key),
                &format!("key '{key}' must stay inside the repository"),
            )
        })
    }

    pub(crate) fn string(&self, key: &str) -> Result<Option<&'a str>, RuntimeError> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(self.wrong_type(key, "a string")),
        }
    }

    pub(crate) fn boolean(&self, key: &str) -> Result<Option<bool>, RuntimeError> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(self.wrong_type(key, "a boolean")),
        }
    }

    pub(crate) fn string_list(&self, key: &str) -> Result<Option<Vec<String>>, RuntimeError> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()
                .map(Some)
                .ok_or_else(|| self.wrong_type(key, "a list of strings")),
            Some(_) => Err(self.wrong_type(key, "a list of strings")),
        }
    }

    pub(crate) fn string_map(
        &self,
        key: &str,
    ) -> Result<Option<BTreeMap<String, String>>, RuntimeError> {
        match self.map.get(key) {
            None => Ok(None),
            Some(Value::Object(items)) => items
                .iter()
                .map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect::<Option<BTreeMap<_, _>>>()
                .map(Some)
                .ok_or_else(|| self.wrong_type(key, "a map of strings")),
            Some(_) => Err(self.wrong_type(key, "a map of strings")),
        }
    }
}

/// `root.join(relative)` with `.` and `..` resolved lexically; `None` when the result
/// is outside `root`. Touches no filesystem.
fn resolve(root: &Path, relative: &str) -> Option<PathBuf> {
    let path = normalize(&root.join(relative));
    path.starts_with(normalize(root)).then_some(path)
}

/// A glob under `dir` (absolute, inside `root`), written relative to `root`.
/// A directory that is the root itself gives a bare `tail`.
fn glob_under(root: &Path, dir: &Path, tail: &str) -> String {
    let root = normalize(root);
    let base = dir.strip_prefix(&root).unwrap_or(dir);
    if base.as_os_str().is_empty() {
        tail.to_owned()
    } else {
        format!("{}/{tail}", base.display())
    }
}

/// Every file under `dir`, without the directories named in `excluded` at any depth.
pub(crate) fn inputs_under(root: &Path, dir: &Path, excluded: &[&str]) -> Vec<String> {
    let mut inputs = vec![glob_under(root, dir, "**")];
    inputs.extend(excluded.iter().map(|name| {
        let tail = format!("**/{name}/**");
        format!("!{}", glob_under(root, dir, &tail))
    }));
    inputs
}

pub(crate) fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
pub(crate) fn test_service(runtime: &str, entry: Value) -> ServiceConfig {
    let mut svc = ServiceConfig::new("api", runtime);
    if let Value::Object(map) = entry {
        svc.entry = map;
    }
    svc
}

#[cfg(test)]
pub(crate) fn root() -> &'static Path {
    Path::new("/repo")
}

/// True when the launch guard refuses `cmd`, run in `cwd`, for the signatures of `svc`.
#[cfg(test)]
pub(crate) fn guarded(
    adapter: &dyn timeshare_app::runtime::RuntimeAdapter,
    svc: &ServiceConfig,
    cwd: &Path,
    cmd: &str,
) -> bool {
    guarded_with(
        adapter,
        svc,
        &timeshare_app::runtime::GuardFacts::default(),
        cwd,
        cmd,
    )
}

/// Like [`guarded`], with the facts that the project's files give.
#[cfg(test)]
pub(crate) fn guarded_with(
    adapter: &dyn timeshare_app::runtime::RuntimeAdapter,
    svc: &ServiceConfig,
    facts: &timeshare_app::runtime::GuardFacts,
    cwd: &Path,
    cmd: &str,
) -> bool {
    use timeshare_domain::guard::{ServiceSignature, guard_check};
    let sigs: Vec<ServiceSignature> = adapter
        .launch_signatures(svc, root(), facts)
        .into_iter()
        .map(|sig| ServiceSignature {
            service: svc.name.clone(),
            sig,
        })
        .collect();
    guard_check(cmd, cwd, &sigs).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_domain::testing::TestResult;

    #[test]
    fn resolve_is_lexical() {
        let root = Path::new("/repo");
        assert_eq!(resolve(root, "./a/../b"), Some("/repo/b".into()));
        assert_eq!(resolve(root, "."), Some("/repo".into()));
        assert_eq!(resolve(root, "/repo/a"), Some("/repo/a".into()));
        assert_eq!(
            resolve(Path::new("/repo/x/.."), "a"),
            Some("/repo/a".into())
        );
    }

    #[test]
    fn resolve_refuses_a_path_outside_the_root() {
        let root = Path::new("/repo");
        assert_eq!(resolve(root, "../x"), None);
        assert_eq!(resolve(root, ".."), None);
        assert_eq!(resolve(root, "a/../../repo2"), None);
        assert_eq!(resolve(root, "/x"), None);
        assert_eq!(resolve(root, "/"), None);
        assert_eq!(resolve(root, "../repo/a"), Some("/repo/a".into()));
    }

    #[test]
    fn inputs_under_excludes_the_named_directories() {
        let root = Path::new("/repo");
        assert_eq!(
            inputs_under(root, Path::new("/repo/web"), &["a", "b"]),
            ["web/**", "!web/**/a/**", "!web/**/b/**"]
        );
        assert_eq!(inputs_under(root, root, &["a"]), ["**", "!**/a/**"]);
        assert_eq!(inputs_under(root, root, &[]), ["**"]);
    }

    #[test]
    fn glob_under_is_root_relative() {
        let root = Path::new("/repo");
        assert_eq!(
            glob_under(root, Path::new("/repo/src/Api"), "**"),
            "src/Api/**"
        );
        assert_eq!(glob_under(root, Path::new("/repo"), "**"), "**");
    }

    #[test]
    fn unknown_key_lists_the_valid_keys_sorted_or_none() -> TestResult {
        let svc = test_service("x", json!({"zeta": 1}));
        let schema = object_schema(&json!({"b": {}, "a": {}}), &[]);
        let err = Entry::new(&svc, &schema).err().ok_or("expected an error")?;
        assert_eq!(
            err.to_string(),
            "services.api: unknown key 'zeta' (valid keys: a, b)"
        );
        assert_eq!(
            err,
            RuntimeError::Invalid {
                service: ServiceName("api".into()),
                key: Some("zeta".into()),
                message: "unknown key 'zeta' (valid keys: a, b)".into(),
            }
        );
        let none = object_schema(&json!({}), &[]);
        let err = Entry::new(&svc, &none).err().ok_or("expected an error")?;
        assert_eq!(err.to_string(), "services.api: unknown key 'zeta'");
        Ok(())
    }
}
