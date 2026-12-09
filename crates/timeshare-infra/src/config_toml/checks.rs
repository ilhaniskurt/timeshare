//! Checks that look past one key: templates, dependency cycles, duplicate ports.

use std::collections::BTreeMap;
use std::path::PathBuf;
use timeshare_app::config::ServiceConfig;
use timeshare_domain::ids::ServiceName;
use timeshare_domain::resolution::dependency_layers;
use timeshare_domain::start_order::order_conflict;
use timeshare_domain::template::{TemplateVars, referenced_services, render};

use super::Res;
use super::source::Cx;

/// Checks `{...}` placeholders against the variables a service can see.
pub(super) struct Checker {
    depends_on: Vec<ServiceName>,
    vars: TemplateVars,
}

impl Checker {
    pub(super) fn new(depends_on: &[ServiceName]) -> Self {
        let vars = TemplateVars {
            port: Some(1),
            scheme: "http".into(),
            checkout: PathBuf::from("/"),
            state_dir: PathBuf::from("/"),
            services: depends_on
                .iter()
                .map(|d| (d.clone(), (1, "http://localhost:1".to_owned())))
                .collect(),
        };
        Self {
            depends_on: depends_on.to_vec(),
            vars,
        }
    }

    pub(super) fn run(&self, text: &str) -> Result<(), String> {
        if let Some(other) = referenced_services(text)
            .into_iter()
            .find(|s| !self.depends_on.contains(s))
        {
            return Err(format!(
                "template refers to service \"{}\", which is not in depends_on",
                other.0
            ));
        }
        render(text, &self.vars)
            .map(drop)
            .map_err(|e| e.to_string())
    }
}

pub(super) fn check_cycles(cx: &Cx, services: &BTreeMap<ServiceName, ServiceConfig>) -> Res<()> {
    let names: Vec<ServiceName> = services.keys().cloned().collect();
    let deps = services
        .iter()
        .map(|(k, s)| (k.clone(), s.depends_on.clone()))
        .collect();
    dependency_layers(&names, &deps).map(drop).map_err(|e| {
        let first = e.services.first().map_or("", |s| s.0.as_str());
        cx.error(
            &["services".into(), first.into(), "depends_on".into()],
            e.to_string(),
        )
    })
}

pub(super) fn check_start_order(
    cx: &Cx,
    services: &BTreeMap<ServiceName, ServiceConfig>,
) -> Res<()> {
    let orders = services
        .iter()
        .filter_map(|(k, s)| s.start_order.map(|o| (k.clone(), o)))
        .collect();
    let deps = services
        .iter()
        .map(|(k, s)| (k.clone(), s.depends_on.clone()))
        .collect();
    match order_conflict(&orders, &deps) {
        None => Ok(()),
        Some((dependent, dependency)) => Err(cx.error(
            &["services".into(), dependent.0.clone(), "start_order".into()],
            format!(
                "{} starts before {}, which it depends on; give {} a start_order of at most {}'s",
                dependent.0, dependency.0, dependency.0, dependent.0
            ),
        )),
    }
}

pub(super) fn check_ports(cx: &Cx, services: &BTreeMap<ServiceName, ServiceConfig>) -> Res<()> {
    let mut seen: BTreeMap<u16, &ServiceName> = BTreeMap::new();
    for svc in services.values().filter(|s| s.enabled) {
        let Some(port) = svc.preferred_port else {
            continue;
        };
        if let Some(first) = seen.insert(port, &svc.name) {
            return Err(cx.error(
                &[
                    "services".into(),
                    svc.name.0.clone(),
                    "preferred_port".into(),
                ],
                format!(
                    "port {port} is also the preferred_port of services.{}",
                    first.0
                ),
            ));
        }
    }
    Ok(())
}
