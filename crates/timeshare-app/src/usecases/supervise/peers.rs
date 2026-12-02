//! Dependency ports and URLs for launch templates.

use crate::config::ServiceConfig;
use crate::deps::Deps;
use crate::error::AppError;
use crate::usecases::config_error;
use std::collections::BTreeMap;
use timeshare_domain::ids::ServiceName;
use timeshare_domain::instance::{Instance, InstanceState};

/// `{services.<dep>.…}` for each dependency of `svc`: its instance in the same checkout
/// (ordinal 0) first, else any instance in the project, the primary first. Only instances
/// in the same variant as `inst` count, so a default instance never takes the dependency
/// of a variant and the reverse. Only Ready, Starting and Restarting instances count: a
/// Stopping or Crashed one serves nothing.
pub(super) fn peers(
    deps: &Deps,
    svc: &ServiceConfig,
    inst: &Instance,
) -> Result<BTreeMap<ServiceName, (u16, String)>, AppError> {
    let all = deps.store.instances()?;
    let mut peers = BTreeMap::new();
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
            .or_else(|| candidates.first())
            .ok_or_else(|| config_error(format!("dependency '{}' is not running", dep.0)))?;
        peers.insert(dep.clone(), (pick.port, pick.url.clone()));
    }
    Ok(peers)
}
