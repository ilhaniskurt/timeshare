//! Turns the merged config into a `ProjectConfig`, checking every key.

use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use timeshare_app::config::{
    CapabilityConfig, Profile, ProjectConfig, ReadyOverride, ServiceConfig, Toggle, Variant,
    VariantService,
};
use timeshare_app::ports::config::ConfigError;
use timeshare_app::runtime::{RuntimeError, RuntimeRegistry};
use timeshare_domain::capability::CapabilityDecl;
use timeshare_domain::fingerprint::{CONFIG_GROUP, OTHER_GROUP};
use timeshare_domain::ids::{CapabilityName, ServiceName, VariantName};
use timeshare_domain::resolution::Mode;
use toml::Value;

use super::Res;
use super::checks::{Checker, check_cycles, check_ports, check_start_order};
use super::node::{Fields, Node};
use super::source::Cx;

/// Service keys that timeshare owns. Every other key belongs to the runtime.
pub(crate) const COMMON_SERVICE_KEYS: [&str; 17] = [
    "runtime",
    "enabled",
    "preferred_port",
    "max_instances",
    "linger",
    "guard",
    "ready",
    "capabilities",
    "without",
    "depends_on",
    "env",
    "args",
    "scheme",
    "inputs",
    "respect_gitignore",
    "input_groups",
    "start_order",
];

pub(crate) const TOP_KEYS: [&str; 5] = ["name", "capabilities", "services", "profiles", "variants"];
pub(crate) const CAPABILITY_KEYS: [&str; 2] = ["description", "limit"];
pub(crate) const PROFILE_KEYS: [&str; 2] = ["services", "mode"];
pub(crate) const READY_KEYS: [&str; 4] = ["http", "tcp", "timeout_s", "insecure_tls"];
pub(crate) const TOGGLE_KEYS: [&str; 2] = ["env", "args"];
pub(crate) const VARIANT_KEYS: [&str; 2] = ["linger", "services"];
pub(crate) const VARIANT_SERVICE_KEYS: [&str; 3] = ["env", "args", "env_file"];

/// Names end up in instance ids and file names.
fn check_name(node: &Node<'_>, name: &str) -> Res<()> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(node.err(format!(
            "invalid name \"{name}\": use letters, digits, '-' and '_'"
        )))
    }
}

struct Known {
    capabilities: BTreeSet<CapabilityName>,
    services: BTreeSet<ServiceName>,
}

pub(super) fn build(
    cx: &Cx,
    merged: &Value,
    root: &Path,
    registry: &RuntimeRegistry,
) -> Res<ProjectConfig> {
    let top = Node::root(cx, merged).table()?;
    top.only(&TOP_KEYS)?;

    let name_node = top.require("name")?;
    let name = name_node.string()?;
    check_name(&name_node, name)?;

    let mut capabilities = BTreeMap::new();
    if let Some(node) = top.get("capabilities") {
        for (key, cap) in node.table()?.entries() {
            check_name(&cap, key)?;
            let (name, config) = parse_capability(key, &cap)?;
            capabilities.insert(name, config);
        }
    }

    let service_nodes: Vec<(&String, Node<'_>)> = match top.get("services") {
        Some(node) => node.table()?.entries().collect(),
        None => Vec::new(),
    };
    let known = Known {
        capabilities: capabilities.keys().cloned().collect(),
        services: service_nodes
            .iter()
            .map(|(k, _)| ServiceName((*k).clone()))
            .collect(),
    };
    let mut services = BTreeMap::new();
    for (key, node) in &service_nodes {
        check_name(node, key)?;
        let service = parse_service(key, node, &known, root, registry)?;
        services.insert(service.name.clone(), service);
    }

    check_cycles(cx, &services)?;
    check_start_order(cx, &services)?;
    check_ports(cx, &services)?;

    let mut profiles = BTreeMap::new();
    if let Some(node) = top.get("profiles") {
        for (key, profile) in node.table()?.entries() {
            profiles.insert(key.clone(), parse_profile(&profile, &known)?);
        }
    }

    let mut variants = BTreeMap::new();
    if let Some(node) = top.get("variants") {
        for (key, variant) in node.table()?.entries() {
            check_name(&variant, key)?;
            variants.insert(
                VariantName(key.clone()),
                parse_variant(key, &variant, &services)?,
            );
        }
    }

    Ok(ProjectConfig {
        name: name.to_owned(),
        root: root.to_path_buf(),
        capabilities,
        services,
        profiles,
        variants,
    })
}

fn parse_variant(
    key: &str,
    node: &Node<'_>,
    services: &BTreeMap<ServiceName, ServiceConfig>,
) -> Res<Variant> {
    let fields = node.table()?;
    fields.only(&VARIANT_KEYS)?;
    let linger = fields.get("linger").map(|n| parse_linger(&n)).transpose()?;
    let mut variant_services = BTreeMap::new();
    if let Some(list) = fields.get("services") {
        for (name, entry) in list.table()?.entries() {
            let service = ServiceName(name.clone());
            let Some(config) = services.get(&service) else {
                return Err(entry.err(format!(
                    "variant \"{key}\" names service \"{name}\", which the config does not have"
                )));
            };
            variant_services.insert(service, parse_variant_service(&entry, config)?);
        }
    }
    Ok(Variant {
        linger,
        services: variant_services,
    })
}

