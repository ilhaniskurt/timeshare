//! Helpers the claim commands share: the caller's session, events and claim removal.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::config::LoadedConfig;
use crate::ports::session::{CallerIdentity, IdSourceKind};
use crate::usecases::config_error;
use crate::usecases::up_plan::project_of;
use std::path::Path;
use timeshare_domain::claim::{Claim, Note};
use timeshare_domain::event::{EventKind, NewEvent};
use timeshare_domain::ids::{InstanceId, ProjectId, ServiceName, VariantName};
use timeshare_domain::instance::{Instance, StopReason};
use timeshare_domain::session::{Activity, Session, SessionKey};
use timeshare_domain::telemetry::Fact;
use timeshare_domain::time::Timestamp;

/// The note of `up --note` and `note`; text that the domain refuses is a usage error.
pub(crate) fn parse_note(text: Option<&str>) -> Result<Option<Note>, AppError> {
    text.map(Note::new)
        .transpose()
        .map_err(|e| AppError::Usage(e.to_string()))
}

/// Reads the caller's session (a new Active one when it is missing), sets its id and
/// label (for an anchor key only from a hook), applies `f`, writes it and returns
/// it, all under the sessions lock. `up`, `hold` and `note` create or change sessions only
/// through this function, so no update is lost.
///
/// A session that `f` leaves as it was is not written again. `record_work_dir` and
/// `renew_live_session` also write a session, each under the same lock, but only an existing
/// one: they never create it.
///
/// The lock is held only for this sequence. Take the project lock first when you need it.
pub(crate) fn update_session(
    deps: &Deps,
    caller: &CallerIdentity,
    now: Timestamp,
    f: impl FnOnce(&mut Session),
) -> Result<Session, AppError> {
    let _lock = deps.lock.sessions()?;
    let key = caller.key();
    let loaded = deps.store.session(&key)?;
    let mut session = loaded.clone().unwrap_or_else(|| Session {
        key,
        session_id: caller.session_id.clone(),
        label: caller.label.clone(),
        kind: caller.kind,
        anchor: caller.anchor.clone(),
        activity: Activity::Active { since: now },
        hold_until: None,
        last_command_at: now,
        cwd: None,
        work_dir: None,
        called_up: false,
    });
    rename(&mut session, caller);
    f(&mut session);
    if loaded.as_ref() != Some(&session) {
        deps.store.put_session(&session)?;
    }
    Ok(session)
}

/// Renews the caller's session: the command at `now` counts as activity.
pub(crate) fn touch_session(
    deps: &Deps,
    caller: &CallerIdentity,
    now: Timestamp,
) -> Result<Session, AppError> {
    update_session(deps, caller, now, |s| s.touch(now))
}

/// Sets the caller's id and label on `session`. An anchor-keyed record keeps its id
/// and label unless a hook (stdin) names them. An env or registry id can be stale after
/// /clear.
pub(crate) fn rename(session: &mut Session, caller: &CallerIdentity) {
    let renames = !matches!(session.key, SessionKey::Anchor { .. })
        || caller.source == IdSourceKind::HookStdin;
    if renames {
        session.session_id.clone_from(&caller.session_id);
        session.label.clone_from(&caller.label);
    }
}

