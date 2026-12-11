//! The project config model, as the config loader produces it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_domain::capability::CapabilityDecl;
use timeshare_domain::ids::{CapabilityName, ServiceName, VariantName, hex};
use timeshare_domain::resolution::Mode;

/// A loaded `timeshare` project config.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectConfig {
    pub name: String,
    pub root: PathBuf,
    pub capabilities: BTreeMap<CapabilityName, CapabilityConfig>,
    pub services: BTreeMap<ServiceName, ServiceConfig>,
    pub profiles: BTreeMap<String, Profile>,
    pub variants: BTreeMap<VariantName, Variant>,
}

/// A declared capability.
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityConfig {
    pub decl: CapabilityDecl,
    pub description: Option<String>,
}

/// One service of a project.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceConfig {
    pub name: ServiceName,
    pub runtime: String,
    pub enabled: bool,
    pub preferred_port: Option<u16>,
    pub max_instances: Option<u32>,
    /// `None` takes `Settings::agent_linger` for an instance that an agent started, else
    /// `Settings::default_linger`.
    pub linger: Option<Duration>,
    /// Script paths relative to the config root, one entry per script. A command that
    /// runs one of them directly is refused with a hint to use `timeshare up`.
    pub guard: Vec<String>,
    pub ready: Option<ReadyOverride>,
    pub capabilities: Vec<CapabilityName>,
    pub without: BTreeMap<CapabilityName, Toggle>,
    pub depends_on: Vec<ServiceName>,
    /// Launch rank among the services of one checkout: a lower number starts first. Not part
    /// of `launch_hash`.
    pub start_order: Option<u16>,
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
    pub scheme: Option<String>,
    pub inputs: Vec<String>,
    pub respect_gitignore: bool,
    pub input_groups: BTreeMap<String, Vec<String>>,
    /// Set only by `in_variant`, as written in the config; never by `[services.<name>]`.
    pub env_file: Option<PathBuf>,
    /// Runtime-specific keys, checked against the runtime's `entry_schema`.
    pub entry: serde_json::Map<String, serde_json::Value>,
}

impl ServiceConfig {
    /// A service with the loader's defaults: enabled, gitignore respected, no own linger.
    pub fn new(name: &str, runtime: &str) -> Self {
        Self {
            name: ServiceName(name.into()),
            runtime: runtime.into(),
            enabled: true,
            preferred_port: None,
            max_instances: None,
            linger: None,
            guard: Vec::new(),
            ready: None,
            capabilities: Vec::new(),
            without: BTreeMap::new(),
            depends_on: Vec::new(),
            start_order: None,
            env: BTreeMap::new(),
            args: Vec::new(),
            scheme: None,
            inputs: Vec::new(),
            respect_gitignore: true,
            input_groups: BTreeMap::new(),
            env_file: None,
            entry: serde_json::Map::new(),
        }
    }

    /// This service as a variant changes it: env keys of the variant replace the service's,
    /// its args go after the service's args, and its env file is kept as written. With no
    /// settings the result equals `self`.
    #[must_use]
    pub fn in_variant(&self, v: Option<&VariantService>) -> Self {
        let mut out = self.clone();
        if let Some(v) = v {
            out.env
                .extend(v.env.iter().map(|(k, val)| (k.clone(), val.clone())));
            out.args.extend(v.args.iter().cloned());
            out.env_file.clone_from(&v.env_file);
        }
        out
    }

    /// Hash of the keys that change what the launched process does. Two checkouts whose
    /// service has the same hash run the same command line and env. Keys that only steer
    /// timeshare (linger, `max_instances`, guard, inputs, `preferred_port`) are left out.
    pub fn launch_hash(&self) -> String {
        use serde_json::{Value, json};
        let toggle = |t: &Toggle| json!({ "env": t.env, "args": t.args });
        let ready = self.ready.as_ref().map(|r| {
            json!({
                "http": r.http,
                "tcp": r.tcp,
                "timeout_s": r.timeout_s,
                "insecure_tls": r.insecure_tls,
            })
        });
        let without: serde_json::Map<String, Value> = self
            .without
            .iter()
            .map(|(cap, t)| (cap.0.clone(), toggle(t)))
            .collect();
        let mut doc = json!({
            "runtime": self.runtime,
            "entry": self.entry,
            "env": self.env,
            "args": self.args,
            "without": without,
            "scheme": self.scheme,
            "ready": ready,
            "depends_on": self.depends_on.iter().map(|s| &s.0).collect::<Vec<_>>(),
            "capabilities": self.capabilities.iter().map(|c| &c.0).collect::<Vec<_>>(),
        });
        // Only a variant has an env file, so the hash of every other service stays as it was.
        if let Some(file) = &self.env_file {
            doc["env_file"] = json!(file.to_string_lossy());
        }
        let mut text = String::new();
        canonical_json(&doc, &mut text);
        let digest = <sha2::Sha256 as sha2::Digest>::digest(text.as_bytes());
        hex(&digest[..8])
    }
}

