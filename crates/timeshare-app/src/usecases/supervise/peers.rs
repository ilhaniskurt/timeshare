//! Dependency ports and URLs for launch templates.

use crate::config::{ProjectConfig, ServiceConfig};
use crate::deps::Deps;
use crate::error::AppError;
use crate::usecases::config_error;
use std::collections::BTreeMap;
use timeshare_domain::ids::ServiceName;
use timeshare_domain::instance::{Instance, InstanceState, local_url};
use timeshare_domain::start_order::NULL_PORT;

/// The dependencies of a launch: the address of each, and those that are not running.
pub(super) struct Peers {
    pub map: BTreeMap<ServiceName, (u16, String)>,
    /// Only for an instance with `no_deps`: they got the null address.
    pub missing: Vec<ServiceName>,
}

/// `{services.<dep>.…}` for each dependency of `svc`: its instance in the same checkout
/// (ordinal 0) first, else any instance in the project, the primary first. Only instances
/// in the same variant as `inst` count, so a default instance never takes the dependency
/// of a variant and the reverse. Only Ready, Starting and Restarting instances count: a
/// Stopping or Crashed one serves nothing. With none, an instance with `no_deps` gets the
/// null address (port `NULL_PORT`, the scheme of the dependency) and lists the dependency
/// in `missing`; any other instance fails.
pub(super) fn peers(
    deps: &Deps,
    cfg: &ProjectConfig,
    svc: &ServiceConfig,
    inst: &Instance,
) -> Result<Peers, AppError> {
    let all = deps.store.instances()?;
    let mut peers = Peers {
        map: BTreeMap::new(),
        missing: Vec::new(),
    };
    for dep in &svc.depends_on {
        let candidates: Vec<&Instance> = all
            .iter()
            .filter(|i| i.key.project == inst.key.project && i.key.service == *dep)
            .filter(|i| i.key.variant == inst.key.variant)
            .filter(|i| {
                matches!(
                    i.state,
                    InstanceState::Ready | InstanceState::Starting | InstanceState::Restarting
                )
            })
            .collect();
        let pick = candidates
            .iter()
            .find(|i| i.key.checkout == inst.key.checkout && i.key.ordinal == 0)
            .or_else(|| candidates.iter().find(|i| i.is_primary))
            .or_else(|| candidates.first());
        match pick {
            Some(pick) => {
                peers.map.insert(dep.clone(), (pick.port, pick.url.clone()));
            }
            None if inst.no_deps => {
                let scheme = cfg
                    .services
                    .get(dep)
                    .and_then(|s| s.scheme.as_deref())
                    .unwrap_or("http");
                let address = (NULL_PORT, local_url(scheme, NULL_PORT));
                peers.map.insert(dep.clone(), address);
                peers.missing.push(dep.clone());
            }
            None => {
                return Err(config_error(format!(
                    "dependency '{}' is not running",
                    dep.0
                )));
            }
        }
    }
    Ok(peers)
}