/// Deletes the session `key` when `still` accepts it as it is now, all under the sessions
/// lock. Returns whether it was deleted. Sessions are deleted only here, so a
/// session that a command renewed since the caller looked is kept.
pub(crate) fn delete_session(
    deps: &Deps,
    key: &SessionKey,
    still: impl FnOnce(&Session) -> bool,
) -> Result<bool, AppError> {
    let _lock = deps.lock.sessions()?;
    match deps.store.session(key)? {
        Some(session) if still(&session) => {
            deps.store.delete_session(key)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The caller as the actor of an event.
pub(crate) fn actor(caller: &CallerIdentity) -> (SessionKey, String) {
    (caller.key(), caller.label.clone())
}

/// Appends an event on `inst`. `actor` is the session that caused it, if one did.
pub(crate) fn emit(
    deps: &Deps,
    inst: &Instance,
    actor: Option<(SessionKey, String)>,
    kind: EventKind,
) -> Result<(), AppError> {
    emit_at(deps, inst, actor, kind, deps.clock.now())
}

/// Appends an event on `inst` at `at`. `actor` is the session that caused it, if one did.
pub(crate) fn emit_at(
    deps: &Deps,
    inst: &Instance,
    actor: Option<(SessionKey, String)>,
    kind: EventKind,
    at: Timestamp,
) -> Result<(), AppError> {
    deps.events.append(NewEvent {
        at,
        project: inst.key.project.clone(),
        instance: inst.id.clone(),
        service: inst.key.service.clone(),
        actor,
        kind,
    })?;
    Ok(())
}

/// What an instance that stops emits: `Stopped`, then one `CapabilitySlotFreed` for each
/// capability that is on.
pub(crate) fn stop_events(inst: &Instance, reason: StopReason) -> impl Iterator<Item = EventKind> {
    let freed = inst
        .capabilities
        .iter()
        .filter(|(_, grant)| grant.on)
        .map(|(cap, _)| EventKind::CapabilitySlotFreed { cap: cap.clone() });
    std::iter::once(EventKind::Stopped { reason }).chain(freed)
}

/// Removes the claim of `key` from `inst` and returns it, `None` when there was none.
fn remove_claim(inst: &mut Instance, key: &SessionKey) -> Option<Claim> {
    let i = inst.holders.iter().position(|c| c.session == *key)?;
    let claim = inst.holders.remove(i);
    inst.holders.retain(|c| c.session != *key);
    Some(claim)
}

/// Ends the caller's claim on `inst`: removes it, stores `inst`, and records and emits
/// that the holder left. Returns false, with nothing written, when the caller has no claim.
pub(crate) fn drop_claim(
    deps: &Deps,
    caller: &CallerIdentity,
    inst: &mut Instance,
    now: Timestamp,
) -> Result<bool, AppError> {
    let Some(claim) = remove_claim(inst, &caller.key()) else {
        return Ok(false);
    };
    deps.store.put_instance(inst)?;
    record_left(deps, inst, &claim, now);
    emit(deps, inst, Some(actor(caller)), EventKind::HolderLeft)?;
    Ok(true)
}

/// With telemetry on, records `Left` for `claim`, removed from `inst`, when its holder
/// did not start `inst` and its RSS was sampled at the join.
pub(crate) fn record_left(deps: &Deps, inst: &Instance, claim: &Claim, now: Timestamp) {
    let (Some(starter), Some(rss_bytes)) = (&inst.starter, claim.rss_at_join) else {
        return;
    };
    if claim.session == *starter {
        return;
    }
    let fact = Fact::Left {
        held_ms: now.0.saturating_sub(claim.since.0),
        rss_bytes,
    };
    deps.record_at(&inst.key.project, &[fact], now);
}

/// `web` or `web in variant testdb`, for a message about an instance that is missing.
pub(crate) fn named(service: &ServiceName, variant: Option<&VariantName>) -> String {
    match variant {
        Some(v) => format!("{} in variant {}", service.0, v.0),
        None => service.0.clone(),
    }
}

/// The instance of `service` (not Stopped) that a command acts on. With `variant`, only
/// an instance in that variant; without it, any instance of the service, the default
/// one before an instance in a variant. The order is: the one the caller holds in this
/// checkout, the one the caller holds, this checkout's ordinal 0 in the variant asked for
/// (no variant without the flag). A caller with no `key` holds nothing.
pub(crate) fn pick_instance<'a>(
    instances: &'a [Instance],
    service: &ServiceName,
    checkout: &Path,
    key: Option<&SessionKey>,
    variant: Option<&VariantName>,
) -> Option<&'a Instance> {
    let mut candidates: Vec<&Instance> = instances
        .iter()
        .filter(|i| i.key.service == *service)
        .filter(|i| !i.state.is_stopped())
        .filter(|i| variant.is_none_or(|v| i.key.variant.as_ref() == Some(v)))
        .collect();
    // The sort is stable: the default instance first, whatever order the store returns.
    candidates.sort_by_key(|i| i.key.variant.is_some());
    let held = |i: &&&Instance| key.is_some_and(|k| i.held_by(k));
    let here = |i: &&&Instance| i.key.checkout == checkout;
    candidates
        .iter()
        .find(|i| held(i) && here(i))
        .or_else(|| candidates.iter().find(held))
        .or_else(|| {
            candidates
                .iter()
                .find(|i| here(i) && i.key.ordinal == 0 && i.key.variant.as_ref() == variant)
        })
        .copied()
}

/// Every stored instance of `project`, in any state.
pub(crate) fn project_instances(
    deps: &Deps,
    project: &ProjectId,
) -> Result<Vec<Instance>, AppError> {
    let mut instances = deps.store.instances()?;
    instances.retain(|i| i.key.project == *project);
    Ok(instances)
}

/// The stored instance `id` of `project`, as the commands that name one exact instance
/// (`join_instance`, `restart`) read it without the lock. A missing one, one of another
/// project and a Stopped one are `NotFound`.
pub(crate) fn project_instance(
    deps: &Deps,
    project: &ProjectId,
    id: &InstanceId,
) -> Result<Instance, AppError> {
    deps.store
        .instance(id)?
        .filter(|i| i.key.project == *project && !i.state.is_stopped())
        .ok_or_else(|| AppError::NotFound(format!("instance '{}'", id.0)))
}

/// The project config for `cwd`, with the project id.
pub(crate) fn load_project(deps: &Deps, cwd: &Path) -> Result<(LoadedConfig, ProjectId), AppError> {
    let loaded = deps
        .config
        .load(cwd, &deps.runtimes)?
        .ok_or_else(|| config_error("no timeshare.toml".into()))?;
    let project = project_of(&loaded);
    Ok((loaded, project))
}

/// Fails with `NotFound` when `names` has a service the project does not define.
pub(crate) fn check_services(loaded: &LoadedConfig, names: &[ServiceName]) -> Result<(), AppError> {
    match names
        .iter()
        .find(|n| !loaded.config.services.contains_key(*n))
    {
        Some(n) => Err(AppError::NotFound(format!("service '{}'", n.0))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeSessions, TestResult, World};
    use std::sync::mpsc;
    use std::time::Duration;
    use timeshare_domain::claim::Claim;
    use timeshare_domain::ids::{InstanceKey, SessionId, VariantName};

    /// An update that reports on `inside` when it is in flight, then takes 100 ms.
    fn slow_update(deps: &Deps, caller: &CallerIdentity, inside: &mpsc::Sender<()>) -> TestResult {
        let mut sent = Ok(());
        update_session(deps, caller, Timestamp(1), |s| {
            sent = inside.send(());
            std::thread::sleep(Duration::from_millis(100));
            s.hold_until = Some(Timestamp(900));
        })?;
        Ok(sent?)
    }

    #[test]
    fn sessions_lock_serialises_concurrent_updates() -> TestResult {
        let world = World::new();
        let deps = world.deps();
        let caller = FakeSessions::default_caller();
        world.store().require_project_lock(world.lock());
        // The other thread starts while the slow update is in flight.
        let (inside_tx, inside_rx) = mpsc::channel();
        let slow = {
            let (deps, caller) = (deps.clone(), caller.clone());
            std::thread::spawn(move || slow_update(&deps, &caller, &inside_tx))
        };
        inside_rx.recv()?;
        update_session(&deps, &caller, Timestamp(5), |s| s.touch(Timestamp(5)))?;
        slow.join().map_err(|_| "worker thread panicked")??;

        let session = deps
            .store
            .session(&caller.key())?
            .ok_or("no stored session")?;
        assert_eq!(session.hold_until, Some(Timestamp(900)));
        assert_eq!(session.last_command_at, Timestamp(5));
        Ok(())
    }

    fn key_in(checkout: &str, variant: Option<&str>) -> InstanceKey {
        InstanceKey::new(
            ProjectId("demo-1".into()),
            ServiceName("web".into()),
            checkout.into(),
            0,
        )
        .in_variant(variant.map(|v| VariantName(v.into())))
    }

    fn held(mut inst: Instance, session: &SessionKey) -> Instance {
        inst.holders.push(Claim {
            session: session.clone(),
            since: Timestamp(1),
            note: None,
            mismatch: None,
            event_cursor: 0,
            rss_at_join: None,
        });
        inst
    }

    fn at(checkout: &str, variant: Option<&str>) -> Instance {
        crate::testing::instance(key_in(checkout, variant), Timestamp(1))
    }

    fn me() -> SessionKey {
        SessionKey::Id(SessionId("me".into()))
    }

    fn picked<'a>(
        instances: &'a [Instance],
        checkout: &str,
        variant: Option<&str>,
    ) -> Option<&'a Instance> {
        let variant = variant.map(|v| VariantName(v.into()));
        pick_instance(
            instances,
            &ServiceName("web".into()),
            Path::new(checkout),
            Some(&me()),
            variant.as_ref(),
        )
    }

    #[test]
    fn pick_instance_never_falls_back_to_a_variant_instance() {
        let in_testdb = at("/w", Some("testdb"));
        let default = at("/w", None);
        let web = ServiceName("web".into());

        let only_variant = [in_testdb.clone()];
        assert_eq!(
            pick_instance(&only_variant, &web, Path::new("/w"), None, None),
            None
        );

        let both = [in_testdb, default.clone()];
        let picked = pick_instance(&both, &web, Path::new("/w"), None, None);
        assert_eq!(picked.map(|i| &i.id), Some(&default.id));
    }

    #[test]
    fn pick_instance_with_a_variant_takes_only_an_instance_of_that_variant() {
        let default = held(at("/w", None), &me());
        let testdb = at("/w", Some("testdb"));
        let load = at("/w", Some("load"));
        let all = [default, load, testdb.clone()];

        assert_eq!(
            picked(&all, "/w", Some("testdb")).map(|i| &i.id),
            Some(&testdb.id),
            "the held default instance is not a candidate"
        );
        assert_eq!(picked(&all, "/w", Some("nope")), None);
        let in_other_checkout = [at("/x", Some("testdb"))];
        assert_eq!(
            picked(&in_other_checkout, "/w", Some("testdb")),
            None,
            "an unheld variant instance of another checkout is not this checkout's slot"
        );
    }

    #[test]
    fn pick_instance_with_a_variant_prefers_the_one_the_caller_holds() {
        let elsewhere = held(at("/x", Some("testdb")), &me());
        let here = at("/w", Some("testdb"));
        let all = [here, elsewhere.clone()];

        assert_eq!(
            picked(&all, "/w", Some("testdb")).map(|i| &i.id),
            Some(&elsewhere.id)
        );
    }

    #[test]
    fn pick_instance_without_a_flag_takes_the_held_variant_instance() {
        let default = at("/w", None);
        let testdb = held(at("/w", Some("testdb")), &me());
        let all = [default, testdb.clone()];

        assert_eq!(
            picked(&all, "/w", None).map(|i| &i.id),
            Some(&testdb.id),
            "a held instance comes before this checkout's unheld default slot"
        );
    }

    #[test]
    fn pick_instance_without_a_flag_puts_the_default_before_a_variant_when_both_are_held() {
        let default = held(at("/w", None), &me());
        let testdb = held(at("/w", Some("testdb")), &me());
        // The store returns the variant instance first.
        let all = [testdb.clone(), default.clone()];

        assert_eq!(
            picked(&all, "/w", None).map(|i| &i.id),
            Some(&default.id),
            "held and here"
        );

        let default = held(at("/x", None), &me());
        let all = [testdb, default.clone()];
        assert_eq!(
            picked(&all, "/y", None).map(|i| &i.id),
            Some(&default.id),
            "held, in another checkout"
        );
    }
}