/// JSON text with object keys sorted, so the hash does not depend on map order.
fn canonical_json(v: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (n, k) in keys.into_iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical_json(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.push_str(&v.to_string());
        }
    }
}

/// A named set of overrides for the services of a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variant {
    /// `None` takes `Settings::agent_linger`; the `linger` of the service does not apply.
    pub linger: Option<Duration>,
    pub services: BTreeMap<ServiceName, VariantService>,
}

/// What a variant changes for one service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VariantService {
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
    /// As written: absolute, `~/...`, or relative to the config root. Resolve with
    /// `Variant::env_file_path`; the loader never reads the file.
    pub env_file: Option<PathBuf>,
}

impl Variant {
    /// The env file of `service`: an absolute path stays, `~` and `~/x` are in `home`, any
    /// other path is relative to `root`. `~user` is not looked up, so it is a relative path.
    pub fn env_file_path(
        &self,
        service: &ServiceName,
        root: &Path,
        home: &Path,
    ) -> Option<PathBuf> {
        let file = self.services.get(service)?.env_file.as_deref()?;
        Some(match file.strip_prefix("~") {
            Ok(rest) if rest.as_os_str().is_empty() => home.to_path_buf(),
            Ok(rest) => home.join(rest),
            Err(_) => root.join(file),
        })
    }
}

/// Extra env and args applied when a capability is off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toggle {
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
}

/// Config overrides for the runtime's readiness check.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadyOverride {
    pub http: Option<String>,
    pub tcp: bool,
    pub timeout_s: Option<u64>,
    pub insecure_tls: Option<bool>,
}