/// The templates of a variant see the same services as the templates of `service`.
fn parse_variant_service(node: &Node<'_>, service: &ServiceConfig) -> Res<VariantService> {
    let fields = node.table()?;
    fields.only(&VARIANT_SERVICE_KEYS)?;
    let check = Checker::new(&service.depends_on);
    let env_file = match fields.get("env_file") {
        None => None,
        Some(n) if n.string()?.is_empty() => return Err(n.err("must not be empty")),
        Some(n) => Some(PathBuf::from(n.string()?)),
    };
    Ok(VariantService {
        env: fields
            .get("env")
            .map(|n| n.templates_map(&check))
            .transpose()?
            .unwrap_or_default(),
        args: fields
            .get("args")
            .map(|n| n.templates_list(&check))
            .transpose()?
            .unwrap_or_default(),
        env_file,
    })
}

fn parse_capability(key: &str, node: &Node<'_>) -> Res<(CapabilityName, CapabilityConfig)> {
    let fields = node.table()?;
    fields.only(&CAPABILITY_KEYS)?;
    let description = fields.opt_string("description")?;
    let limit = match fields.get("limit") {
        Some(n) => n.count_u32()?,
        None => 1,
    };
    let name = CapabilityName(key.to_owned());
    let decl = CapabilityDecl {
        name: name.clone(),
        limit,
    };
    Ok((name, CapabilityConfig { decl, description }))
}

fn parse_profile(node: &Node<'_>, known: &Known) -> Res<Profile> {
    let fields = node.table()?;
    fields.only(&PROFILE_KEYS)?;
    let list = fields.require("services")?;
    let services = service_list(&list, known)?;
    let mode = match fields.get("mode") {
        None => Mode::Here,
        Some(n) => match n.string()? {
            "here" => Mode::Here,
            "auto" => Mode::Auto,
            "shared" => Mode::Shared,
            _ => return Err(n.must_be("here, auto or shared")),
        },
    };
    Ok(Profile { services, mode })
}

fn service_list(node: &Node<'_>, known: &Known) -> Res<Vec<ServiceName>> {
    node.strings()?
        .into_iter()
        .map(|s| {
            let name = ServiceName(s);
            if known.services.contains(&name) {
                Ok(name)
            } else {
                Err(node.err(format!("unknown service \"{}\"", name.0)))
            }
        })
        .collect()
}

fn parse_ready(node: &Node<'_>) -> Res<ReadyOverride> {
    let fields = node.table()?;
    fields.only(&READY_KEYS)?;
    Ok(ReadyOverride {
        http: fields.opt_string("http")?,
        tcp: fields.opt_bool("tcp")?.unwrap_or(false),
        timeout_s: fields.get("timeout_s").map(|n| n.at_least(1)).transpose()?,
        insecure_tls: fields.opt_bool("insecure_tls")?,
    })
}

fn parse_without(
    node: &Node<'_>,
    known: &Known,
    listed: &[CapabilityName],
    check: &Checker,
) -> Res<BTreeMap<CapabilityName, Toggle>> {
    let mut out = BTreeMap::new();
    for (key, toggle) in node.table()?.entries() {
        let name = CapabilityName(key.clone());
        if !known.capabilities.contains(&name) {
            return Err(toggle.err(format!("undeclared capability \"{key}\"")));
        }
        if !listed.contains(&name) {
            return Err(toggle.err(format!(
                "the service does not list capability \"{key}\" in `capabilities`"
            )));
        }
        let fields = toggle.table()?;
        fields.only(&TOGGLE_KEYS)?;
        out.insert(
            name,
            Toggle {
                env: fields
                    .get("env")
                    .map(|n| n.templates_map(check))
                    .transpose()?
                    .unwrap_or_default(),
                args: fields
                    .get("args")
                    .map(|n| n.templates_list(check))
                    .transpose()?
                    .unwrap_or_default(),
            },
        );
    }
    Ok(out)
}

fn parse_guard(node: &Node<'_>) -> Res<Vec<String>> {
    let entries = node.strings()?;
    if let Some(entry) = entries.iter().find(|e| e.contains(char::is_whitespace)) {
        return Err(node.err(format!(
            "guard entry \"{entry}\" contains whitespace; list script paths, not commands"
        )));
    }
    Ok(entries)
}

