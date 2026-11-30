//! What `up`, `restart` and `join_instance` see under the project lock: the project's
//! instances after the dead supervisors are reaped, and the capability grant views built
//! from them.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::CallerIdentity;
use crate::usecases::caller::project_instances;
use crate::usecases::claims_view::{Holder, holders, reap_dead_supervisors};
use crate::usecases::up_plan::project_of;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use timeshare_domain::capability::{GrantView, HolderView};
use timeshare_domain::ids::{CapabilityName, InstanceId, ProjectId};
use timeshare_domain::instance::Instance;
use timeshare_domain::time::Timestamp;

/// What one planning run sees: the project's instances as of the start of the plan.
pub(super) struct Scene<'a> {
    pub(super) deps: &'a Deps,
    pub(super) loaded: &'a LoadedConfig,
    pub(super) caller: &'a CallerIdentity,
    pub(super) project: ProjectId,
    pub(super) now: Timestamp,
    /// Every instance of the project that is not Stopped.
    pub(super) instances: Vec<Instance>,
    /// Instances whose dead supervisor could not be reaped yet.
    pub(super) unsettled: BTreeSet<InstanceId>,
    /// The part of `unsettled` that waits for a process group to exit.
    pub(super) pending: BTreeSet<InstanceId>,
    /// The holders of each instance, read once per planning run (M-8).
    holders: RefCell<BTreeMap<InstanceId, Vec<Holder>>>,
}

impl<'a> Scene<'a> {
    /// Reaps dead supervisors and reads the project's instances. The caller holds the lock.
    pub(super) fn load(
        deps: &'a Deps,
        loaded: &'a LoadedConfig,
        caller: &'a CallerIdentity,
        now: Timestamp,
    ) -> Result<Self, AppError> {
        let project = project_of(loaded);
        let reaped = reap_dead_supervisors(deps, &project)?;
        let mut instances = project_instances(deps, &project)?;
        instances.retain(|i| !i.state.is_stopped());
        Ok(Scene {
            deps,
            loaded,
            caller,
            project,
            now,
            instances,
            unsettled: reaped.unsettled().cloned().collect(),
            pending: reaped.pending.iter().cloned().collect(),
            holders: RefCell::default(),
        })
    }
}

impl Scene<'_> {
    /// The holders of `inst`, which may be in any project, read once per run.
    pub(super) fn holders(&self, inst: &Instance) -> Vec<Holder> {
        self.holders
            .borrow_mut()
            .entry(inst.id.clone())
            .or_insert_with(|| holders(self.deps, inst, self.now))
            .clone()
    }

    /// The instances that hold `cap` now, with their holders. Stopping instances still
    /// hold their slots; instances in `evicted` are about to free theirs (M-3).
    pub(super) fn grant_views(
        &self,
        cap: &CapabilityName,
        evicted: &BTreeSet<InstanceId>,
    ) -> Vec<GrantView> {
        self.instances
            .iter()
            .filter(|i| !evicted.contains(&i.id))
            .filter_map(|i| {
                let grant = i.capabilities.get(cap).filter(|g| g.on)?;
                Some(GrantView {
                    instance: i.id.clone(),
                    is_primary: i.is_primary,
                    granted_at: grant.granted_at.unwrap_or(i.started_at),
                    holders: self
                        .holders(i)
                        .into_iter()
                        .map(|h| HolderView {
                            live: h.is_live(),
                            session: h.claim.session,
                            kind: h.session.kind,
                        })
                        .collect(),
                })
            })
            .collect()
    }
}
