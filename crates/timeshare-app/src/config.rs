//! The project config model, as the config loader produces it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use timeshare_domain::capability::CapabilityDecl;
use timeshare_domain::ids::{CapabilityName, ServiceName, hex};
use timeshare_domain::resolution::Mode;

/// A loaded `timeshare` project config.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectConfig {
    pub name: String,
    pub root: PathBuf,
    pub capabilities: BTreeMap<CapabilityName, CapabilityConfig>,
    pub services: BTreeMap<ServiceName, ServiceConfig>,
    pub profiles: BTreeMap<String, Profile>,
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
    /// `None` takes `Settings::default_linger`.
    pub linger: Option<Duration>,
    /// Script paths relative to the config root, one entry per script. A command that
    /// runs one of them directly is refused with a hint to use `timeshare up`.
    pub guard: Vec<String>,
    pub ready: Option<ReadyOverride>,
    pub capabilities: Vec<CapabilityName>,
    pub without: BTreeMap<CapabilityName, Toggle>,
    pub depends_on: Vec<ServiceName>,
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
    pub scheme: Option<String>,
    pub inputs: Vec<String>,
    pub respect_gitignore: bool,
    pub input_groups: BTreeMap<String, Vec<String>>,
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
            env: BTreeMap::new(),
            args: Vec::new(),
            scheme: None,
            inputs: Vec::new(),
            respect_gitignore: true,
            input_groups: BTreeMap::new(),
            entry: serde_json::Map::new(),
        }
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
        let doc = json!({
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