fn parse_service(
    key: &str,
    node: &Node<'_>,
    known: &Known,
    root: &Path,
    registry: &RuntimeRegistry,
) -> Res<ServiceConfig> {
    let fields = node.table()?;
    let runtime_node = fields.require("runtime")?;
    let runtime = runtime_node.string()?;
    let Some(adapter) = registry.get(runtime) else {
        return Err(runtime_node.err(format!(
            "unknown runtime \"{runtime}\" (known: {})",
            registry.names().join(", ")
        )));
    };
    let mut svc = ServiceConfig::new(key, runtime);

    if let Some(n) = fields.get("enabled") {
        svc.enabled = n.boolean()?;
    }
    if let Some(n) = fields.get("preferred_port") {
        svc.preferred_port = Some(n.port()?);
    }
    if let Some(n) = fields.get("max_instances") {
        svc.max_instances = Some(n.count_u32()?);
    }
    if let Some(n) = fields.get("linger") {
        svc.linger = Some(parse_linger(&n)?);
    }
    if let Some(n) = fields.get("guard") {
        svc.guard = parse_guard(&n)?;
    }
    if let Some(n) = fields.get("ready") {
        svc.ready = Some(parse_ready(&n)?);
    }
    if let Some(n) = fields.get("capabilities") {
        svc.capabilities = parse_service_capabilities(&n, known)?;
    }
    if let Some(n) = fields.get("depends_on") {
        svc.depends_on = service_list(&n, known)?;
    }
    if let Some(n) = fields.get("start_order") {
        svc.start_order = Some(n.start_order()?);
    }
    let check = Checker::new(&svc.depends_on);
    if let Some(n) = fields.get("without") {
        svc.without = parse_without(&n, known, &svc.capabilities, &check)?;
    }
    if let Some(n) = fields.get("env") {
        svc.env = n.templates_map(&check)?;
    }
    if let Some(n) = fields.get("args") {
        svc.args = n.templates_list(&check)?;
    }
    if let Some(n) = fields.get("scheme") {
        svc.scheme = Some(parse_scheme(&n)?);
    }
    if let Some(n) = fields.get("inputs") {
        svc.inputs = n.strings()?;
    }
    if let Some(n) = fields.get("respect_gitignore") {
        svc.respect_gitignore = n.boolean()?;
    }
    if let Some(n) = fields.get("input_groups") {
        svc.input_groups = parse_input_groups(&n)?;
    }
    svc.entry = runtime_entry(&fields, &check)?;

    adapter
        .plan(&svc, root)
        .map_err(|e| runtime_error(node, e, &svc))?;
    Ok(svc)
}

fn parse_linger(node: &Node<'_>) -> Res<Duration> {
    let text = node
        .value
        .as_str()
        .ok_or_else(|| node.must_be("a duration string such as \"10m\""))?;
    humantime::parse_duration(text).map_err(|_| node.err(format!("invalid duration \"{text}\"")))
}

fn parse_service_capabilities(node: &Node<'_>, known: &Known) -> Res<Vec<CapabilityName>> {
    node.strings()?
        .into_iter()
        .map(|c| {
            let name = CapabilityName(c);
            if known.capabilities.contains(&name) {
                Ok(name)
            } else {
                Err(node.err(format!("undeclared capability \"{}\"", name.0)))
            }
        })
        .collect()
}

fn parse_scheme(node: &Node<'_>) -> Res<String> {
    match node.string()? {
        s @ ("http" | "https") => Ok(s.to_owned()),
        _ => Err(node.must_be("\"http\" or \"https\"")),
    }
}

fn parse_input_groups(node: &Node<'_>) -> Res<BTreeMap<String, Vec<String>>> {
    let mut groups = BTreeMap::new();
    for (group, list) in node.table()?.entries() {
        if group == OTHER_GROUP {
            return Err(list.err("`other` is reserved for files outside all groups"));
        }
        if group == CONFIG_GROUP {
            return Err(list.err("`config` is reserved for service config differences"));
        }
        groups.insert(group.clone(), list.strings()?);
    }
    Ok(groups)
}

/// The keys of a service that belong to its runtime, with their templates checked.
fn runtime_entry(fields: &Fields<'_>, check: &Checker) -> Res<Map<String, Json>> {
    let mut entry = Map::new();
    for (k, v) in fields.entries() {
        if !COMMON_SERVICE_KEYS.contains(&k.as_str()) {
            v.check_templates_in(check)?;
            entry.insert(k.clone(), to_json(v.value));
        }
    }
    Ok(entry)
}

fn to_json(value: &Value) -> Json {
    match value {
        Value::String(s) => Json::String(s.clone()),
        Value::Integer(i) => Json::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or(Json::Null, Json::Number),
        Value::Boolean(b) => Json::Bool(*b),
        Value::Datetime(d) => Json::String(d.to_string()),
        Value::Array(items) => Json::Array(items.iter().map(to_json).collect()),
        Value::Table(t) => Json::Object(
            t.iter()
                .map(|(k, v)| (k.clone(), to_json(v)))
                .collect::<Map<_, _>>(),
        ),
    }
}

/// The error points at the key only when the entry has it; a missing key points at the service.
fn runtime_error(node: &Node<'_>, e: RuntimeError, svc: &ServiceConfig) -> ConfigError {
    let RuntimeError::Invalid { key, message, .. } = e;
    let mut path = node.path.clone();
    if let Some(key) = key
        && svc.entry.contains_key(&key)
    {
        path.push(key);
    }
    node.err_at(&path, message)
}