/// A named set of services started together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub services: Vec<ServiceName>,
    pub mode: Mode,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    fn launch_hash_is_stable_and_ignores_map_order() {
        let mut a = ServiceConfig::new("web", "npm");
        a.entry.insert("dir".into(), "web".into());
        a.entry.insert("script".into(), "dev".into());
        let mut b = ServiceConfig::new("web", "npm");
        b.entry.insert("script".into(), "dev".into());
        b.entry.insert("dir".into(), "web".into());
        assert_eq!(a.launch_hash(), b.launch_hash());
        assert_eq!(a.launch_hash().len(), 16);
    }

    #[test]
    fn launch_hash_changes_with_launch_keys() {
        let base = ServiceConfig::new("web", "npm");
        let changes: Vec<fn(&mut ServiceConfig)> = vec![
            |s| s.runtime = "command".into(),
            |s| _ = s.env.insert("A".into(), "1".into()),
            |s| s.args.push("--x".into()),
            |s| {
                _ = s
                    .without
                    .insert(CapabilityName("pay".into()), Toggle::default());
            },
            |s| s.scheme = Some("https".into()),
            |s| s.ready = Some(ReadyOverride::default()),
            |s| s.depends_on.push(ServiceName("api".into())),
            |s| s.capabilities.push(CapabilityName("pay".into())),
            |s| _ = s.entry.insert("dir".into(), "web".into()),
        ];
        for change in changes {
            let mut s = base.clone();
            change(&mut s);
            assert_ne!(s.launch_hash(), base.launch_hash(), "{s:?}");
        }
    }

    #[test]
    fn launch_hash_ignores_start_order() {
        let base = ServiceConfig::new("web", "npm");
        let mut ordered = base.clone();
        ordered.start_order = Some(3);
        assert_eq!(ordered.launch_hash(), base.launch_hash());
    }

    #[test]
    fn launch_hash_of_a_service_without_an_env_file_is_unchanged() {
        let mut full = ServiceConfig::new("web", "npm");
        full.entry.insert("dir".into(), "web".into());
        full.env.insert("A".into(), "1".into());
        full.args.push("--x".into());
        full.depends_on.push(ServiceName("api".into()));
        assert_eq!(
            [
                ServiceConfig::new("web", "npm").launch_hash(),
                full.launch_hash()
            ],
            ["bb04018092ac3a1a", "7e35e686190400a6"]
        );
    }

    fn variant_service(
        env: &[(&str, &str)],
        args: &[&str],
        env_file: Option<&str>,
    ) -> VariantService {
        VariantService {
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env_file: env_file.map(PathBuf::from),
        }
    }

    #[test]
    fn in_variant_replaces_env_and_appends_args() {
        let mut base = ServiceConfig::new("api", "command");
        base.env.insert("A".into(), "1".into());
        base.env.insert("B".into(), "2".into());
        base.args.push("--base".into());
        let v = variant_service(&[("B", "other"), ("C", "3")], &["--extra"], Some("x.env"));
        let out = base.in_variant(Some(&v));
        assert_eq!(out.env["A"], "1");
        assert_eq!(out.env["B"], "other");
        assert_eq!(out.env["C"], "3");
        assert_eq!(out.args, ["--base", "--extra"]);
        assert_eq!(out.env_file, Some(PathBuf::from("x.env")));
        assert_eq!(base.env["B"], "2", "the service itself does not change");
    }

    #[test]
    fn launch_hash_differs_with_a_variant() {
        let base = ServiceConfig::new("api", "command");
        let changes = [
            variant_service(&[("A", "1")], &[], None),
            variant_service(&[], &["--x"], None),
            variant_service(&[], &[], Some("a.env")),
        ];
        let hashes: Vec<String> = changes
            .iter()
            .map(|v| base.in_variant(Some(v)).launch_hash())
            .collect();
        for hash in &hashes {
            assert_ne!(*hash, base.launch_hash());
        }
        assert_eq!(hashes.len(), hashes.iter().collect::<BTreeSet<_>>().len());
        let other_file = base.in_variant(Some(&variant_service(&[], &[], Some("b.env"))));
        assert_ne!(other_file.launch_hash(), hashes[2]);
    }

    #[test]
    fn launch_hash_is_the_same_for_a_variant_without_settings_for_the_service() {
        let mut base = ServiceConfig::new("api", "command");
        base.env.insert("A".into(), "1".into());
        let empty = variant_service(&[], &[], None);
        assert_eq!(base.in_variant(None), base);
        assert_eq!(base.in_variant(Some(&empty)), base);
        assert_eq!(
            base.in_variant(Some(&empty)).launch_hash(),
            base.launch_hash()
        );
    }

    fn variant_with(service: &str, file: Option<&str>) -> Variant {
        Variant {
            linger: None,
            services: BTreeMap::from([(
                ServiceName(service.into()),
                variant_service(&[], &[], file),
            )]),
        }
    }

    #[test]
    fn env_file_path_resolves_each_form() {
        let root = Path::new("/repo");
        let home = Path::new("/home/u");
        let api = ServiceName("api".into());
        let resolve =
            |file: Option<&str>| variant_with("api", file).env_file_path(&api, root, home);
        assert_eq!(
            resolve(Some("/etc/x.env")),
            Some(PathBuf::from("/etc/x.env"))
        );
        assert_eq!(
            resolve(Some("~/.config/x.env")),
            Some(PathBuf::from("/home/u/.config/x.env"))
        );
        assert_eq!(resolve(Some("~")), Some(PathBuf::from("/home/u")));
        assert_eq!(
            resolve(Some("env/x.env")),
            Some(PathBuf::from("/repo/env/x.env"))
        );
        assert_eq!(
            resolve(Some("~user/x.env")),
            Some(PathBuf::from("/repo/~user/x.env"))
        );
        assert_eq!(resolve(None), None);
        let ghost = ServiceName("ghost".into());
        assert_eq!(
            variant_with("api", Some("x")).env_file_path(&ghost, root, home),
            None
        );
    }

    #[test]
    fn launch_hash_ignores_timeshare_only_keys() {
        let base = ServiceConfig::new("web", "npm");
        let mut s = base.clone();
        s.linger = Some(Duration::from_secs(1));
        s.max_instances = Some(3);
        s.preferred_port = Some(5000);
        s.guard.push("dev.sh".into());
        s.inputs.push("src/**".into());
        s.respect_gitignore = false;
        s.enabled = false;
        assert_eq!(s.launch_hash(), base.launch_hash());
    }
}
